//! SVG filter effects: scene types and the CPU implementation.
//!
//! Filters operate on a layer's premultiplied pixels in device space.
//! Primitive parameters are stored in user units; the rasterizer scales them
//! by the user→device transform's axis scales.
//!
//! Resource bounds: at most [`MAX_PRIMITIVES`] primitives, a filter working
//! area of at most [`MAX_FILTER_PIXELS`] pixels, intermediate results freed
//! after their last use, convolution kernels up to [`MAX_KERNEL`]², and
//! O(n) blur / morphology regardless of radius.

use crate::geometry::{Point, Rect};
use crate::num::ClampSafe as _;
use crate::scene::BlendMode;
use crate::style::Color;
use crate::transform::Transform;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};

/// Cooperative cancellation inside filter kernels: polled every
/// [`STOP_CHECK_ROWS`] rows, so a cancelled render leaves a primitive
/// within a few rows instead of finishing a full-size kernel.
#[derive(Clone, Copy, Default)]
pub(crate) struct Stop<'a>(pub(crate) Option<&'a AtomicBool>);

/// Rows between cancellation checks in filter kernels.
const STOP_CHECK_ROWS: usize = 16;

impl Stop<'_> {
    /// Whether the host asked to stop.
    #[inline]
    pub(crate) fn hit(&self) -> bool {
        self.0.is_some_and(|c| c.load(Ordering::Relaxed))
    }

    /// [`hit`](Self::hit), polled only on every `STOP_CHECK_ROWS`-th row.
    #[inline]
    fn at_row(&self, row: usize) -> bool {
        row.is_multiple_of(STOP_CHECK_ROWS) && self.hit()
    }
}

/// Maximum primitives per filter chain (longer chains disable the element).
pub const MAX_PRIMITIVES: usize = 64;
/// Maximum `feImage` primitives with content in one filter (later ones are
/// transparent): each needs a full-size buffer rendered up front.
pub const MAX_FE_IMAGES: usize = 4;
/// Maximum filter working area in device pixels.
pub const MAX_FILTER_PIXELS: usize = 4096 * 4096;
/// Maximum `feConvolveMatrix` order per axis.
pub const MAX_KERNEL: usize = 15;
/// Maximum `feTurbulence` octaves.
const MAX_OCTAVES: u32 = 10;

/// A filter chain applied to a layer.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Filter {
    /// Filter region in user space.
    pub region: Rect,
    /// User space → device pixels.
    pub transform: Transform,
    /// Primitives in order; the last one's result is the filter output.
    pub primitives: Vec<FilterPrimitive>,
}

/// One filter primitive.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct FilterPrimitive {
    /// The operation.
    pub kind: FilterKind,
    /// Primitive subregion in user space (output is transparent outside).
    pub subregion: Rect,
    /// Operate in linearRGB (`color-interpolation-filters`, the default)
    /// rather than sRGB.
    pub linear_rgb: bool,
}

impl Filter {
    /// A filter chain over `region` (user space) with `transform` (user →
    /// device pixels).
    #[must_use]
    pub fn new(region: Rect, transform: Transform, primitives: Vec<FilterPrimitive>) -> Self {
        Filter {
            region,
            transform,
            primitives,
        }
    }
}

impl FilterPrimitive {
    /// A primitive with the given subregion, operating in linearRGB.
    #[must_use]
    pub fn new(kind: FilterKind, subregion: Rect) -> Self {
        FilterPrimitive {
            kind,
            subregion,
            linear_rgb: true,
        }
    }
}

/// A primitive input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FilterInput {
    /// The element's rendering.
    SourceGraphic,
    /// The element's alpha channel (black with source alpha).
    SourceAlpha,
    /// The result of an earlier primitive (by index).
    Result(usize),
}

/// `feComposite` operators.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum CompositeOp {
    /// `over`: the first input drawn on top of the second (source-over).
    Over,
    /// `in`: the first input where the second is opaque.
    In,
    /// `out`: the first input where the second is transparent.
    Out,
    /// `atop`: the first input over the second, only where the second is.
    Atop,
    /// `xor`: each input where the other is transparent.
    Xor,
    /// `arithmetic`: `k1·i1·i2 + k2·i1 + k3·i2 + k4` per premultiplied
    /// channel, clamped to `[0, 1]`.
    Arithmetic {
        /// Weight of the product of both inputs.
        k1: f32,
        /// Weight of the first input.
        k2: f32,
        /// Weight of the second input.
        k3: f32,
        /// Constant offset.
        k4: f32,
    },
}

/// A `feComponentTransfer` function.
#[derive(Clone, Debug, PartialEq)]
pub enum TransferFn {
    /// Unchanged.
    Identity,
    /// Piecewise linear interpolation of the table.
    Table(Vec<f32>),
    /// Step function.
    Discrete(Vec<f32>),
    /// `slope * c + intercept`.
    Linear {
        /// Slope.
        slope: f32,
        /// Intercept.
        intercept: f32,
    },
    /// `amplitude * c^exponent + offset`.
    Gamma {
        /// Amplitude.
        amplitude: f32,
        /// Exponent.
        exponent: f32,
        /// Offset.
        offset: f32,
    },
}

/// `feConvolveMatrix` / `feGaussianBlur` edge handling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeMode {
    /// Extend edge pixels.
    Duplicate,
    /// Wrap around.
    Wrap,
    /// Transparent black outside.
    None,
}

/// Filter operations.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum FilterKind {
    /// `feGaussianBlur` (standard deviations in user units).
    GaussianBlur {
        /// Input.
        input: FilterInput,
        /// Standard deviation along x.
        std_dev_x: f32,
        /// Standard deviation along y.
        std_dev_y: f32,
    },
    /// `feOffset`.
    Offset {
        /// Input.
        input: FilterInput,
        /// Horizontal offset.
        dx: f32,
        /// Vertical offset.
        dy: f32,
    },
    /// `feFlood` (opacity folded into the color).
    Flood {
        /// Color.
        color: Color,
    },
    /// `feColorMatrix` as a 4×5 row-major matrix on unpremultiplied RGBA.
    ColorMatrix {
        /// Input.
        input: FilterInput,
        /// Matrix.
        matrix: [f32; 20],
    },
    /// `feComponentTransfer` (R, G, B, A).
    ComponentTransfer {
        /// Input.
        input: FilterInput,
        /// Transfer functions.
        funcs: [TransferFn; 4],
    },
    /// `feComposite`.
    Composite {
        /// Source (`in`).
        input: FilterInput,
        /// Destination (`in2`).
        input2: FilterInput,
        /// Operator.
        op: CompositeOp,
    },
    /// `feMerge` (inputs composited over each other in order).
    Merge {
        /// Inputs, bottom first.
        inputs: Vec<FilterInput>,
    },
    /// `feBlend` (`input` blended onto `input2`).
    Blend {
        /// Source.
        input: FilterInput,
        /// Backdrop.
        input2: FilterInput,
        /// Mode.
        mode: BlendMode,
    },
    /// `feMorphology`.
    Morphology {
        /// Input.
        input: FilterInput,
        /// `true` for dilate, `false` for erode.
        dilate: bool,
        /// Radius along x (user units).
        rx: f32,
        /// Radius along y (user units).
        ry: f32,
    },
    /// `feTile` (the input's subregion repeated).
    Tile {
        /// Input.
        input: FilterInput,
        /// The input primitive's subregion (the tile) in user space.
        tile: Rect,
    },
    /// `feDropShadow`.
    DropShadow {
        /// Input.
        input: FilterInput,
        /// Offset.
        dx: f32,
        /// Offset.
        dy: f32,
        /// Blur standard deviation (x).
        std_dev_x: f32,
        /// Blur standard deviation (y).
        std_dev_y: f32,
        /// Shadow color (opacity folded in).
        color: Color,
    },
    /// `feTurbulence`.
    Turbulence {
        /// Base frequency (x).
        base_freq_x: f32,
        /// Base frequency (y).
        base_freq_y: f32,
        /// Octaves (capped at 10).
        octaves: u32,
        /// Seed.
        seed: f32,
        /// `stitchTiles="stitch"`.
        stitch: bool,
        /// `type="fractalNoise"` (else turbulence).
        fractal_noise: bool,
    },
    /// `feConvolveMatrix`.
    ConvolveMatrix {
        /// Input.
        input: FilterInput,
        /// Kernel columns.
        order_x: usize,
        /// Kernel rows.
        order_y: usize,
        /// Kernel values, row-major (`order_x * order_y`).
        kernel: Vec<f32>,
        /// Divisor.
        divisor: f32,
        /// Bias.
        bias: f32,
        /// Target column.
        target_x: usize,
        /// Target row.
        target_y: usize,
        /// Edge mode.
        edge: EdgeMode,
        /// Leave alpha untouched.
        preserve_alpha: bool,
    },
    /// `feDisplacementMap`.
    DisplacementMap {
        /// Input to displace.
        input: FilterInput,
        /// Displacement map.
        input2: FilterInput,
        /// Scale (user units).
        scale: f32,
        /// Channel for x (0 = R … 3 = A).
        x_channel: usize,
        /// Channel for y.
        y_channel: usize,
    },
    /// `feDiffuseLighting`.
    DiffuseLighting {
        /// Input (its alpha channel is the bump map).
        input: FilterInput,
        /// `surfaceScale`.
        surface_scale: f32,
        /// `diffuseConstant` (kd ≥ 0).
        diffuse_constant: f32,
        /// The light source, in user space.
        light: LightSource,
        /// `lighting-color` (alpha ignored).
        color: Color,
    },
    /// `feSpecularLighting`.
    SpecularLighting {
        /// Input (its alpha channel is the bump map).
        input: FilterInput,
        /// `surfaceScale`.
        surface_scale: f32,
        /// `specularConstant` (ks ≥ 0).
        specular_constant: f32,
        /// `specularExponent` (1 to 128).
        specular_exponent: f32,
        /// The light source, in user space.
        light: LightSource,
        /// `lighting-color` (alpha ignored).
        color: Color,
    },
    /// `feImage`: the referenced element or embedded image, as draw
    /// commands in device space (like [`crate::Mask::commands`]), clipped
    /// to the primitive subregion.
    Image {
        /// The image content.
        commands: Vec<crate::SceneCommand>,
    },
    /// A primitive svg-flat does not implement: transparent output.
    Unsupported,
}

/// A light source for the lighting primitives. Positions are in the
/// filtered element's user space.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum LightSource {
    /// `feDistantLight` (angles in degrees).
    Distant {
        /// Direction in the x-y plane, clockwise from the x axis.
        azimuth: f32,
        /// Angle above the x-y plane.
        elevation: f32,
    },
    /// `fePointLight`.
    Point {
        /// Position.
        x: f32,
        /// Position.
        y: f32,
        /// Height above the surface.
        z: f32,
    },
    /// `feSpotLight`.
    Spot {
        /// Position.
        x: f32,
        /// Position.
        y: f32,
        /// Height above the surface.
        z: f32,
        /// The point the light points at.
        points_at_x: f32,
        /// The point the light points at.
        points_at_y: f32,
        /// The point the light points at.
        points_at_z: f32,
        /// Focus: the cone falls off as `cos^specular_exponent`.
        specular_exponent: f32,
        /// Half-angle of the light cone in degrees, if limited.
        limiting_cone_angle: Option<f32>,
    },
}

impl FilterKind {
    pub(crate) fn inputs(&self) -> Vec<FilterInput> {
        match self {
            FilterKind::GaussianBlur { input, .. }
            | FilterKind::Offset { input, .. }
            | FilterKind::ColorMatrix { input, .. }
            | FilterKind::ComponentTransfer { input, .. }
            | FilterKind::Morphology { input, .. }
            | FilterKind::Tile { input, .. }
            | FilterKind::DropShadow { input, .. }
            | FilterKind::ConvolveMatrix { input, .. } => vec![*input],
            FilterKind::Composite { input, input2, .. }
            | FilterKind::Blend { input, input2, .. }
            | FilterKind::DisplacementMap { input, input2, .. } => vec![*input, *input2],
            FilterKind::Merge { inputs } => inputs.clone(),
            FilterKind::DiffuseLighting { input, .. } | FilterKind::SpecularLighting { input, .. } => vec![*input],
            FilterKind::Flood { .. }
            | FilterKind::Turbulence { .. }
            | FilterKind::Image { .. }
            | FilterKind::Unsupported => Vec::new(),
        }
    }
}

// ----------------------------------------------------------------------------
// CPU implementation
// ----------------------------------------------------------------------------

/// A premultiplied RGBA working buffer over a `w × h` pixel area.
#[derive(Clone)]
pub(crate) struct Buf {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[f32; 4]>,
    linear: bool,
}

impl Buf {
    /// Wraps premultiplied sRGB pixels.
    pub(crate) fn from_pixels(w: usize, h: usize, px: Vec<[f32; 4]>) -> Buf {
        Buf {
            w,
            h,
            px,
            linear: false,
        }
    }

    fn new(w: usize, h: usize, linear: bool) -> Buf {
        Buf {
            w,
            h,
            px: vec![[0.0; 4]; w * h],
            linear,
        }
    }

    /// The buffer in the given color space: borrowed when it already is.
    fn space(&self, linear: bool) -> Cow<'_, Buf> {
        if self.linear == linear {
            return Cow::Borrowed(self);
        }
        let px = self.px.iter().map(|&p| convert_pixel(p, linear)).collect();
        Cow::Owned(Buf {
            w: self.w,
            h: self.h,
            px,
            linear,
        })
    }

    /// Converts the buffer to the given color space in place.
    fn into_space(mut self, linear: bool) -> Buf {
        if self.linear != linear {
            self.px.iter_mut().for_each(|p| *p = convert_pixel(*p, linear));
            self.linear = linear;
        }
        self
    }

    fn mask_to(&mut self, r: &PxRect) {
        for y in 0..self.h {
            for x in 0..self.w {
                if !r.contains(x, y) {
                    self.px[y * self.w + x] = [0.0; 4];
                }
            }
        }
    }
}

/// Converts a premultiplied pixel between sRGB and linear light.
fn convert_pixel(p: [f32; 4], to_linear: bool) -> [f32; 4] {
    if p[3] <= 0.0 {
        return [0.0; 4];
    }
    let conv = if to_linear { srgb_to_linear } else { linear_to_srgb };
    let a = p[3];
    [conv(p[0] / a) * a, conv(p[1] / a) * a, conv(p[2] / a) * a, a]
}

pub(crate) fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp_safe(0.0, 1.0);
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp_safe(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// A pixel rectangle `[x0, x1) × [y0, y1)` in buffer coordinates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PxRect {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl PxRect {
    fn contains(&self, x: usize, y: usize) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
}

/// Work units of one colour-space conversion of a buffer (three `powf` per
/// pixel, ~9.5 ns): charged per input read in another space.
const CONVERSION_WORK: usize = 4;

/// The user → device axis scales of a filter transform, if usable.
fn axis_scales(t: &Transform) -> Option<(f32, f32)> {
    let sx = (t.a * t.a + t.b * t.b).sqrt() as f32;
    let sy = (t.c * t.c + t.d * t.d).sqrt() as f32;
    (sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0).then_some((sx, sy))
}

/// Work per pixel of one blur pass along an axis with device standard
/// deviation `sd`, matching [`blur`]: none when the pass is skipped, the
/// exact kernel's taps below 2, and three running-sum boxes (constant in
/// the radius) above.
fn blur_axis_work(sd: f32) -> usize {
    if !sd.is_finite() || sd <= 0.0 {
        0
    } else if sd < 2.0 {
        let taps = 2 * (sd * 3.0).ceil() as usize + 1;
        1 + taps.div_ceil(4)
    } else {
        4
    }
}

/// Work per pixel of a whole blur (the input copy plus both passes).
fn blur_work(sdx: f32, sdy: f32, (sx, sy): (f32, f32)) -> usize {
    1 + blur_axis_work(sdx * sx) + blur_axis_work(sdy * sy)
}

/// Work per pixel of one primitive's own kernel, in
/// `RenderLimits::max_pixel_work` units (one unit ≈ 2.3 ns, so that the
/// default 2³² is about ten seconds). Measured per primitive in a chain by
/// `calibrate::table` (release, Apple Silicon); see its table for the ns
/// figures behind each weight.
fn primitive_work(kind: &FilterKind, scales: (f32, f32)) -> usize {
    match kind {
        // Order² taps at ~1.05 ns each, plus the output pass.
        FilterKind::ConvolveMatrix { order_x, order_y, .. } => {
            (order_x.min(&MAX_KERNEL) * order_y.min(&MAX_KERNEL)).div_ceil(2) + 2
        }
        // ~8 units per octave and channel set, ~3 for the setup.
        FilterKind::Turbulence { octaves, .. } => 4 + 8 * (*octaves).min(MAX_OCTAVES) as usize,
        // A normal and a dot per pixel; specular adds a `powf`, a spot
        // light another one.
        FilterKind::DiffuseLighting { light, .. } | FilterKind::SpecularLighting { light, .. } => {
            let base = if matches!(kind, FilterKind::SpecularLighting { .. }) {
                10
            } else {
                6
            };
            base + if matches!(light, LightSource::Spot { .. }) {
                3
            } else {
                0
            }
        }
        FilterKind::GaussianBlur {
            std_dev_x, std_dev_y, ..
        } => blur_work(*std_dev_x, *std_dev_y, scales),
        // The blur plus the tint, offset and composite passes.
        FilterKind::DropShadow {
            std_dev_x, std_dev_y, ..
        } => blur_work(*std_dev_x, *std_dev_y, scales) + 3,
        // A monotone deque per channel and axis: constant in the radius
        // (`morph_line`), ~29 ns at 1024². Disabled radii copy the input.
        FilterKind::Morphology { rx, ry, .. } => {
            let (rx, ry) = ((rx * scales.0).round(), (ry * scales.1).round());
            if rx < 0.0 || ry < 0.0 || (rx == 0.0 && ry == 0.0) || !rx.is_finite() || !ry.is_finite() {
                1
            } else {
                13
            }
        }
        // Unpremultiply, four channel functions and repremultiply: ~7 ns
        // with linear or identity functions, ~1 unit more per gamma
        // channel (`powf`, plus one for the first) and per two table
        // lookups.
        FilterKind::ComponentTransfer { funcs, .. } => {
            let gamma = funcs.iter().filter(|f| matches!(f, TransferFn::Gamma { .. })).count();
            let table = funcs
                .iter()
                .filter(|f| matches!(f, TransferFn::Table(_) | TransferFn::Discrete(_)))
                .count();
            3 + gamma + usize::from(gamma > 0) + table.div_ceil(2)
        }
        FilterKind::Composite { op, .. } => {
            if matches!(op, CompositeOp::Arithmetic { .. }) {
                3
            } else {
                2
            }
        }
        // Non-separable modes go through luminosity and saturation.
        FilterKind::Blend { mode, .. } => {
            if matches!(
                mode,
                BlendMode::Hue | BlendMode::Saturation | BlendMode::Color | BlendMode::Luminosity
            ) {
                4
            } else {
                3
            }
        }
        // One composite pass per input (the parser keeps 256; a built
        // scene may hold more, and each is still a pass).
        FilterKind::Merge { inputs } => inputs.len().max(1).saturating_mul(2),
        // A gather from anywhere in the source.
        FilterKind::DisplacementMap { .. } => 2,
        // One copy or fill pass.
        FilterKind::ColorMatrix { .. }
        | FilterKind::Offset { .. }
        | FilterKind::Flood { .. }
        | FilterKind::Tile { .. }
        | FilterKind::Image { .. }
        | FilterKind::Unsupported => 1,
    }
}

/// Colour-space conversions primitive `i` performs: one per input whose
/// colour space differs from the primitive's (an input read twice is
/// converted twice), plus the displacement map converted back to sRGB and
/// an `feImage` converted from sRGB.
fn conversions(filter: &Filter, i: usize) -> usize {
    let Some(prim) = filter.primitives.get(i) else {
        return 0;
    };
    let lin = prim.linear_rgb;
    let mut n = prim
        .kind
        .inputs()
        .iter()
        .filter(|input| match input {
            FilterInput::SourceGraphic => lin,
            // No colour: the same in either space.
            FilterInput::SourceAlpha => false,
            // A missing result is a fresh transparent buffer.
            FilterInput::Result(j) => *j < i && filter.primitives.get(*j).is_some_and(|p| p.linear_rgb != lin),
        })
        .count();
    if lin && matches!(prim.kind, FilterKind::DisplacementMap { .. } | FilterKind::Image { .. }) {
        n += 1;
    }
    n
}

/// Estimated work per filter-area pixel, in `RenderLimits::max_pixel_work`
/// units (one unit ≈ 2.3 ns, one pixel blended once): a base for the
/// buffer setup and copies, each primitive the output depends on weighted
/// by its kernel ([`primitive_work`]), and every colour-space conversion
/// between primitives and of the output.
pub(crate) fn work_per_pixel(filter: &Filter) -> usize {
    let scales = axis_scales(&filter.transform).unwrap_or((1.0, 1.0));
    let needed = needed_primitives(filter);
    let output = filter.primitives.last().is_some_and(|p| p.linear_rgb);
    let mut work = 4 + if output { CONVERSION_WORK } else { 0 };
    for (i, (p, _)) in filter
        .primitives
        .iter()
        .zip(needed)
        .enumerate()
        .filter(|(_, (_, n))| *n)
    {
        work = work
            .saturating_add(primitive_work(&p.kind, scales))
            .saturating_add(CONVERSION_WORK * conversions(filter, i));
    }
    work
}

/// Which primitives the output depends on: the last one and, walking back,
/// every result a needed primitive reads. Only those are computed (and
/// charged); dead results cost time, not output.
fn needed_primitives(filter: &Filter) -> Vec<bool> {
    let n = filter.primitives.len();
    let mut needed = vec![false; n];
    if let Some(last) = needed.last_mut() {
        *last = true;
    }
    for i in (0..n).rev() {
        if needed[i] {
            for input in filter.primitives[i].kind.inputs() {
                if let FilterInput::Result(j) = input
                    && j < i
                {
                    needed[j] = true;
                }
            }
        }
    }
    needed
}

/// Applies `filter` to a buffer whose pixel (0, 0) is at device position
/// `origin`. Returns `None` if the filter cannot run within limits (the
/// caller then hides the element).
/// Runs `filter` over `source`. `images[i]` holds the pre-rendered content
/// of primitive `i` when it is an `feImage`.
pub(crate) fn apply(
    filter: &Filter,
    source: &Buf,
    images: &[Option<Buf>],
    origin: (f32, f32),
    max_bytes: usize,
    stop: Stop<'_>,
) -> Option<Buf> {
    let (w, h) = (source.w, source.h);
    if filter.primitives.is_empty() || filter.primitives.len() > MAX_PRIMITIVES || w * h > MAX_FILTER_PIXELS {
        return None;
    }
    let t = filter.transform;
    let (sx, sy) = axis_scales(&t)?;
    let to_px = |r: &Rect| -> PxRect {
        let d = r.transform(&t);
        let c = |v: f32, hi: usize| -> usize { (v.clamp_safe(0.0, hi as f32)) as usize };
        PxRect {
            x0: c((d.x0 - origin.0).floor(), w),
            y0: c((d.y0 - origin.1).floor(), h),
            x1: c((d.x1 - origin.0).ceil(), w),
            y1: c((d.y1 - origin.1).ceil(), h),
        }
    };
    let region = to_px(&filter.region);
    let n = filter.primitives.len();
    // Last use of each result, so buffers can be freed early.
    let mut last_use = vec![0usize; n];
    for (i, p) in filter.primitives.iter().enumerate() {
        for input in p.kind.inputs() {
            if let FilterInput::Result(j) = input
                && j < n
            {
                last_use[j] = i;
            }
        }
    }
    let buf_bytes = w * h * 16;
    // SourceAlpha is built only when read. The budget still reserves it,
    // so the limits decide exactly as before.
    let source_alpha = filter
        .primitives
        .iter()
        .any(|p| p.kind.inputs().contains(&FilterInput::SourceAlpha))
        .then(|| {
            let mut b = Buf::new(w, h, false);
            for (o, s) in b.px.iter_mut().zip(&source.px) {
                o[3] = s[3];
            }
            b
        });
    let mut live = 2 * buf_bytes;
    let mut results: Vec<Option<Buf>> = vec![None; n];
    // Results that count against the budget (a result moved into its last
    // reader still counts until the usual free point).
    let mut alive = vec![false; n];
    let inv = t.invert()?;
    let needed = needed_primitives(filter);
    for (i, prim) in filter.primitives.iter().enumerate() {
        if !needed[i] {
            continue;
        }
        if stop.hit() {
            return None;
        }
        let sub = to_px(&prim.subregion);
        let sub = PxRect {
            x0: sub.x0.max(region.x0),
            y0: sub.y0.max(region.y0),
            x1: sub.x1.min(region.x1),
            y1: sub.y1.min(region.y1),
        };
        let lin = prim.linear_rgb;
        let io = Inputs {
            source,
            alpha: source_alpha.as_ref(),
            lin,
            w,
            h,
        };
        live = live.saturating_add(buf_bytes * 2);
        if live > max_bytes {
            return None;
        }
        let mut out = match &prim.kind {
            FilterKind::GaussianBlur {
                input,
                std_dev_x,
                std_dev_y,
            } => {
                let mut b = io.owned(*input, i, &last_use, &mut results);
                blur(&mut b, std_dev_x * sx, std_dev_y * sy, stop);
                b
            }
            FilterKind::Offset { input, dx, dy } => offset(&io.get(*input, &results), dx * sx, dy * sy),
            FilterKind::Flood { color } => {
                let mut b = Buf::new(w, h, lin);
                let c = premul_color(*color, lin);
                b.px.iter_mut().for_each(|p| *p = c);
                b
            }
            FilterKind::ColorMatrix { input, matrix } => {
                let mut b = io.owned(*input, i, &last_use, &mut results);
                for p in &mut b.px {
                    *p = color_matrix(*p, matrix);
                }
                b
            }
            FilterKind::ComponentTransfer { input, funcs } => {
                let mut b = io.owned(*input, i, &last_use, &mut results);
                for p in &mut b.px {
                    *p = transfer(*p, funcs);
                }
                b
            }
            FilterKind::Composite { input, input2, op } => {
                let (a, b) = (io.get(*input, &results), io.get(*input2, &results));
                let mut o = Buf::new(w, h, lin);
                for ((o, a), b) in o.px.iter_mut().zip(&a.px).zip(&b.px) {
                    *o = composite(*a, *b, *op);
                }
                o
            }
            FilterKind::Merge { inputs } => {
                let mut o = Buf::new(w, h, lin);
                for inp in inputs {
                    let b = io.get(*inp, &results);
                    for (o, s) in o.px.iter_mut().zip(&b.px) {
                        *o = composite(*s, *o, CompositeOp::Over);
                    }
                }
                o
            }
            FilterKind::Blend { input, input2, mode } => {
                let (a, b) = (io.get(*input, &results), io.get(*input2, &results));
                let mut o = Buf::new(w, h, lin);
                for ((o, s), d) in o.px.iter_mut().zip(&a.px).zip(&b.px) {
                    let c = crate::raster::blend_premul(*mode, [s[0], s[1], s[2]], s[3], [d[0], d[1], d[2]], d[3]);
                    *o = [c[0], c[1], c[2], crate::raster::blend_alpha(*mode, s[3], d[3])];
                }
                o
            }
            FilterKind::Morphology { input, dilate, rx, ry } => {
                let mut b = io.owned(*input, i, &last_use, &mut results);
                let (rx, ry) = ((rx * sx).round(), (ry * sy).round());
                // Negative or zero radii disable the primitive: the result
                // is its input (Filter Effects 1).
                if rx < 0.0 || ry < 0.0 || (rx == 0.0 && ry == 0.0) || !rx.is_finite() || !ry.is_finite() {
                    b
                } else {
                    // Windows wider than the buffer behave the same: clamp.
                    let cap = (w + h) as f32;
                    morphology(&mut b, rx.min(cap) as usize, ry.min(cap) as usize, *dilate, stop);
                    b
                }
            }
            FilterKind::Tile { input, tile } => tile_buf(&io.get(*input, &results), &to_px(tile)),
            FilterKind::DropShadow {
                input,
                dx,
                dy,
                std_dev_x,
                std_dev_y,
                color,
            } => {
                let src = io.get(*input, &results);
                let c = premul_color(*color, lin);
                let mut shadow = Buf::new(w, h, lin);
                for (o, s) in shadow.px.iter_mut().zip(&src.px) {
                    *o = c.map(|v| v * s[3]);
                }
                blur(&mut shadow, std_dev_x * sx, std_dev_y * sy, stop);
                let mut shadow = offset(&shadow, dx * sx, dy * sy);
                for (o, s) in shadow.px.iter_mut().zip(&src.px) {
                    *o = composite(*s, *o, CompositeOp::Over);
                }
                shadow
            }
            FilterKind::Turbulence {
                base_freq_x,
                base_freq_y,
                octaves,
                seed,
                stitch,
                fractal_noise,
            } => turbulence(
                w,
                h,
                origin,
                &inv,
                &sub,
                TurbulenceParams {
                    freq: (*base_freq_x, *base_freq_y),
                    octaves: (*octaves).min(MAX_OCTAVES),
                    seed: *seed,
                    stitch: *stitch,
                    fractal: *fractal_noise,
                    tile: prim.subregion,
                },
                lin,
                stop,
            ),
            FilterKind::ConvolveMatrix {
                input,
                order_x,
                order_y,
                kernel,
                divisor,
                bias,
                target_x,
                target_y,
                edge,
                preserve_alpha,
            } => {
                let src = io.get(*input, &results);
                if *order_x == 0
                    || *order_y == 0
                    || *order_x > MAX_KERNEL
                    || *order_y > MAX_KERNEL
                    || kernel.len() != order_x * order_y
                    || target_x >= order_x
                    || target_y >= order_y
                {
                    Buf::new(w, h, lin)
                } else {
                    convolve(
                        &src,
                        *order_x,
                        *order_y,
                        kernel,
                        *divisor,
                        *bias,
                        (*target_x, *target_y),
                        *edge,
                        *preserve_alpha,
                        stop,
                    )
                }
            }
            FilterKind::DisplacementMap {
                input,
                input2,
                scale,
                x_channel,
                y_channel,
            } => {
                let (src, map) = (io.get(*input, &results), io.get(*input2, &results));
                let map = map.space(false);
                displace(&src, &map, scale * sx, scale * sy, *x_channel, *y_channel, stop)
            }
            FilterKind::DiffuseLighting {
                input,
                surface_scale,
                diffuse_constant,
                light,
                color,
            } => {
                let space = LightSpace {
                    t,
                    origin,
                    scale: (sx + sy) / 2.0,
                };
                let c = premul_color(Color::rgb(color.r, color.g, color.b), lin);
                lighting(
                    &io.get(*input, &results),
                    &sub,
                    *surface_scale,
                    &space.light(light),
                    [c[0], c[1], c[2]],
                    Shading::Diffuse { kd: *diffuse_constant },
                    lin,
                    stop,
                )
            }
            FilterKind::SpecularLighting {
                input,
                surface_scale,
                specular_constant,
                specular_exponent,
                light,
                color,
            } => {
                let space = LightSpace {
                    t,
                    origin,
                    scale: (sx + sy) / 2.0,
                };
                let c = premul_color(Color::rgb(color.r, color.g, color.b), lin);
                lighting(
                    &io.get(*input, &results),
                    &sub,
                    *surface_scale,
                    &space.light(light),
                    [c[0], c[1], c[2]],
                    Shading::Specular {
                        ks: *specular_constant,
                        exponent: *specular_exponent,
                    },
                    lin,
                    stop,
                )
            }
            FilterKind::Image { .. } => match images.get(i).and_then(Option::as_ref) {
                Some(b) if b.w == w && b.h == h => b.space(lin).into_owned(),
                _ => Buf::new(w, h, lin),
            },
            FilterKind::Unsupported => Buf::new(w, h, lin),
        };
        out.linear = lin;
        out.mask_to(&sub);
        live = live.saturating_sub(buf_bytes);
        results[i] = Some(out);
        alive[i] = true;
        // Free results no later primitive reads.
        for j in 0..i {
            if last_use[j] <= i && alive[j] {
                results[j] = None;
                alive[j] = false;
                live = live.saturating_sub(buf_bytes);
            }
        }
    }
    let mut out = results.pop().flatten()?.into_space(false);
    out.mask_to(&region);
    Some(out)
}

/// Where a primitive's inputs come from.
struct Inputs<'b> {
    source: &'b Buf,
    alpha: Option<&'b Buf>,
    /// Color space the primitive works in.
    lin: bool,
    w: usize,
    h: usize,
}

impl<'b> Inputs<'b> {
    /// An input, borrowed unless its color space must be converted.
    fn get<'r>(&self, inp: FilterInput, results: &'r [Option<Buf>]) -> Cow<'r, Buf>
    where
        'b: 'r,
    {
        let b = match inp {
            FilterInput::SourceGraphic => Some(self.source),
            FilterInput::SourceAlpha => self.alpha,
            FilterInput::Result(j) => results.get(j).and_then(Option::as_ref),
        };
        match b {
            // SourceAlpha has no color, so it is the same in either space.
            Some(b) if inp == FilterInput::SourceAlpha => Cow::Borrowed(b),
            Some(b) => b.space(self.lin),
            None => Cow::Owned(Buf::new(self.w, self.h, self.lin)),
        }
    }

    /// An input modified in place by primitive `i`: a result read for the
    /// last time is moved instead of copied.
    fn owned(&self, inp: FilterInput, i: usize, last_use: &[usize], results: &mut [Option<Buf>]) -> Buf {
        if let FilterInput::Result(j) = inp
            && last_use.get(j) == Some(&i)
            && let Some(b) = results.get_mut(j).and_then(Option::take)
        {
            return b.into_space(self.lin);
        }
        self.get(inp, results).into_owned()
    }
}

/// Maps light positions from user space to buffer pixels.
struct LightSpace {
    t: Transform,
    origin: (f32, f32),
    /// Average user → pixel scale, applied to heights.
    scale: f32,
}

/// A light source in buffer pixels.
enum PxLight {
    /// Unit vector towards the light.
    Distant([f32; 3]),
    Point([f32; 3]),
    Spot {
        pos: [f32; 3],
        /// Unit vector from the light towards its target.
        dir: [f32; 3],
        exponent: f32,
        /// Cosine of the cone half-angle.
        cos_cone: Option<f32>,
    },
}

impl LightSpace {
    fn point(&self, x: f32, y: f32, z: f32) -> [f32; 3] {
        let p = self.t.apply(Point::new(x, y));
        [p.x - self.origin.0, p.y - self.origin.1, z * self.scale]
    }

    fn light(&self, l: &LightSource) -> PxLight {
        match *l {
            LightSource::Distant { azimuth, elevation } => {
                let (az, el) = (azimuth.to_radians(), elevation.to_radians());
                PxLight::Distant([az.cos() * el.cos(), az.sin() * el.cos(), el.sin()])
            }
            LightSource::Point { x, y, z } => PxLight::Point(self.point(x, y, z)),
            LightSource::Spot {
                x,
                y,
                z,
                points_at_x,
                points_at_y,
                points_at_z,
                specular_exponent,
                limiting_cone_angle,
            } => {
                let pos = self.point(x, y, z);
                let at = self.point(points_at_x, points_at_y, points_at_z);
                PxLight::Spot {
                    pos,
                    dir: normalize([at[0] - pos[0], at[1] - pos[1], at[2] - pos[2]]),
                    // A non-positive focus is treated as 1, as other renderers do.
                    exponent: if specular_exponent > 0.0 {
                        specular_exponent
                    } else {
                        1.0
                    },
                    cos_cone: limiting_cone_angle.map(|a| a.abs().min(90.0).to_radians().cos()),
                }
            }
        }
    }
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if n > 0.0 && n.is_finite() {
        [v[0] / n, v[1] / n, v[2] / n]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[derive(Clone, Copy)]
enum Shading {
    Diffuse { kd: f32 },
    Specular { ks: f32, exponent: f32 },
}

/// Surface normal of the alpha bump map at (x, y), with the Sobel kernels
/// and edge factors of the Filter Effects specification.
fn surface_normal(alpha: &dyn Fn(usize, usize) -> f32, x: usize, y: usize, r: &PxRect, scale: f32) -> [f32; 3] {
    // One axis: central difference inside, one-sided at the edges; rows
    // across the axis weighted 1-2-1 where they exist.
    let derivative = |along_x: bool| -> f32 {
        let (p, lo, hi) = if along_x { (x, r.x0, r.x1) } else { (y, r.y0, r.y1) };
        let (q, qlo, qhi) = if along_x { (y, r.y0, r.y1) } else { (x, r.x0, r.x1) };
        let (a, b, span_central) = match (p > lo, p + 1 < hi) {
            (true, true) => (p - 1, p + 1, true),
            (false, true) => (p, p + 1, false),
            (true, false) => (p - 1, p, false),
            (false, false) => return 0.0,
        };
        let mut sum = 0.0;
        let mut weights = 0.0;
        for (dq, w) in [(-1i64, 1.0), (0, 2.0), (1, 1.0)] {
            let qq = q as i64 + dq;
            if qq < qlo as i64 || qq >= qhi as i64 {
                continue;
            }
            let qq = qq as usize;
            let (va, vb) = if along_x {
                (alpha(a, qq), alpha(b, qq))
            } else {
                (alpha(qq, a), alpha(qq, b))
            };
            sum += w * (vb - va);
            weights += w;
        }
        let factor = if span_central { 1.0 } else { 2.0 } / weights;
        sum * factor
    };
    normalize([-scale * derivative(true), -scale * derivative(false), 1.0])
}

/// `feDiffuseLighting` / `feSpecularLighting` over the subregion `sub`.
#[expect(clippy::too_many_arguments, reason = "mirrors the primitive's attributes")]
fn lighting(
    src: &Buf,
    sub: &PxRect,
    surface_scale: f32,
    light: &PxLight,
    color: [f32; 3],
    shading: Shading,
    lin: bool,
    stop: Stop<'_>,
) -> Buf {
    let (w, h) = (src.w, src.h);
    let mut out = Buf::new(w, h, lin);
    if sub.x0 >= sub.x1 || sub.y0 >= sub.y1 || !surface_scale.is_finite() {
        return out;
    }
    let alpha = |x: usize, y: usize| src.px[y * w + x][3];
    for y in sub.y0..sub.y1 {
        if stop.at_row(y) {
            break;
        }
        for x in sub.x0..sub.x1 {
            let n = surface_normal(&alpha, x, y, sub, surface_scale);
            let z = surface_scale * alpha(x, y);
            let (l, lc) = match *light {
                PxLight::Distant(l) => (l, color),
                PxLight::Point(p) => (normalize([p[0] - x as f32, p[1] - y as f32, p[2] - z]), color),
                PxLight::Spot {
                    pos,
                    dir,
                    exponent,
                    cos_cone,
                } => {
                    let l = normalize([pos[0] - x as f32, pos[1] - y as f32, pos[2] - z]);
                    let minus_l_dot_s = -dot(l, dir);
                    let k = if minus_l_dot_s <= 0.0 || cos_cone.is_some_and(|c| minus_l_dot_s < c) {
                        0.0
                    } else {
                        minus_l_dot_s.powf(exponent)
                    };
                    let k = if k.is_finite() { k } else { 0.0 };
                    (l, color.map(|c| c * k))
                }
            };
            out.px[y * w + x] = match shading {
                Shading::Diffuse { kd } => {
                    let f = (kd * dot(n, l)).max(0.0);
                    [(f * lc[0]).min(1.0), (f * lc[1]).min(1.0), (f * lc[2]).min(1.0), 1.0]
                }
                Shading::Specular { ks, exponent } => {
                    let hv = normalize([l[0], l[1], l[2] + 1.0]);
                    let f = ks * dot(n, hv).max(0.0).powf(exponent);
                    let f = if f.is_finite() { f } else { 0.0 };
                    let c = lc.map(|c| (f * c).clamp_safe(0.0, 1.0));
                    // Alpha is the brightest channel, so `c` is premultiplied.
                    [c[0], c[1], c[2], c[0].max(c[1]).max(c[2])]
                }
            };
        }
    }
    out
}

fn premul_color(c: Color, linear: bool) -> [f32; 4] {
    let a = c.a as f32 / 255.0;
    let f = |v: u8| {
        let v = v as f32 / 255.0;
        (if linear { srgb_to_linear(v) } else { v }) * a
    };
    [f(c.r), f(c.g), f(c.b), a]
}

fn unpremul(p: [f32; 4]) -> [f32; 4] {
    if p[3] <= 0.0 {
        [0.0; 4]
    } else {
        [p[0] / p[3], p[1] / p[3], p[2] / p[3], p[3]]
    }
}

fn repremul(c: [f32; 4]) -> [f32; 4] {
    let a = c[3].clamp_safe(0.0, 1.0);
    [
        c[0].clamp_safe(0.0, 1.0) * a,
        c[1].clamp_safe(0.0, 1.0) * a,
        c[2].clamp_safe(0.0, 1.0) * a,
        a,
    ]
}

fn color_matrix(p: [f32; 4], m: &[f32; 20]) -> [f32; 4] {
    let c = unpremul(p);
    let row =
        |r: usize| m[r * 5] * c[0] + m[r * 5 + 1] * c[1] + m[r * 5 + 2] * c[2] + m[r * 5 + 3] * c[3] + m[r * 5 + 4];
    repremul([row(0), row(1), row(2), row(3)])
}

fn transfer_one(c: f32, f: &TransferFn) -> f32 {
    match f {
        TransferFn::Identity => c,
        TransferFn::Table(v) if v.len() >= 2 => {
            let n = (v.len() - 1) as f32;
            let k = ((c * n).floor() as usize).min(v.len() - 2);
            v[k] + (c * n - k as f32) * (v[k + 1] - v[k])
        }
        TransferFn::Table(v) => v.first().copied().unwrap_or(c),
        TransferFn::Discrete(v) if !v.is_empty() => {
            let k = ((c * v.len() as f32).floor() as usize).min(v.len() - 1);
            v[k]
        }
        TransferFn::Discrete(_) => c,
        TransferFn::Linear { slope, intercept } => slope * c + intercept,
        TransferFn::Gamma {
            amplitude,
            exponent,
            offset,
        } => amplitude * c.powf(*exponent) + offset,
    }
}

fn transfer(p: [f32; 4], funcs: &[TransferFn; 4]) -> [f32; 4] {
    let c = unpremul(p);
    repremul([0, 1, 2, 3].map(|k| transfer_one(c[k].clamp_safe(0.0, 1.0), &funcs[k])))
}

fn composite(a: [f32; 4], b: [f32; 4], op: CompositeOp) -> [f32; 4] {
    let (aa, ba) = (a[3], b[3]);
    match op {
        CompositeOp::Over => [0, 1, 2, 3].map(|k| a[k] + b[k] * (1.0 - aa)),
        CompositeOp::In => a.map(|v| v * ba),
        CompositeOp::Out => a.map(|v| v * (1.0 - ba)),
        CompositeOp::Atop => [0, 1, 2, 3].map(|k| a[k] * ba + b[k] * (1.0 - aa)),
        CompositeOp::Xor => [0, 1, 2, 3].map(|k| a[k] * (1.0 - ba) + b[k] * (1.0 - aa)),
        CompositeOp::Arithmetic { k1, k2, k3, k4 } => {
            let r = [0, 1, 2, 3].map(|k| (k1 * a[k] * b[k] + k2 * a[k] + k3 * b[k] + k4).clamp_safe(0.0, 1.0));
            [r[0].min(r[3]), r[1].min(r[3]), r[2].min(r[3]), r[3]]
        }
    }
}

/// Box blur of one line with window `[i - left, i + right]`, transparent
/// outside (running sum: O(n) for any size).
fn box_line(src: &[[f32; 4]], dst: &mut [[f32; 4]], left: usize, right: usize) {
    let n = src.len();
    let size = (left + right + 1) as f32;
    let mut sum = [0f32; 4];
    for p in src.iter().take(right.min(n)) {
        for k in 0..4 {
            sum[k] += p[k];
        }
    }
    for i in 0..n {
        if let Some(p) = src.get(i + right) {
            for k in 0..4 {
                sum[k] += p[k];
            }
        }
        dst[i] = sum.map(|v| (v / size).max(0.0));
        if i >= left {
            let p = src[i - left];
            for k in 0..4 {
                sum[k] -= p[k];
            }
        }
    }
}

/// Gaussian blur: exact kernel for small deviations, three box blurs
/// (as the specification allows) otherwise.
fn blur(b: &mut Buf, sdx: f32, sdy: f32, stop: Stop<'_>) {
    let (w, h) = (b.w, b.h);
    let pass = |b: &mut Buf, sd: f32, horizontal: bool| {
        if sd.is_nan() || sd <= 0.0 || !sd.is_finite() {
            return;
        }
        let (len, count) = if horizontal { (w, h) } else { (h, w) };
        let mut line = vec![[0f32; 4]; len];
        let mut tmp = vec![[0f32; 4]; len];
        let read = |b: &Buf, line: &mut Vec<[f32; 4]>, i: usize| {
            for (j, l) in line.iter_mut().enumerate() {
                *l = if horizontal { b.px[i * w + j] } else { b.px[j * w + i] };
            }
        };
        if sd < 2.0 {
            let r = (sd * 3.0).ceil() as usize;
            let weights: Vec<f32> = (0..=2 * r)
                .map(|k| {
                    let d = k as f32 - r as f32;
                    (-d * d / (2.0 * sd * sd)).exp()
                })
                .collect();
            let total: f32 = weights.iter().sum();
            for i in 0..count {
                if stop.at_row(i) {
                    return;
                }
                read(b, &mut line, i);
                for (j, out) in tmp.iter_mut().enumerate() {
                    let mut acc = [0f32; 4];
                    for (k, wgt) in weights.iter().enumerate() {
                        let idx = j as isize + k as isize - r as isize;
                        if idx >= 0 && (idx as usize) < len {
                            let p = line[idx as usize];
                            for c in 0..4 {
                                acc[c] += p[c] * wgt;
                            }
                        }
                    }
                    *out = acc.map(|v| v / total);
                }
                for (j, v) in tmp.iter().enumerate() {
                    if horizontal {
                        b.px[i * w + j] = *v;
                    } else {
                        b.px[j * w + i] = *v;
                    }
                }
            }
            return;
        }
        let d = ((sd * 3.0 * (2.0 * std::f32::consts::PI).sqrt() / 4.0) + 0.5)
            .floor()
            .min(len as f32 * 2.0) as usize;
        let d = d.max(1);
        let (l1, r1, l3, r3) = if d % 2 == 1 {
            (d / 2, d / 2, d / 2, d / 2)
        } else {
            (d / 2, d / 2 - 1, d / 2 - 1, d / 2)
        };
        for i in 0..count {
            if stop.at_row(i) {
                return;
            }
            read(b, &mut line, i);
            box_line(&line, &mut tmp, l1, r1);
            box_line(&tmp, &mut line, r1, l1);
            if d % 2 == 1 {
                box_line(&line, &mut tmp, l3, r3);
            } else {
                box_line(&line, &mut tmp, d / 2, d / 2);
            }
            for (j, v) in tmp.iter().enumerate() {
                if horizontal {
                    b.px[i * w + j] = *v;
                } else {
                    b.px[j * w + i] = *v;
                }
            }
        }
    };
    pass(b, sdx, true);
    pass(b, sdy, false);
}

fn offset(b: &Buf, dx: f32, dy: f32) -> Buf {
    let mut o = Buf::new(b.w, b.h, b.linear);
    if !(dx.is_finite() && dy.is_finite()) {
        return o;
    }
    // Offsets beyond the buffer just produce transparency; clamping keeps
    // the index arithmetic far from overflow.
    let lim = (b.w + b.h) as f32 + 1.0;
    let (dx, dy) = (
        dx.round().clamp_safe(-lim, lim) as i64,
        dy.round().clamp_safe(-lim, lim) as i64,
    );
    for y in 0..b.h {
        let sy = y as i64 - dy;
        if sy < 0 || sy >= b.h as i64 {
            continue;
        }
        for x in 0..b.w {
            let sx = x as i64 - dx;
            if sx >= 0 && sx < b.w as i64 {
                o.px[y * b.w + x] = b.px[sy as usize * b.w + sx as usize];
            }
        }
    }
    o
}

/// Sliding-window min/max over one line (monotone deque: O(n) for any radius).
fn morph_line(src: &[[f32; 4]], dst: &mut [[f32; 4]], r: usize, dilate: bool) {
    let n = src.len();
    for k in 0..4 {
        let better = |a: f32, b: f32| if dilate { a >= b } else { a <= b };
        let mut dq: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
        let mut next = 0usize;
        for (i, out) in dst.iter_mut().enumerate().take(n) {
            let hi = (i + r).min(n - 1);
            while next <= hi {
                while dq.back().is_some_and(|&j| better(src[next][k], src[j][k])) {
                    dq.pop_back();
                }
                dq.push_back(next);
                next += 1;
            }
            while dq.front().is_some_and(|&j| j + r < i) {
                dq.pop_front();
            }
            // Outside the buffer counts as transparent black.
            let edge = i < r || i + r >= n;
            let v = dq.front().map_or(0.0, |&j| src[j][k]);
            out[k] = if edge && !dilate { 0.0 } else { v };
        }
    }
}

fn morphology(b: &mut Buf, rx: usize, ry: usize, dilate: bool, stop: Stop<'_>) {
    let (w, h) = (b.w, b.h);
    let mut line = vec![[0f32; 4]; w.max(h)];
    let mut out = vec![[0f32; 4]; w.max(h)];
    for y in 0..h {
        if stop.at_row(y) {
            return;
        }
        line[..w].copy_from_slice(&b.px[y * w..(y + 1) * w]);
        morph_line(&line[..w], &mut out[..w], rx, dilate);
        b.px[y * w..(y + 1) * w].copy_from_slice(&out[..w]);
    }
    for x in 0..w {
        if stop.at_row(x) {
            return;
        }
        for y in 0..h {
            line[y] = b.px[y * w + x];
        }
        morph_line(&line[..h], &mut out[..h], ry, dilate);
        for y in 0..h {
            b.px[y * w + x] = out[y];
        }
    }
}

fn tile_buf(b: &Buf, tile: &PxRect) -> Buf {
    let mut o = Buf::new(b.w, b.h, b.linear);
    let (tw, th) = (tile.x1.saturating_sub(tile.x0), tile.y1.saturating_sub(tile.y0));
    if tw == 0 || th == 0 {
        return o;
    }
    for y in 0..b.h {
        let sy = tile.y0 + (y + th - tile.y0 % th) % th;
        for x in 0..b.w {
            let sx = tile.x0 + (x + tw - tile.x0 % tw) % tw;
            if sx < b.w && sy < b.h {
                o.px[y * b.w + x] = b.px[sy * b.w + sx];
            }
        }
    }
    o
}

/// `v` limited to `0..=hi`, with NaN mapped to 0 and infinities saturated.
/// `hi` must be finite and non-negative. Unlike `clamp`, this never panics
/// and never returns NaN.
fn saturate(v: f32, hi: f32) -> f32 {
    v.max(0.0).min(hi)
}

#[expect(clippy::too_many_arguments, reason = "mirrors the primitive's attributes")]
fn convolve(
    b: &Buf,
    ox: usize,
    oy: usize,
    kernel: &[f32],
    divisor: f32,
    bias: f32,
    target: (usize, usize),
    edge: EdgeMode,
    preserve_alpha: bool,
    stop: Stop<'_>,
) -> Buf {
    let mut o = Buf::new(b.w, b.h, b.linear);
    // Kernel values are finite or not, and their sum can overflow: the
    // default divisor is the sum only when it is finite and non-zero, and
    // 1 otherwise (as for a zero sum, per spec).
    let sum: f32 = kernel.iter().sum();
    let div = if divisor != 0.0 && divisor.is_finite() {
        divisor
    } else if sum != 0.0 && sum.is_finite() {
        sum
    } else {
        1.0
    };
    let bias = if bias.is_finite() { bias } else { 0.0 };
    let fetch = |x: i64, y: i64| -> [f32; 4] {
        let (w, h) = (b.w as i64, b.h as i64);
        let (x, y) = match edge {
            EdgeMode::Duplicate => (x.clamp(0, w - 1), y.clamp(0, h - 1)),
            EdgeMode::Wrap => (x.rem_euclid(w), y.rem_euclid(h)),
            EdgeMode::None => {
                if x < 0 || y < 0 || x >= w || y >= h {
                    return [0.0; 4];
                }
                (x, y)
            }
        };
        let p = b.px[y as usize * b.w + x as usize];
        if preserve_alpha { unpremul(p) } else { p }
    };
    for y in 0..b.h {
        if stop.at_row(y) {
            break;
        }
        for x in 0..b.w {
            let mut acc = [0f32; 4];
            for j in 0..oy {
                for i in 0..ox {
                    // The kernel is applied rotated by 180° (per spec).
                    let kv = kernel[(oy - 1 - j) * ox + (ox - 1 - i)];
                    let p = fetch(
                        x as i64 - target.0 as i64 + i as i64,
                        y as i64 - target.1 as i64 + j as i64,
                    );
                    for k in 0..4 {
                        acc[k] += p[k] * kv;
                    }
                }
            }
            let src = b.px[y * b.w + x];
            // The sums can be ±inf or NaN (huge or non-finite kernel and
            // bias values): `saturate` keeps every channel, and so the
            // colour bound `a`, finite and in range.
            o.px[y * b.w + x] = if preserve_alpha {
                let a = src[3];
                let c = [0, 1, 2].map(|k| saturate(acc[k] / div + bias, 1.0) * a);
                [c[0], c[1], c[2], a]
            } else {
                let a = saturate(acc[3] / div + bias, 1.0);
                let c = [0, 1, 2].map(|k| saturate(acc[k] / div + bias * a, a));
                [c[0], c[1], c[2], a]
            };
        }
    }
    o
}

fn displace(src: &Buf, map: &Buf, sx: f32, sy: f32, xc: usize, yc: usize, stop: Stop<'_>) -> Buf {
    let mut o = Buf::new(src.w, src.h, src.linear);
    if !(sx.is_finite() && sy.is_finite()) {
        return o;
    }
    for y in 0..src.h {
        if stop.at_row(y) {
            break;
        }
        for x in 0..src.w {
            let m = unpremul(map.px[y * src.w + x]);
            let dx = sx * (m[xc.min(3)] - 0.5);
            let dy = sy * (m[yc.min(3)] - 0.5);
            let (fx, fy) = ((x as f32 + dx).round(), (y as f32 + dy).round());
            if fx >= 0.0 && fy >= 0.0 && (fx as usize) < src.w && (fy as usize) < src.h {
                o.px[y * src.w + x] = src.px[fy as usize * src.w + fx as usize];
            }
        }
    }
    o
}

#[derive(Clone, Copy)]
struct TurbulenceParams {
    freq: (f32, f32),
    octaves: u32,
    seed: f32,
    stitch: bool,
    fractal: bool,
    tile: Rect,
}

/// Perlin turbulence following the reference code in the SVG specification.
struct Noise {
    lattice: [usize; 514],
    gradient: Vec<[[f64; 2]; 514]>,
}

const BSIZE: usize = 0x100;
const BM: usize = 0xff;
const PERLIN_N: f64 = 4096.0;

impl Noise {
    #[expect(
        clippy::needless_range_loop,
        reason = "mirrors the reference code in the SVG specification"
    )]
    fn new(seed: f32) -> Noise {
        // Park–Miller "minimal standard" generator, as in the spec. The
        // seed is truncated toward zero first (Filter Effects 1).
        let mut s = seed.trunc() as i64;
        if s <= 0 {
            s = -(s % 2_147_483_646) + 1;
        }
        if s > 2_147_483_646 {
            s = 2_147_483_646;
        }
        let mut random = || {
            s = 16807 * (s % 127_773) - 2836 * (s / 127_773);
            if s <= 0 {
                s += 2_147_483_647;
            }
            s
        };
        let mut lattice = [0usize; 514];
        let mut gradient = vec![[[0f64; 2]; 514]; 4];
        for k in 0..4 {
            for i in 0..BSIZE {
                lattice[i] = i;
                for j in 0..2 {
                    gradient[k][i][j] = ((random() % (2 * BSIZE as i64)) - BSIZE as i64) as f64 / BSIZE as f64;
                }
                let g = gradient[k][i];
                let len = (g[0] * g[0] + g[1] * g[1]).sqrt();
                if len > 0.0 {
                    gradient[k][i] = [g[0] / len, g[1] / len];
                }
            }
        }
        for i in (1..BSIZE).rev() {
            let j = (random() as usize) % BSIZE;
            lattice.swap(i, j);
        }
        for i in 0..BSIZE + 2 {
            lattice[BSIZE + i] = lattice[i];
            for k in 0..4 {
                gradient[k][BSIZE + i] = gradient[k][i];
            }
        }
        Noise { lattice, gradient }
    }

    fn noise2(&self, channel: usize, vx: f64, vy: f64, stitch: Option<(usize, usize, usize, usize)>) -> f64 {
        let s_curve = |t: f64| t * t * (3.0 - 2.0 * t);
        let lerp = |t: f64, a: f64, b: f64| a + t * (b - a);
        // Lattice cell and fractional position. `floor` + `rem_euclid` keep
        // this exact for normal inputs and overflow-free for huge ones.
        let cell = |v: f64| -> (usize, f64) {
            let t = v + PERLIN_N;
            if !t.is_finite() {
                return (0, 0.0);
            }
            let f = t.floor();
            (f.rem_euclid(BSIZE as f64) as usize & BM, t - f)
        };
        let (bx, rx0) = cell(vx);
        let (by, ry0) = cell(vy);
        let (mut bx0, mut bx1) = (bx, (bx + 1) & BM);
        let (mut by0, mut by1) = (by, (by + 1) & BM);
        let rx1 = rx0 - 1.0;
        let ry1 = ry0 - 1.0;
        if let Some((w, h, wrap_x, wrap_y)) = stitch {
            // The reference code uses C ints that may go negative before
            // the final `& BM`; wrapping arithmetic reproduces that exactly.
            if bx0 >= wrap_x {
                bx0 = bx0.wrapping_sub(w);
            }
            if bx1 >= wrap_x {
                bx1 = bx1.wrapping_sub(w);
            }
            if by0 >= wrap_y {
                by0 = by0.wrapping_sub(h);
            }
            if by1 >= wrap_y {
                by1 = by1.wrapping_sub(h);
            }
        }
        let (bx0, bx1, by0, by1) = (bx0 & BM, bx1 & BM, by0 & BM, by1 & BM);
        let i = self.lattice[bx0];
        let j = self.lattice[bx1];
        let b00 = self.lattice[i + by0];
        let b10 = self.lattice[j + by0];
        let b01 = self.lattice[i + by1];
        let b11 = self.lattice[j + by1];
        let sx = s_curve(rx0);
        let sy = s_curve(ry0);
        let g = &self.gradient[channel];
        let dot = |q: [f64; 2], x: f64, y: f64| x * q[0] + y * q[1];
        let a = lerp(sx, dot(g[b00], rx0, ry0), dot(g[b10], rx1, ry0));
        let b = lerp(sx, dot(g[b01], rx0, ry1), dot(g[b11], rx1, ry1));
        lerp(sy, a, b)
    }
}

#[expect(clippy::too_many_arguments, reason = "mirrors the primitive's attributes")]
fn turbulence(
    w: usize,
    h: usize,
    origin: (f32, f32),
    inv: &Transform,
    sub: &PxRect,
    p: TurbulenceParams,
    linear: bool,
    stop: Stop<'_>,
) -> Buf {
    let mut o = Buf::new(w, h, linear);
    if !(p.freq.0 >= 0.0 && p.freq.1 >= 0.0 && p.freq.0.is_finite() && p.freq.1.is_finite()) {
        return o;
    }
    let noise = Noise::new(p.seed);
    let (mut fx, mut fy) = (p.freq.0 as f64, p.freq.1 as f64);
    let tile = p.tile;
    let mut stitch = None;
    if p.stitch && tile.width() > 0.0 && tile.height() > 0.0 {
        let (tw, th) = (tile.width() as f64, tile.height() as f64);
        if fx != 0.0 {
            let lo = (tw * fx).floor() / tw;
            let hi = (tw * fx).ceil() / tw;
            fx = if lo > 0.0 && fx / lo < hi / fx { lo } else { hi };
        }
        if fy != 0.0 {
            let lo = (th * fy).floor() / th;
            let hi = (th * fy).ceil() / th;
            fy = if lo > 0.0 && fy / lo < hi / fy { lo } else { hi };
        }
        let sw = (tw * fx + 0.5) as usize;
        let sh = (th * fy + 0.5) as usize;
        let wrap_x = ((tile.x0 as f64 * fx + PERLIN_N) as usize).saturating_add(sw);
        let wrap_y = ((tile.y0 as f64 * fy + PERLIN_N) as usize).saturating_add(sh);
        stitch = Some((sw, sh, wrap_x, wrap_y));
    }
    for y in sub.y0..sub.y1 {
        if stop.at_row(y) {
            break;
        }
        for x in sub.x0..sub.x1 {
            let pt = inv.apply(Point::new(x as f32 + 0.5 + origin.0, y as f32 + 0.5 + origin.1));
            let mut c = [0f64; 4];
            for (ch, cv) in c.iter_mut().enumerate() {
                let (mut vx, mut vy) = (pt.x as f64 * fx, pt.y as f64 * fy);
                let mut sum = 0.0;
                let mut ratio = 1.0;
                let mut st = stitch;
                for _ in 0..p.octaves {
                    let n = noise.noise2(ch, vx, vy, st);
                    sum += if p.fractal { n / ratio } else { n.abs() / ratio };
                    vx *= 2.0;
                    vy *= 2.0;
                    ratio *= 2.0;
                    if let Some((sw, sh, wx, wy)) = st.as_mut() {
                        *sw = sw.saturating_mul(2);
                        *sh = sh.saturating_mul(2);
                        *wx = wx.saturating_mul(2).saturating_sub(PERLIN_N as usize);
                        *wy = wy.saturating_mul(2).saturating_sub(PERLIN_N as usize);
                    }
                }
                *cv = if p.fractal { (sum + 1.0) / 2.0 } else { sum };
            }
            let a = c[3].clamp_safe(0.0, 1.0) as f32;
            o.px[y * w + x] = [
                c[0].clamp_safe(0.0, 1.0) as f32 * a,
                c[1].clamp_safe(0.0, 1.0) as f32 * a,
                c[2].clamp_safe(0.0, 1.0) as f32 * a,
                a,
            ];
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, c: [f32; 4]) -> Buf {
        let mut b = Buf::new(w, h, false);
        b.px.iter_mut().for_each(|p| *p = c);
        b
    }

    #[test]
    fn turbulence_seed_is_truncated() {
        let lattice = |seed: f32| Noise::new(seed).lattice;
        assert_eq!(lattice(1.5), lattice(1.0));
        assert_eq!(lattice(-1.9), lattice(-1.0));
        assert_ne!(lattice(2.0), lattice(1.0));
        // NaN and huge seeds stay in the generator's range.
        let _ = lattice(f32::NAN);
        let _ = lattice(f32::MAX);
        let _ = lattice(f32::MIN);
    }

    #[test]
    fn convolve_never_panics_on_extreme_values() {
        // Four 3e38 entries sum to +∞: the divisor once became ∞ and
        // ∞/∞ = NaN reached `clamp(0.0, NaN)`.
        let extremes = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            f32::MIN,
            3e38,
            0.0,
            1e-45,
        ];
        let mut src = Buf::new(4, 4, false);
        src.px.iter_mut().for_each(|p| *p = [0.5, 0.25, 1.0, 1.0]);
        // Miri runs a prime-strided sample of the 24 576 combinations (each
        // value still reaches every slot), plus the overflowing kernel above.
        let step = if cfg!(miri) { 97 } else { 1 };
        let mut case = 0usize;
        for &k in &extremes {
            for &k2 in &extremes {
                for &bias in &extremes {
                    for &divisor in &extremes {
                        for preserve_alpha in [false, true] {
                            for edge in [EdgeMode::Duplicate, EdgeMode::Wrap, EdgeMode::None] {
                                case += 1;
                                let overflow = k == 3e38 && k2 == 3e38 && divisor == 0.0 && bias == 0.0;
                                if !case.is_multiple_of(step) && !overflow {
                                    continue;
                                }
                                let kernel = [k, k2, k, k2];
                                let o = convolve(
                                    &src,
                                    2,
                                    2,
                                    &kernel,
                                    divisor,
                                    bias,
                                    (0, 0),
                                    edge,
                                    preserve_alpha,
                                    Stop::default(),
                                );
                                for p in &o.px {
                                    assert!(p.iter().all(|v| (0.0..=1.0).contains(v)), "{p:?}");
                                    assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3], "{p:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn blur_preserves_mass() {
        let mut b = Buf::new(64, 1, false);
        b.px[32] = [1.0; 4];
        blur(&mut b, 1.0, 0.0, Stop::default());
        let total: f32 = b.px.iter().map(|p| p[3]).sum();
        assert!((total - 1.0).abs() < 1e-3);
        let mut b = Buf::new(200, 1, false);
        b.px[100] = [1.0; 4];
        blur(&mut b, 10.0, 0.0, Stop::default());
        let total: f32 = b.px.iter().map(|p| p[3]).sum();
        assert!((total - 1.0).abs() < 1e-3, "{total}");
        assert!(b.px[100][3] < 0.05 && b.px[100][3] > 0.0);
    }

    #[test]
    fn morphology_erode_dilate() {
        let mut b = Buf::new(9, 1, false);
        b.px[4] = [1.0; 4];
        let mut d = b.clone();
        morphology(&mut d, 2, 0, true, Stop::default());
        assert_eq!(d.px.iter().filter(|p| p[3] > 0.5).count(), 5);
        let mut e = solid(9, 1, [1.0; 4]);
        morphology(&mut e, 2, 0, false, Stop::default());
        assert_eq!(e.px.iter().filter(|p| p[3] > 0.5).count(), 5);
    }

    #[test]
    fn composite_ops() {
        let a = [0.5, 0.0, 0.0, 0.5];
        let b = [0.0, 0.0, 1.0, 1.0];
        assert_eq!(composite(a, b, CompositeOp::In), a);
        assert_eq!(composite(a, b, CompositeOp::Out), [0.0; 4]);
        assert_eq!(composite(a, b, CompositeOp::Over), [0.5, 0.0, 0.5, 1.0]);
    }

    #[test]
    fn work_counts_kernels_and_conversions() {
        let r = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let p = |kind: FilterKind, lin: bool| FilterPrimitive {
            kind,
            subregion: r,
            linear_rgb: lin,
        };
        let f = |prims: Vec<FilterPrimitive>| Filter::new(r, Transform::IDENTITY, prims);
        let sg = FilterInput::SourceGraphic;
        let offset = |input| FilterKind::Offset {
            input,
            dx: 0.0,
            dy: 0.0,
        };
        // Base 4 plus a copy; reading the sRGB source in linearRGB and
        // converting the output back cost one conversion each.
        assert_eq!(work_per_pixel(&f(vec![p(offset(sg), false)])), 5);
        assert_eq!(work_per_pixel(&f(vec![p(offset(sg), true)])), 5 + 2 * CONVERSION_WORK);
        // SourceAlpha has no colour to convert.
        assert_eq!(
            work_per_pixel(&f(vec![p(offset(FilterInput::SourceAlpha), true)])),
            5 + CONVERSION_WORK
        );
        // Alternating spaces convert at every step.
        let chain = |alt: bool| {
            f((0..4)
                .map(|i| {
                    let input = if i == 0 { sg } else { FilterInput::Result(i - 1) };
                    p(offset(input), alt && i % 2 == 1)
                })
                .collect())
        };
        assert_eq!(work_per_pixel(&chain(false)), 8);
        assert_eq!(work_per_pixel(&chain(true)), 8 + 3 * CONVERSION_WORK + CONVERSION_WORK);
        // Each merge input is a pass, beyond the parser's 256 too.
        let merge = |n: usize| work_per_pixel(&f(vec![p(FilterKind::Merge { inputs: vec![sg; n] }, false)]));
        assert_eq!(merge(1000), 4 + 2000);
        // Gamma channels cost more than identity ones.
        let id = TransferFn::Identity;
        let g = TransferFn::Gamma {
            amplitude: 1.0,
            exponent: 0.5,
            offset: 0.0,
        };
        let ct = |funcs| work_per_pixel(&f(vec![p(FilterKind::ComponentTransfer { input: sg, funcs }, false)]));
        assert_eq!(ct([id.clone(), id.clone(), id.clone(), id]), 4 + 3);
        assert_eq!(ct([g.clone(), g.clone(), g.clone(), g]), 4 + 3 + 4 + 1);
    }

    #[test]
    fn blur_work_follows_the_device_kernel() {
        // Skipped passes cost nothing; the exact kernel grows with its taps
        // up to the box blur's constant cost.
        assert_eq!(blur_axis_work(0.0), 0);
        assert_eq!(blur_axis_work(f32::NAN), 0);
        assert_eq!(blur_axis_work(-1.0), 0);
        assert_eq!(blur_axis_work(0.3), 2);
        assert_eq!(blur_axis_work(1.9), 5);
        assert_eq!(blur_axis_work(2.0), 4);
        assert_eq!(blur_axis_work(f32::INFINITY), 0);
        // A deviation of 1 user unit is 4 device pixels at scale 4.
        assert_eq!(blur_work(1.0, 1.0, (4.0, 4.0)), 1 + 4 + 4);
        assert_eq!(blur_work(1.0, 0.0, (0.25, 1.0)), 1 + 2);
    }

    #[test]
    fn color_space_roundtrip() {
        for v in [0.0, 0.01, 0.2, 0.5, 0.9, 1.0] {
            assert!((linear_to_srgb(srgb_to_linear(v)) - v).abs() < 1e-4);
        }
    }
}

/// Calibration of [`primitive_work`] and [`CONVERSION_WORK`]: times each
/// primitive kind in a chain of 9 against a chain of 1 (so the fixed costs
/// cancel), in one colour space and alternating, and prints measured units
/// over charged units. Run it in release after changing a kernel:
///
/// ```sh
/// cargo test --release --lib filter::calibrate -- --ignored --nocapture
/// CALIBRATE_SIZE=1024 cargo test --release --lib filter::calibrate -- --ignored --nocapture
/// ```
///
/// At the weights' introduction (Apple Silicon, 384² and 1024²) every
/// ratio was between 0.4 and 1.1: no primitive is charged below its cost,
/// the cheap copies (offset, tile, displacement) are charged up to 2×.
#[cfg(test)]
mod calibrate {
    use super::*;

    type Make = Box<dyn Fn(FilterInput) -> FilterKind>;

    fn time(f: &Filter, src: &Buf) -> f64 {
        let mut best = f64::MAX;
        for _ in 0..3 {
            let t = std::time::Instant::now();
            assert!(apply(f, src, &[], (0.0, 0.0), usize::MAX, Stop::default()).is_some());
            best = best.min(t.elapsed().as_secs_f64());
        }
        best * 1e9 / (src.w * src.h) as f64
    }

    #[test]
    #[ignore = "timing table: cargo test --release --lib filter::calibrate -- --ignored --nocapture"]
    fn table() {
        let n: usize = std::env::var("CALIBRATE_SIZE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(384);
        let s = n as f32;
        let region = Rect::from_xywh(0.0, 0.0, s, s);
        let mut src = Buf::new(n, n, false);
        for (i, p) in src.px.iter_mut().enumerate() {
            let (x, y) = ((i % n) as f32 / s, (i / n) as f32 / s);
            let a = 0.3 + 0.7 * ((x * 7.0 + y * 3.0).sin() * 0.5 + 0.5);
            *p = [x * a, y * a, (1.0 - x) * a, a];
        }
        let gamma = TransferFn::Gamma {
            amplitude: 1.0,
            exponent: 0.7,
            offset: 0.0,
        };
        let lin = TransferFn::Linear {
            slope: 0.9,
            intercept: 0.05,
        };
        let table = TransferFn::Table(vec![0.0, 0.3, 0.8, 1.0]);
        let id = TransferFn::Identity;
        let ct = |f: [TransferFn; 4]| -> Make {
            Box::new(move |input| FilterKind::ComponentTransfer {
                input,
                funcs: f.clone(),
            })
        };
        let conv = |o: usize| -> Make {
            Box::new(move |input| FilterKind::ConvolveMatrix {
                input,
                order_x: o,
                order_y: o,
                kernel: vec![1.0; o * o],
                divisor: 0.0,
                bias: 0.0,
                target_x: o / 2,
                target_y: o / 2,
                edge: EdgeMode::Duplicate,
                preserve_alpha: false,
            })
        };
        let blur = |sd: f32| -> Make {
            Box::new(move |input| FilterKind::GaussianBlur {
                input,
                std_dev_x: sd,
                std_dev_y: sd,
            })
        };
        let shadow = |sd: f32| -> Make {
            Box::new(move |input| FilterKind::DropShadow {
                input,
                dx: 3.0,
                dy: 3.0,
                std_dev_x: sd,
                std_dev_y: sd,
                color: Color::BLACK,
            })
        };
        let morph = |r: f32| -> Make {
            Box::new(move |input| FilterKind::Morphology {
                input,
                dilate: true,
                rx: r,
                ry: r,
            })
        };
        let turb = |o: u32| -> Make {
            Box::new(move |_| FilterKind::Turbulence {
                base_freq_x: 0.05,
                base_freq_y: 0.05,
                octaves: o,
                seed: 1.0,
                stitch: false,
                fractal_noise: false,
            })
        };
        let white = Color::rgb(255, 255, 255);
        let distant = LightSource::Distant {
            azimuth: 30.0,
            elevation: 40.0,
        };
        let spot = LightSource::Spot {
            x: 100.0,
            y: 100.0,
            z: 50.0,
            points_at_x: 200.0,
            points_at_y: 200.0,
            points_at_z: 0.0,
            specular_exponent: 3.0,
            limiting_cone_angle: Some(40.0),
        };
        let light = |specular: bool, light: LightSource| -> Make {
            Box::new(move |input| {
                if specular {
                    FilterKind::SpecularLighting {
                        input,
                        surface_scale: 3.0,
                        specular_constant: 1.0,
                        specular_exponent: 20.0,
                        light,
                        color: white,
                    }
                } else {
                    FilterKind::DiffuseLighting {
                        input,
                        surface_scale: 3.0,
                        diffuse_constant: 1.0,
                        light,
                        color: white,
                    }
                }
            })
        };
        let mut hue = [0.0f32; 20];
        for (i, v) in hue.iter_mut().enumerate() {
            *v = 0.1 + i as f32 * 0.03;
        }
        let cases: Vec<(&str, Make)> = vec![
            (
                "offset",
                Box::new(|input| FilterKind::Offset {
                    input,
                    dx: 1.0,
                    dy: 1.0,
                }),
            ),
            ("flood", Box::new(move |_| FilterKind::Flood { color: white })),
            (
                "matrix",
                Box::new(move |input| FilterKind::ColorMatrix { input, matrix: hue }),
            ),
            ("ct identity", ct([id.clone(), id.clone(), id.clone(), id])),
            ("ct linear", ct([lin.clone(), lin.clone(), lin.clone(), lin])),
            ("ct table", ct([table.clone(), table.clone(), table.clone(), table])),
            (
                "ct gamma1",
                ct([
                    gamma.clone(),
                    TransferFn::Identity,
                    TransferFn::Identity,
                    TransferFn::Identity,
                ]),
            ),
            ("ct gamma4", ct([gamma.clone(), gamma.clone(), gamma.clone(), gamma])),
            (
                "composite over",
                Box::new(|input| FilterKind::Composite {
                    input,
                    input2: FilterInput::SourceGraphic,
                    op: CompositeOp::Over,
                }),
            ),
            (
                "composite arith",
                Box::new(|input| FilterKind::Composite {
                    input,
                    input2: FilterInput::SourceGraphic,
                    op: CompositeOp::Arithmetic {
                        k1: 0.1,
                        k2: 0.5,
                        k3: 0.5,
                        k4: 0.0,
                    },
                }),
            ),
            (
                "merge 4",
                Box::new(|input| FilterKind::Merge {
                    inputs: vec![input, input, input, input],
                }),
            ),
            (
                "blend multiply",
                Box::new(|input| FilterKind::Blend {
                    input,
                    input2: FilterInput::SourceGraphic,
                    mode: BlendMode::Multiply,
                }),
            ),
            (
                "blend hue",
                Box::new(|input| FilterKind::Blend {
                    input,
                    input2: FilterInput::SourceGraphic,
                    mode: BlendMode::Hue,
                }),
            ),
            (
                "tile",
                Box::new(|input| FilterKind::Tile {
                    input,
                    tile: Rect::from_xywh(10.0, 10.0, 40.0, 40.0),
                }),
            ),
            (
                "displace",
                Box::new(|input| FilterKind::DisplacementMap {
                    input,
                    input2: FilterInput::SourceGraphic,
                    scale: 20.0,
                    x_channel: 0,
                    y_channel: 1,
                }),
            ),
            ("blur 0.3", blur(0.3)),
            ("blur 1", blur(1.0)),
            ("blur 1.9", blur(1.9)),
            ("blur 2", blur(2.0)),
            ("blur 50", blur(50.0)),
            ("shadow 1.9", shadow(1.9)),
            ("shadow 5", shadow(5.0)),
            ("morph 1", morph(1.0)),
            ("morph 50", morph(50.0)),
            ("convolve 3", conv(3)),
            ("convolve 7", conv(7)),
            ("convolve 15", conv(15)),
            ("turbulence 1", turb(1)),
            ("turbulence 4", turb(4)),
            ("turbulence 10", turb(10)),
            (
                "diffuse distant",
                Box::new(move |input| FilterKind::DiffuseLighting {
                    input,
                    surface_scale: 3.0,
                    diffuse_constant: 1.0,
                    light: LightSource::Distant {
                        azimuth: 30.0,
                        elevation: 40.0,
                    },
                    color: white,
                }),
            ),
            (
                "specular spot",
                Box::new(move |input| FilterKind::SpecularLighting {
                    input,
                    surface_scale: 3.0,
                    specular_constant: 1.0,
                    specular_exponent: 20.0,
                    light: LightSource::Spot {
                        x: 100.0,
                        y: 100.0,
                        z: 50.0,
                        points_at_x: 200.0,
                        points_at_y: 200.0,
                        points_at_z: 0.0,
                        specular_exponent: 3.0,
                        limiting_cone_angle: Some(40.0),
                    },
                    color: white,
                }),
            ),
            (
                "diffuse point",
                light(
                    false,
                    LightSource::Point {
                        x: 100.0,
                        y: 100.0,
                        z: 50.0,
                    },
                ),
            ),
            ("diffuse spot", light(false, spot)),
            ("specular distant", light(true, distant)),
            (
                "specular point",
                light(
                    true,
                    LightSource::Point {
                        x: 100.0,
                        y: 100.0,
                        z: 50.0,
                    },
                ),
            ),
        ];
        let chain = |make: &Make, len: usize, alternate: bool| -> Filter {
            let prims = (0..len)
                .map(|i| FilterPrimitive {
                    kind: make(if i == 0 {
                        FilterInput::SourceGraphic
                    } else {
                        FilterInput::Result(i - 1)
                    }),
                    subregion: region,
                    linear_rgb: alternate && i % 2 == 1,
                })
                .collect();
            Filter::new(region, Transform::IDENTITY, prims)
        };
        // One `max_pixel_work` unit ≈ 2.3 ns (2^32 units ≈ 10 s).
        const UNIT_NS: f64 = 2.3;
        let base = time(&chain(&cases[0].1, 1, false), &src);
        println!("base (1 offset, sRGB): {base:.1} ns/px = {:.1} units", base / UNIT_NS);
        println!(
            "{:<16} {:>7} {:>7} {:>7} {:>7} {:>9}",
            "case", "ns", "units", "weight", "ratio", "alt ratio"
        );
        let len = 9;
        for (name, make) in &cases {
            let w = |f: &Filter| work_per_pixel(f) as f64;
            let one = chain(make, 1, false);
            let t1 = time(&one, &src);
            let (ns, weight, alt_ratio) = if make(FilterInput::SourceGraphic).inputs().is_empty() {
                // A generator reads nothing, so a chain computes only the
                // last one: time it alone, over the base.
                (t1 - base, w(&one) - w(&chain(&cases[0].1, 1, false)) + 1.0, f64::NAN)
            } else {
                let (many, alt) = (chain(make, len, false), chain(make, len, true));
                let steps = (len - 1) as f64;
                let ns = (time(&many, &src) - t1) / steps;
                let alt_ns = (time(&alt, &src) - t1) / steps;
                let alt_w = (w(&alt) - w(&one)) / steps;
                (ns, (w(&many) - w(&one)) / steps, alt_ns / UNIT_NS / alt_w)
            };
            let units = ns / UNIT_NS;
            println!(
                "{name:<16} {ns:>7.1} {units:>7.1} {weight:>7.1} {:>7.2} {alt_ratio:>9.2}",
                units / weight
            );
        }
    }
}
