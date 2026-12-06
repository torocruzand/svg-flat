//! Anti-aliased scanline software rasterizer.
//!
//! Coverage is computed with 8 vertical sub-scanlines per pixel row and
//! exact (analytic) horizontal span coverage, giving 8×-or-better
//! anti-aliasing quality. Coverage is streamed row by row straight into the
//! target layer (no full-size masks). Layers store premultiplied 16-bit
//! RGBA and are allocated only for their device bounding box; blending math
//! is done in `f32`. The result is converted to straight-alpha `RGBA8`.
//!
//! Hostile scenes are bounded by [`RenderLimits`]: off-screen geometry is
//! culled before flattening, edge counts and layer memory are capped, and
//! rendering can be cancelled cooperatively.

use crate::SvgError;
use crate::filter::{linear_to_srgb, srgb_to_linear};
use crate::geometry::{Point, Rect};
use crate::num::ClampSafe as _;
use crate::path::{Path, PathSegment};
use crate::scene::{
    BlendMode, ClipPath, ClipShape, FillCommand, GradientStop, ImageCommand, LayerCommand, Mask, MaskKind, Paint,
    SceneCommand, SpreadMethod, StrokeCommand, VectorScene,
};
use crate::stroke::{LineCap, LineJoin, StrokeStyle, stroke_polylines};
use crate::style::{Color, FillRule};
use crate::transform::Transform;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// Number of sub-scanlines per pixel row.
const SUBSAMPLES: usize = 8;

/// Hard cap on the number of pixels a pixmap may have (8192 × 8192).
pub const MAX_PIXELS: u64 = 8192 * 8192;

/// A tightly packed, straight-alpha `RGBA8` image (row-major, no padding).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixmap {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl Pixmap {
    /// Creates a transparent pixmap, or `None` if the size is zero or exceeds [`MAX_PIXELS`].
    #[must_use]
    pub fn new(width: u32, height: u32) -> Option<Pixmap> {
        let n = width as u64 * height as u64;
        if n == 0 || n > MAX_PIXELS {
            return None;
        }
        Some(Pixmap {
            width,
            height,
            data: vec![0; n as usize * 4],
        })
    }

    /// An empty 0×0 pixmap.
    #[must_use]
    pub fn empty() -> Pixmap {
        Pixmap {
            width: 0,
            height: 0,
            data: Vec::new(),
        }
    }

    /// Wraps existing straight-alpha RGBA8 data. Returns `None` if the length does not match.
    #[must_use]
    pub fn from_rgba(width: u32, height: u32, data: Vec<u8>) -> Option<Pixmap> {
        if data.len() as u64 != width as u64 * height as u64 * 4 {
            return None;
        }
        Some(Pixmap { width, height, data })
    }

    /// Width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Straight-alpha RGBA8 bytes.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Consumes the pixmap, returning its RGBA8 bytes.
    #[must_use]
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }

    /// Returns the pixel at `(x, y)` or `None` when out of bounds.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> Option<Color> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        Some(Color::rgba(
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ))
    }

    /// Premultiplied-alpha RGBA8 copy (the layout `tiny-skia` uses).
    #[must_use]
    pub fn to_premultiplied(&self) -> Vec<u8> {
        self.data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                let a = p[3] as u32;
                let m = |c: u8| ((c as u32 * a + 127) / 255) as u8;
                [m(p[0]), m(p[1]), m(p[2]), p[3]]
            })
            .collect()
    }

    /// Composites over an opaque `background` and packs as `0x00RRGGBB`
    /// (the format `softbuffer` expects).
    #[must_use]
    pub fn to_0rgb_u32(&self, background: Color) -> Vec<u32> {
        self.data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                let a = p[3] as u32;
                let mix = |c: u8, bg: u8| (c as u32 * a + bg as u32 * (255 - a) + 127) / 255;
                (mix(p[0], background.r) << 16) | (mix(p[1], background.g) << 8) | mix(p[2], background.b)
            })
            .collect()
    }

    /// Encodes the pixmap as an (uncompressed) PNG file.
    #[must_use]
    pub fn encode_png(&self) -> Vec<u8> {
        png::encode(self.width, self.height, &self.data)
    }
}

/// Resource limits applied while building and rasterizing a scene. They
/// bound memory and work for hostile scenes; legitimate documents stay far
/// below them. Exceeding a limit degrades the output (later content is
/// dropped, layers are approximated, filters run at reduced resolution)
/// rather than failing the render.
///
/// The struct is `#[non_exhaustive]`: start from
/// [`RenderLimits::default`] and chain the builder-style setters.
///
/// ```
/// use svg_flat::{RenderLimits, RenderOptions};
///
/// // A tighter budget for a thumbnail service.
/// let limits = RenderLimits::default()
///     .max_layer_bytes(64 << 20)
///     .max_image_bytes(16 << 20)
///     .max_scene_commands(50_000)
///     .max_pixel_work(1 << 28);
/// let opts = RenderOptions::default().limits(limits);
/// assert_eq!(opts.limits.max_scene_commands, 50_000);
/// assert_eq!(RenderLimits::default().max_layer_depth, 64);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RenderLimits {
    /// Maximum number of edges in a single flattened fill or stroke outline.
    /// Strokes exceeding it are retried with bevel joins and butt caps, and
    /// skipped if that is still too large. Fills exceeding it are skipped.
    /// Flattening stops at twice as many points, so an oversized path is
    /// never flattened completely.
    ///
    /// Default: 4,000,000.
    pub max_path_edges: usize,
    /// Maximum number of simultaneously allocated compositing layers.
    /// Layers beyond it are approximated like layers beyond
    /// [`max_layer_bytes`](Self::max_layer_bytes).
    ///
    /// Default: 64.
    pub max_layer_depth: usize,
    /// Maximum bytes of simultaneously allocated layer and clip buffers
    /// (the base canvas included). Layers beyond the budget are approximated
    /// by applying their opacity and clip to each child draw directly, and
    /// filters run at reduced resolution. Filter buffers, cached pattern
    /// tiles (rendered at reduced resolution when they do not fit) and the
    /// spare buffers a [`Rasterizer`] keeps count too.
    ///
    /// Default: 1 GiB.
    pub max_layer_bytes: usize,
    /// Maximum number of draws and layers in a scene. Bounds amplification
    /// (markers on every vertex, `<use>` fan-out): the scene builder drops
    /// the rest of the document once it is reached, the `VectorScene::push_*`
    /// methods return [`SvgError::SceneCommandLimit`], and the rasterizer
    /// enforces it on any command list.
    ///
    /// Default: 1,000,000.
    pub max_scene_commands: usize,
    /// Maximum bytes of decoded image pixels (RGBA, 4 bytes per pixel) a
    /// document build may hold at once, nested SVG images included.
    /// Identical `data:` URIs are decoded once and counted once; images
    /// that would exceed the budget are not drawn. PNG sizes are checked
    /// from the header, before anything is decompressed. The estimated
    /// parsed size of nested SVG images counts too.
    ///
    /// Default: 256 MiB.
    pub max_image_bytes: usize,
    /// Maximum pixel work per render, in units of roughly one pixel blended
    /// once (a few nanoseconds). Every draw costs its scanned area plus its
    /// edges (the pixel rows each spans, times 8 sub-scanlines and a sort
    /// weight of 1 to 6 that grows with the edge count), every layer its
    /// area, every filter its area times a per-primitive weight (a 15×15
    /// convolution weighs ~110, `feFlood` 1), every clip shape its area
    /// plus its edges. Once spent, the rest of the scene is dropped, like past
    /// [`max_scene_commands`](Self::max_scene_commands). The default
    /// (2³², about ten seconds on a laptop) is 64 full-canvas passes at
    /// the largest output size; it bounds render time for hosts that do
    /// not set a cancel flag. Nested sub-renders (masks, pattern tiles,
    /// `feImage`) are charged too. A filter that does not fit is retried at
    /// reduced resolution before it is dropped. The bound is approximate:
    /// slower machines take longer per unit.
    ///
    /// Default: 2³² (4,294,967,296).
    pub max_pixel_work: u64,
}

impl Default for RenderLimits {
    fn default() -> Self {
        RenderLimits {
            max_path_edges: 4_000_000,
            max_layer_depth: 64,
            max_layer_bytes: 1 << 30,
            max_scene_commands: 1_000_000,
            max_image_bytes: 256 << 20,
            max_pixel_work: 1 << 32,
        }
    }
}

setters!(RenderLimits {
    max_path_edges: usize,
    max_layer_depth: usize,
    max_layer_bytes: usize,
    max_scene_commands: usize,
    max_image_bytes: usize,
    max_pixel_work: u64,
});

/// Options for [`render_scene_with_options`] and [`Rasterizer::render_into`].
///
/// ```
/// use svg_flat::{RasterOptions, RenderLimits, VectorScene, render_scene_with_options};
///
/// let opts = RasterOptions::default().tolerance(0.25).threads(2).limits(RenderLimits::default());
/// let pixmap = render_scene_with_options(&VectorScene::new(8, 8, Vec::new()), &opts)?;
/// assert_eq!((pixmap.width(), pixmap.height()), (8, 8));
///
/// // A scene laid out in logical pixels, rasterized for a 1.5× display.
/// let pixmap = render_scene_with_options(&VectorScene::new(15, 10, Vec::new()), &opts.scale(1.5))?;
/// assert_eq!((pixmap.width(), pixmap.height()), (23, 15));
/// # Ok::<(), svg_flat::SvgError>(())
/// ```
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct RasterOptions<'a> {
    /// Curve flattening tolerance in device pixels (clamped to `0.01..=10`;
    /// non-positive or non-finite values mean the default `0.1`).
    ///
    /// Default: 0.1 (stored as `0.0`, which means the default).
    pub tolerance: f32,
    /// Resource limits.
    ///
    /// Default: [`RenderLimits::default`].
    pub limits: RenderLimits,
    /// Cooperative cancellation: when the flag becomes `true`, rendering
    /// stops at the next check and returns [`SvgError::Cancelled`].
    ///
    /// Default: `None`.
    pub cancel: Option<&'a AtomicBool>,
    /// Worker threads (`std::thread::scope`, bands of rows). `0` or `1`,
    /// the default, renders on the calling thread only; larger values are
    /// clamped to [`MAX_THREADS`]. The output is identical for every
    /// thread count. Scratch memory of the extra threads counts against
    /// [`RenderLimits::max_layer_bytes`]; draws too small or too close to
    /// the limit to gain from threads stay on the calling thread, as does
    /// everything on targets that cannot start threads
    /// (`wasm32-unknown-unknown`).
    ///
    /// Default: 0 (the calling thread only).
    pub threads: usize,
    /// Device pixels per scene pixel. The output [`Pixmap`] is the scene
    /// size times `scale`, rounded up to whole pixels (a product within
    /// 0.001 of a whole number is taken as that number, so float error
    /// never adds a column), and the content is drawn scaled by exactly
    /// `scale`, so a scene laid out in logical pixels renders sharply on a
    /// HiDPI display without being rebuilt. The tolerance stays in device
    /// pixels; the output size is checked against [`MAX_PIXELS`] and every
    /// [`RenderLimits`] budget applies to the scaled draws.
    ///
    /// A non-finite, zero or negative scale is rejected with
    /// [`SvgError::InvalidScale`].
    ///
    /// Default: 1.0.
    pub scale: f32,
    /// An extra transform applied in device pixels, after
    /// [`scale`](Self::scale): device = `transform` × scale × scene. It
    /// does not change the output size; a translation, for example, shifts
    /// the content to render one part of a scene into the pixmap.
    ///
    /// Default: [`Transform::IDENTITY`].
    pub transform: Transform,
}

impl Default for RasterOptions<'_> {
    fn default() -> Self {
        RasterOptions {
            tolerance: 0.0,
            limits: RenderLimits::default(),
            cancel: None,
            threads: 0,
            scale: 1.0,
            transform: Transform::IDENTITY,
        }
    }
}

setters!(RasterOptions<'a> {
    tolerance: f32,
    limits: RenderLimits,
    cancel: Option<&'a AtomicBool>,
    threads: usize,
    scale: f32,
    transform: Transform,
});

impl RasterOptions<'_> {
    /// The output size for a `width` × `height` scene: the scaled size,
    /// rounded up (see [`scale`](Self::scale)).
    ///
    /// # Errors
    ///
    /// [`SvgError::InvalidScale`] for a non-finite, zero or negative scale,
    /// [`SvgError::InvalidSize`] when the output is empty or exceeds
    /// [`MAX_PIXELS`].
    ///
    /// ```
    /// use svg_flat::{RasterOptions, SvgError};
    ///
    /// assert_eq!(RasterOptions::default().output_size(100, 40), Ok((100, 40)));
    /// assert_eq!(RasterOptions::default().scale(1.1).output_size(100, 40), Ok((110, 44)));
    /// assert_eq!(RasterOptions::default().scale(0.0).output_size(100, 40), Err(SvgError::InvalidScale));
    /// ```
    pub fn output_size(&self, width: u32, height: u32) -> Result<(u32, u32), SvgError> {
        let s = self.scale;
        if !(s.is_finite() && s > 0.0) {
            return Err(SvgError::InvalidScale);
        }
        let (w, h) = if s == 1.0 {
            (width, height)
        } else {
            (scaled_dim(width, s), scaled_dim(height, s))
        };
        let n = u64::from(w) * u64::from(h);
        if n == 0 || n > MAX_PIXELS {
            return Err(SvgError::InvalidSize { width: w, height: h });
        }
        Ok((w, h))
    }

    /// The scene → device transform the options add (identity by default).
    fn device_transform(&self) -> Transform {
        self.transform * Transform::scale(self.scale, self.scale)
    }
}

/// `n × s` rounded up to whole pixels, ignoring float error up to 0.001
/// pixel; saturates at `u32::MAX` (`s` is finite and positive).
fn scaled_dim(n: u32, s: f32) -> u32 {
    let v = f64::from(n) * f64::from(s);
    let r = v.round();
    // Snapping never reaches zero: a non-empty scene keeps a pixel.
    let v = if r >= 1.0 && (v - r).abs() <= 1e-3 { r } else { v.ceil() };
    // `as` saturates (and the value is finite and non-negative).
    v as u32
}

/// Maximum number of rasterizer threads ([`RasterOptions::threads`]).
pub const MAX_THREADS: usize = 64;

/// Renders a scene into a pixmap with default limits. `tolerance` is the
/// curve flattening tolerance in device pixels.
///
/// Returns an empty pixmap if the scene size is zero or exceeds [`MAX_PIXELS`].
#[must_use]
pub fn render_scene(scene: &VectorScene, tolerance: f32) -> Pixmap {
    let opts = RasterOptions {
        tolerance,
        ..RasterOptions::default()
    };
    render_scene_with_options(scene, &opts).unwrap_or_else(|_| Pixmap::empty())
}

/// Renders a scene into a pixmap.
///
/// Use a [`Rasterizer`] instead to reuse buffers between frames.
///
/// # Errors
///
/// As [`Rasterizer::render_into`]: [`SvgError::InvalidScale`] for an
/// invalid [`RasterOptions::scale`], [`SvgError::InvalidSize`] for an empty
/// or oversized output and [`SvgError::Cancelled`] when the cancel flag is
/// set. Draws past [`RenderLimits::max_scene_commands`] are skipped, not
/// reported.
pub fn render_scene_with_options(scene: &VectorScene, opts: &RasterOptions<'_>) -> Result<Pixmap, SvgError> {
    let mut pm = Pixmap::empty();
    Rasterizer::new().render_into(scene, &mut pm, opts)?;
    Ok(pm)
}

/// Rasterizer state kept between frames: edge, crossing and row buffers,
/// spare layer buffers and gradient lookup tables. A host that renders
/// every frame keeps one `Rasterizer` and one [`Pixmap`] and calls
/// [`render_into`](Self::render_into), so steady-state frames do not
/// reallocate them.
///
/// Kept memory is bounded by the limits of the last render: layer buffers
/// by [`RenderLimits::max_layer_bytes`] (counted with the live layers),
/// edge and point buffers by [`RenderLimits::max_path_edges`], lookup
/// tables by a fixed count. Pattern tiles are not kept between frames.
#[derive(Default)]
pub struct Rasterizer {
    scratch: Scratch,
}

impl fmt::Debug for Rasterizer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rasterizer")
            .field("retained_bytes", &self.retained_bytes())
            .finish()
    }
}

/// Buffers a render borrows from its [`Rasterizer`].
#[derive(Default)]
struct Scratch {
    edges: Vec<Edge>,
    crossings: Vec<u64>,
    rows: RowBufs,
    points: Vec<Point>,
    ends: Vec<usize>,
    luts: LutCache,
    spare: Vec<Vec<u16>>,
}

impl Rasterizer {
    /// A rasterizer with no buffers yet.
    #[must_use]
    pub fn new() -> Rasterizer {
        Rasterizer::default()
    }

    /// Approximate bytes of buffers kept for the next frame.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        let s = &self.scratch;
        s.edges.capacity() * size_of::<Edge>()
            + s.crossings.capacity() * 8
            + s.rows.bytes()
            + s.points.capacity() * size_of::<Point>()
            + s.ends.capacity() * size_of::<usize>()
            + s.spare.iter().map(|b| b.capacity() * 2).sum::<usize>()
            + s.luts.map.len() * LUT_SIZE * 16
    }

    /// Renders `scene` into `target`, resizing it to the scene's size
    /// (times [`RasterOptions::scale`], see
    /// [`RasterOptions::output_size`]) and reusing its allocation when the
    /// size is unchanged.
    ///
    /// # Errors
    ///
    /// [`SvgError::InvalidScale`] for a non-finite, zero or negative
    /// [`RasterOptions::scale`], [`SvgError::InvalidSize`] when the output
    /// size is zero or exceeds [`MAX_PIXELS`] (in both cases `target` is
    /// left unchanged), and [`SvgError::Cancelled`] when the cancel flag is
    /// set.
    pub fn render_into(
        &mut self,
        scene: &VectorScene,
        target: &mut Pixmap,
        opts: &RasterOptions<'_>,
    ) -> Result<(), SvgError> {
        let (w, h) = opts.output_size(scene.width, scene.height)?;
        let n = u64::from(w) * u64::from(h);
        // Scaled or transformed: draw a copy of the commands mapped into
        // device pixels (paths are shared, so this copies only commands).
        let device = opts.device_transform();
        let mapped;
        let commands = if device.is_identity() {
            scene.commands()
        } else {
            mapped = prefix_transform(scene.commands(), &device);
            &mapped
        };
        target.width = w;
        target.height = h;
        // A reused buffer of the right size keeps its old pixels, which the
        // conversion overwrites; otherwise start from allocator zeros.
        let dirty = target.data.len() == n as usize * 4;
        if !dirty {
            target.data = vec![0; n as usize * 4];
        }
        let mut r = Renderer::new(opts, core::mem::take(&mut self.scratch));
        let result = r.render_frame(commands, (w as usize, h as usize), &mut target.data, dirty);
        self.scratch = r.into_scratch();
        result
    }
}

impl<'a> Renderer<'a> {
    fn new(opts: &RasterOptions<'a>, scratch: Scratch) -> Renderer<'a> {
        let tol = if opts.tolerance.is_finite() && opts.tolerance > 0.0 {
            opts.tolerance.clamp_safe(0.01, 10.0)
        } else {
            0.1
        };
        let mut luts = scratch.luts;
        luts.prune();
        let mut r = Renderer {
            tol,
            limits: opts.limits,
            cancel: opts.cancel,
            stack: Vec::new(),
            live_bytes: 0,
            real_layers: 0,
            edges: scratch.edges,
            crossings: scratch.crossings,
            rows: scratch.rows,
            points: scratch.points,
            ends: scratch.ends,
            luts,
            tiles: HashMap::new(),
            tile_bytes: 0,
            spare: scratch.spare,
            spare_bytes: 0,
            floor: 0,
            nesting: 0,
            threads: if THREADS_SUPPORTED {
                opts.threads.clamp(1, MAX_THREADS)
            } else {
                1
            },
            draws_left: opts.limits.max_scene_commands,
            work_left: opts.limits.max_pixel_work,
        };
        r.spare_bytes = r.spare.iter().map(|b| b.capacity() * 2).sum();
        // The limits may have shrunk since the buffers were kept.
        r.evict_spare(0);
        r
    }

    /// Hands the reusable buffers back, trimmed to the current limits.
    fn into_scratch(self) -> Scratch {
        let max_edges = self.limits.max_path_edges;
        let mut s = Scratch {
            edges: self.edges,
            crossings: self.crossings,
            rows: self.rows,
            points: self.points,
            ends: self.ends,
            luts: self.luts,
            spare: self.spare,
        };
        s.ends.shrink_to(max_edges);
        s.edges.shrink_to(max_edges);
        s.crossings.shrink_to(max_edges);
        s.rows.merge.shrink_to(max_edges);
        s.points.shrink_to(max_edges);
        s
    }

    /// Renders a whole scene into straight RGBA8 `out` (`width × height × 4`).
    /// `out` may hold an old frame when `dirty`.
    fn render_frame(
        &mut self,
        commands: &[SceneCommand],
        (w, h): (usize, usize),
        out: &mut [u8],
        dirty: bool,
    ) -> Result<(), SvgError> {
        // Filters near an edge must see content just outside the canvas: shift
        // the scene so the canvas sits inside a larger "world" whose margins
        // only filtered layers may use. The base layer stays canvas-sized.
        let [left, top, right, bottom] = filter_bleed(commands, w, h);
        let shifted;
        let commands = if left > 0 || top > 0 {
            shifted = prefix_transform(commands, &Transform::translate(left as f32, top as f32));
            &shifted
        } else {
            commands
        };
        let view = IRect {
            x0: left,
            y0: top,
            x1: left + w,
            y1: top + h,
        };
        let world = IRect {
            x0: 0,
            y0: 0,
            x1: left + w + right,
            y1: top + h + bottom,
        };
        let Some(base) = self.render_isolated(commands, view, world)? else {
            out.fill(0);
            return Ok(());
        };
        // Convert to straight 8-bit RGBA, in bands of rows when threaded.
        let stride = w * 4;
        let bands = self.bands(h, w, 0);
        if bands <= 1 {
            to_rgba8(out, &base.data, dirty);
        } else {
            let rows_per = h.div_ceil(bands).max(1);
            let jobs: Vec<_> = out
                .chunks_mut(rows_per * stride)
                .zip(base.data.chunks(rows_per * stride))
                .collect();
            run_jobs(jobs, |(dst, src)| {
                to_rgba8(dst, src, dirty);
                Ok(())
            })?;
        }
        self.recycle(base.data);
        Ok(())
    }
}

/// Converts premultiplied 16-bit pixels to straight 8-bit RGBA.
/// Transparent pixels are written only when `dirty` (`dst` not all zeros).
fn to_rgba8(dst: &mut [u8], src: &[u16], dirty: bool) {
    for (dst, src) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
        let a = src[3] as u32;
        if a == 65535 {
            // Opaque: a constant divisor the compiler turns into a multiply.
            let c8 = |c: u16| ((c as u32 * 255 + 32767) / 65535) as u8;
            *dst = [c8(src[0]), c8(src[1]), c8(src[2]), 255];
            continue;
        }
        let a8 = ((a * 255 + 32767) / 65535) as u8;
        if a8 == 0 {
            if dirty {
                *dst = [0; 4];
            }
            continue;
        }
        let k = 255.0 / a as f32;
        let un = |c: u16| (c as f32 * k + 0.5).min(255.0) as u8;
        *dst = [un(src[0]), un(src[1]), un(src[2]), a8];
    }
}

/// Rows per band below which work is not split across threads.
const MIN_BAND_ROWS: usize = 16;

/// Pixels below which work stays on one thread (starting threads costs
/// more than it saves).
const MIN_PARALLEL_PIXELS: usize = 1 << 16;

/// Runs `f` on every job, using one scoped thread per job beyond the
/// first. The calling thread runs the first job and then any job whose
/// thread has not started (or could not be created), so the work always
/// completes. Returns the first error in job order.
fn run_jobs<T: Send>(jobs: Vec<T>, f: impl Fn(T) -> Result<(), SvgError> + Sync) -> Result<(), SvgError> {
    run_jobs_with(jobs, f, THREADS_SUPPORTED)
}

/// Whether the target can start threads. On `wasm32-unknown-unknown`
/// (no atomics) `std::thread` always fails, so threads are not even tried.
const THREADS_SUPPORTED: bool = !cfg!(all(target_family = "wasm", not(target_feature = "atomics")));

/// [`run_jobs`], spawning threads only when `spawn` is set (tests use
/// `false` to take the path where every spawn fails).
fn run_jobs_with<T: Send>(
    jobs: Vec<T>,
    f: impl Fn(T) -> Result<(), SvgError> + Sync,
    spawn: bool,
) -> Result<(), SvgError> {
    if jobs.len() <= 1 {
        return jobs.into_iter().try_for_each(f);
    }
    let slots: Vec<Mutex<Option<T>>> = jobs.into_iter().map(|j| Mutex::new(Some(j))).collect();
    let results: Vec<Mutex<Result<(), SvgError>>> = slots.iter().map(|_| Mutex::new(Ok(()))).collect();
    let run = |i: usize| {
        let job = slots.get(i).and_then(|s| s.lock().ok()?.take());
        if let Some(job) = job {
            let out = f(job);
            if let Some(mut r) = results.get(i).and_then(|r| r.lock().ok()) {
                *r = out;
            }
        }
    };
    std::thread::scope(|scope| {
        // `Builder::spawn_scoped` reports failure instead of panicking
        // (as `Scope::spawn` would); a thread that cannot be created leaves
        // its job to this one.
        for i in (1..slots.len()).filter(|_| spawn) {
            let _ = std::thread::Builder::new().spawn_scoped(scope, move || run(i));
        }
        for i in 0..slots.len() {
            run(i);
        }
    });
    results.into_iter().try_for_each(|r| r.into_inner().unwrap_or(Ok(())))
}

/// Rows `[y0, y1)` of a layer's pixels: a band one thread writes.
struct Band<'d> {
    /// The whole layer's rectangle.
    rect: IRect,
    y0: usize,
    y1: usize,
    data: &'d mut [u16],
}

/// Splits rows `[ys, ye)` of `data` (pixels over `rect`) into `bands`
/// bands and runs `f` on each, in parallel when `bands > 1`.
fn par_bands(
    data: &mut [u16],
    rect: IRect,
    ys: usize,
    ye: usize,
    bands: usize,
    f: impl Fn(Band<'_>) -> Result<(), SvgError> + Sync,
) -> Result<(), SvgError> {
    let stride = rect.w() * 4;
    if ys >= ye || ys < rect.y0 || stride == 0 {
        return Ok(());
    }
    let Some(rows) = data.get_mut((ys - rect.y0) * stride..(ye - rect.y0) * stride) else {
        return Ok(());
    };
    let per = (ye - ys).div_ceil(bands.max(1)).max(1);
    let jobs: Vec<Band<'_>> = rows
        .chunks_mut(per * stride)
        .enumerate()
        .map(|(i, data)| {
            let y0 = ys + i * per;
            Band {
                rect,
                y0,
                y1: y0 + data.len() / stride,
                data,
            }
        })
        .collect();
    run_jobs(jobs, f)
}

/// An integer pixel rectangle `[x0, x1) × [y0, y1)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IRect {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl IRect {
    fn w(&self) -> usize {
        self.x1 - self.x0
    }

    fn h(&self) -> usize {
        self.y1 - self.y0
    }

    fn area(&self) -> usize {
        self.w() * self.h()
    }

    /// Pixel rectangle covering `r`, clipped to `view`.
    fn from_rect(r: &Rect, view: IRect) -> Option<IRect> {
        if !(r.x0 <= r.x1 && r.y0 <= r.y1) {
            return None;
        }
        let c = |v: f32, lo: usize, hi: usize| -> usize {
            if v.is_nan() {
                lo
            } else {
                v.clamp_safe(lo as f32, hi as f32) as usize
            }
        };
        let out = IRect {
            x0: c(r.x0.floor(), view.x0, view.x1),
            y0: c(r.y0.floor(), view.y0, view.y1),
            x1: c(r.x1.ceil(), view.x0, view.x1),
            y1: c(r.y1.ceil(), view.y0, view.y1),
        };
        (out.x0 < out.x1 && out.y0 < out.y1).then_some(out)
    }

    fn contains(&self, o: IRect) -> bool {
        self.x0 <= o.x0 && self.y0 <= o.y0 && o.x1 <= self.x1 && o.y1 <= self.y1
    }

    fn to_rect(self) -> Rect {
        Rect {
            x0: self.x0 as f32,
            y0: self.y0 as f32,
            x1: self.x1 as f32,
            y1: self.y1 as f32,
        }
    }
}

fn union_opt(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.union(&b)),
        (a, None) => a,
        (None, b) => b,
    }
}

impl SceneCommand {
    /// Conservative device-space bounds of what a draw command can paint:
    /// the control polygon of its path (grown by the stroke's reach for a
    /// stroke) or the image quad. `None` for layer commands and for draws
    /// with no finite geometry.
    ///
    /// Computed on each call (a pass over the path), not stored: hosts
    /// that cull or batch by bounds can cache them per [`PathId`](crate::PathId).
    #[must_use]
    pub fn device_bounds(&self) -> Option<Rect> {
        match self {
            SceneCommand::Fill(f) => device_bounds(&f.path, &f.transform),
            SceneCommand::Stroke(s) => device_bounds(&s.path, &s.transform).map(|r| r.outset(stroke_extent(s))),
            SceneCommand::Image(i) => {
                let r = image_rect(i).transform(&i.transform);
                [r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite()).then_some(r)
            }
            SceneCommand::PushLayer(_) | SceneCommand::PopLayer => None,
        }
    }
}

/// Device-space bounds of a path's control polygon (a superset of the
/// geometry), ignoring non-finite points.
fn device_bounds(path: &Path, t: &Transform) -> Option<Rect> {
    let mut r: Option<Rect> = None;
    let mut add = |p: Point| {
        let q = t.apply(p);
        if q.is_finite() {
            match &mut r {
                Some(r) => r.include(q),
                None => r = Some(Rect::from_point(q)),
            }
        }
    };
    for s in path.segments() {
        match *s {
            PathSegment::MoveTo(p) | PathSegment::LineTo(p) => add(p),
            PathSegment::QuadTo(c, p) => {
                add(c);
                add(p);
            }
            PathSegment::CubicTo(a, b, p) => {
                add(a);
                add(b);
                add(p);
            }
            PathSegment::Close => {}
        }
    }
    r
}

/// Points a flattened path may have before it is given up as over the
/// edge budget (some segments, e.g. horizontal ones, make no edge).
fn flatten_budget(max_path_edges: usize) -> usize {
    max_path_edges.saturating_mul(2)
}

/// Drops the capacity an oversized path left in the reusable buffers.
fn trim_points(points: &mut Vec<Point>, ends: &mut Vec<usize>, max_points: usize) {
    if points.capacity() > max_points / 2 {
        points.shrink_to(max_points / 2);
    }
    ends.shrink_to(1024);
}

/// How far a stroke outline may extend beyond its path, in device pixels.
fn stroke_extent(s: &StrokeCommand) -> f32 {
    let mut k = std::f32::consts::SQRT_2; // square caps
    if s.style.join == LineJoin::Miter && s.style.miter_limit.is_finite() {
        k = k.max(s.style.miter_limit);
    }
    let e = s.style.width * 0.5 * k * s.transform.max_scale();
    if e.is_finite() { e + 1.0 } else { f32::MAX }
}

fn clip_bounds(clip: &ClipPath, depth: usize) -> Option<Rect> {
    let mut r = None;
    for shape in &clip.shapes {
        r = union_opt(r, device_bounds(&shape.path, &shape.transform));
    }
    match &clip.clip {
        Some(nested) if depth < MAX_CLIP_NESTING => {
            let n = clip_bounds(nested, depth + 1)?;
            r?.intersection(&n)
        }
        Some(_) => None,
        None => r,
    }
}

/// Where a layer goes: its rectangle and, for a filtered layer extended
/// past its parent (edge bleed), the clipped rectangle to retry the filter
/// on if the larger one does not fit the filter's memory budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayerRect {
    rect: IRect,
    fallback: Option<IRect>,
}

impl LayerRect {
    fn new(rect: IRect) -> LayerRect {
        LayerRect { rect, fallback: None }
    }
}

/// The rows of `to` from a buffer covering `r` with `k` values per pixel.
fn crop_rows<T: Copy>(src: &[T], r: IRect, to: IRect, k: usize) -> Option<Vec<T>> {
    let mut out = Vec::with_capacity(to.area() * k);
    for y in to.y0..to.y1 {
        let start = ((y - r.y0) * r.w() + (to.x0 - r.x0)) * k;
        out.extend_from_slice(src.get(start..start + to.w() * k)?);
    }
    Some(out)
}

/// Crops a layer's pixels and coverage to `to` (which must lie inside its
/// rectangle). Returns `false`, leaving the layer unchanged, otherwise.
fn crop_layer(layer: &mut Layer, to: IRect) -> bool {
    let r = layer.rect;
    if to.x0 < r.x0 || to.y0 < r.y0 || to.x1 > r.x1 || to.y1 > r.y1 || to.area() == 0 {
        return false;
    }
    let Some(data) = crop_rows(&layer.data, r, to, 4) else {
        return false;
    };
    let clip = match &layer.clip {
        Some(c) => match crop_rows(c, r, to, 1) {
            Some(c) => Some(c),
            None => return false,
        },
        None => None,
    };
    layer.rect = to;
    layer.data = data;
    layer.clip = clip;
    true
}

/// Whether filter effects under `t` (user → device) must run in filter
/// space: rotation, skew or a mirrored axis. Positive axis-aligned scales
/// filter correctly in device space.
fn needs_filter_space(t: &Transform) -> bool {
    t.b != 0.0 || t.c != 0.0 || t.a < 0.0 || t.d < 0.0
}

/// Premultiplied `f32` pixels of a 16-bit layer over `r`, averaged over
/// `k × k` blocks (`k = 1` converts only).
fn downsample(data: &[u16], r: IRect, k: usize) -> Vec<[f32; 4]> {
    let px = data.as_chunks::<4>().0;
    if k <= 1 {
        return px.iter().map(|p| p.map(|c| c as f32 / U16_SCALE)).collect();
    }
    let (w, h) = (r.w(), r.h());
    let (sw, sh) = (w.div_ceil(k), h.div_ceil(k));
    let mut out = vec![[0f32; 4]; sw * sh];
    for (y, row) in px.chunks(w.max(1)).enumerate().take(h) {
        let line = &mut out[(y / k) * sw..(y / k + 1) * sw];
        for (x, p) in row.iter().enumerate() {
            let o = &mut line[x / k];
            for c in 0..4 {
                o[c] += p[c] as f32;
            }
        }
    }
    // Each block averages the pixels it holds (edge blocks are partial).
    for (i, o) in out.iter_mut().enumerate() {
        let (bx, by) = (i % sw, i / sw);
        let n = ((w - bx * k).min(k) * (h - by * k).min(k)) as f32 * U16_SCALE;
        *o = o.map(|v| v / n);
    }
    out
}

/// Writes `src` (the layer at `1/k` resolution) back over the layer,
/// bilinearly interpolated.
fn upsample(src: &crate::filter::Buf, data: &mut [u16], r: IRect, k: usize) {
    let (sw, sh) = (src.w, src.h);
    if sw == 0 || sh == 0 {
        return;
    }
    let kf = k as f32;
    let at = |x: usize, y: usize| src.px[y.min(sh - 1) * sw + x.min(sw - 1)];
    let w = r.w();
    for (y, row) in data.as_chunks_mut::<4>().0.chunks_mut(w.max(1)).enumerate() {
        let v = ((y as f32 + 0.5) / kf - 0.5).max(0.0);
        let (y0, fy) = (v as usize, v.fract());
        for (x, d) in row.iter_mut().enumerate() {
            let u = ((x as f32 + 0.5) / kf - 0.5).max(0.0);
            let (x0, fx) = (u as usize, u.fract());
            let (a, b, c, e) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
            *d = [0, 1, 2, 3].map(|i| {
                let top = a[i] + (b[i] - a[i]) * fx;
                let bot = c[i] + (e[i] - c[i]) * fx;
                to_u16(top + (bot - top) * fy)
            });
        }
    }
}

/// A layer being measured by [`layer_bounds`].
struct OpenLayer {
    /// Index in the output.
    index: usize,
    /// Union of the content bounds.
    content: Option<Rect>,
    /// Clip (and mask region) bounds if the layer is clipped.
    clip: Option<Option<Rect>>,
    /// A filtered layer's rectangle, decided when it is pushed (filters
    /// cover their region, not their content).
    fixed: Option<Option<LayerRect>>,
    /// The rectangle this layer and its children are limited to.
    view: IRect,
}

/// Maximum distance in pixels a filtered layer may extend past the canvas
/// (on each side) to see content just outside it.
const MAX_FILTER_BLEED: usize = 4096;

/// A filtered layer may extend past its parent while its area stays within
/// this multiple of its canvas-clipped area (or [`BLEED_MIN_PIXELS`]), so
/// edge bleed costs each layer at most a constant factor more memory than
/// clipping to the canvas did, however filters nest.
const BLEED_AREA_FACTOR: usize = 4;
/// See [`BLEED_AREA_FACTOR`].
const BLEED_MIN_PIXELS: usize = 1 << 18;
/// Bytes per pixel an extended filtered layer is assumed to need: the
/// layer (8) plus the filter's f32 RGBA buffers (at least 64), with slack.
const BLEED_BYTES_PER_PIXEL: usize = 128;

/// Largest area in pixels a filtered layer whose region covers `on_canvas`
/// pixels of the canvas may grow to: [`BLEED_AREA_FACTOR`] times that
/// (at least [`BLEED_MIN_PIXELS`]), within `MAX_FILTER_PIXELS`.
fn area_cap(on_canvas: usize) -> usize {
    on_canvas
        .saturating_mul(BLEED_AREA_FACTOR)
        .clamp(BLEED_MIN_PIXELS, crate::filter::MAX_FILTER_PIXELS)
}

/// [`area_cap`] for edge bleed, which also keeps within `max_layer_bytes`
/// at [`BLEED_BYTES_PER_PIXEL`].
fn bleed_cap(on_canvas: usize, max_layer_bytes: usize) -> usize {
    area_cap(on_canvas).min(max_layer_bytes / BLEED_BYTES_PER_PIXEL)
}

/// A filter-space buffer: its origin and size in buffer pixels, and the
/// resolution divisor `k` (buffer pixel = `k` filter-space units).
#[derive(Clone, Copy, Debug, PartialEq)]
struct FilterBuf {
    x0: f64,
    y0: f64,
    w: usize,
    h: usize,
    k: f64,
}

/// Pixels of `r` at `1/k` resolution, snapped outwards to whole pixels:
/// `(x0, y0, w, h)` (non-finite or empty gives zero size).
fn snap(r: Rect, k: f64) -> (f64, f64, f64, f64) {
    let (x0, y0) = ((f64::from(r.x0) / k).floor(), (f64::from(r.y0) / k).floor());
    let (x1, y1) = ((f64::from(r.x1) / k).ceil(), (f64::from(r.y1) / k).ceil());
    let (w, h) = (x1 - x0, y1 - y0);
    if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
        (x0, y0, w, h)
    } else {
        (x0, y0, 0.0, 0.0)
    }
}

/// Margin in buffer pixels a filter-space buffer keeps around the visible
/// layer (where the layer's edge bleed reaches that far), even when that
/// costs resolution: without it, blurs fade at the canvas edges.
const MIN_FILTER_SPACE_MARGIN: f32 = 32.0;

/// Sizes the filter-space buffer of a layer filtered in filter space.
///
/// `core` is the filter region over the visible layer and `reach` the same
/// over the layer with edge bleed. Like [`filtered_rect`] in device space,
/// `core` grows towards `reach` by the widest margin within `bleed_max`
/// pixels, and by at least [`MIN_FILTER_SPACE_MARGIN`]. A buffer larger
/// than `bleed_max` runs at full resolution if it fits `core_max` pixels,
/// else at reduced resolution: the area of a rotated or skewed layer's
/// bounding box in filter space grows with the distortion, which must not
/// make memory unbounded at small output sizes. `None` if nothing fits (an
/// empty or non-finite area).
fn filter_space_buf(core: Rect, reach: Rect, bleed_max: usize, core_max: usize) -> Option<FilterBuf> {
    let area = |r: Rect, k: f64| {
        let (.., w, h) = snap(r, k);
        w * h
    };
    let grow = |m: f32| core.outset(m).intersection(&reach).unwrap_or(core);
    let core_area = area(core, 1.0);
    // `snap` gives zero for an empty or non-finite area.
    if core_area <= 0.0 {
        return None;
    }
    let (bleed_max, core_max) = (bleed_max as f64, core_max.max(bleed_max) as f64);
    let mut m = 0usize;
    if core_area <= bleed_max {
        let mut hi = MAX_FILTER_BLEED;
        while m < hi {
            let mid = m + (hi - m).div_ceil(2);
            if area(grow(mid as f32), 1.0) <= bleed_max {
                m = mid;
            } else {
                hi = mid - 1;
            }
        }
    }
    let full = grow((m as f32).max(MIN_FILTER_SPACE_MARGIN));
    let fit = |r: Rect, k: f64| {
        let (x0, y0, w, h) = snap(r, k);
        (w >= 1.0 && h >= 1.0 && w * h <= core_max).then_some(FilterBuf {
            x0,
            y0,
            w: w as usize,
            h: h as usize,
            k,
        })
    };
    if let Some(b) = fit(full, 1.0) {
        return Some(b);
    }
    // Reduced resolution, keeping the minimum margin in buffer pixels.
    // Snapping outwards adds up to a pixel per side, so the first `k` can
    // land just over the cap: step it up until the buffer fits.
    let mut k = (core_area / core_max).sqrt().max(1.0);
    for _ in 0..128 {
        if let Some(b) = fit(grow(MIN_FILTER_SPACE_MARGIN * k as f32), k) {
            return Some(b);
        }
        k *= 1.03;
    }
    None
}

/// Rectangle of a filtered layer whose region (∩ clip) is `r`: the part of
/// the region inside `parent`, grown past it (up to `world`) by the widest
/// margin that keeps the layer within the bleed cap, `MAX_FILTER_PIXELS`
/// and `max_layer_bytes` (at [`BLEED_BYTES_PER_PIXEL`]). If the filter
/// still runs out of memory it is retried on the clipped part, so bleed
/// never loses output. `None` when the region misses `parent` (the filter
/// output is limited to its region, so nothing would show).
fn filtered_rect(
    r: Option<Rect>,
    parent: IRect,
    canvas: IRect,
    world: IRect,
    max_layer_bytes: usize,
) -> Option<LayerRect> {
    let r = r?;
    let clipped = IRect::from_rect(&r, parent)?;
    let Some(extended) = IRect::from_rect(&r, world) else {
        return Some(LayerRect::new(clipped));
    };
    let bleed = |rect: IRect| LayerRect {
        rect,
        fallback: (rect != clipped).then_some(clipped),
    };
    let on_canvas = IRect::from_rect(&r, canvas).map_or(0, |c| c.area());
    let max_area = bleed_cap(on_canvas, max_layer_bytes);
    // `clipped` grown by `m` on every side, within `extended`.
    let grow = |m: usize| IRect {
        x0: clipped.x0.saturating_sub(m).max(extended.x0),
        y0: clipped.y0.saturating_sub(m).max(extended.y0),
        x1: clipped.x1.saturating_add(m).min(extended.x1),
        y1: clipped.y1.saturating_add(m).min(extended.y1),
    };
    if grow(MAX_FILTER_BLEED).area() <= max_area {
        return Some(bleed(grow(MAX_FILTER_BLEED)));
    }
    // The area grows with the margin: binary-search the widest that fits.
    let (mut lo, mut hi) = (0usize, MAX_FILTER_BLEED);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if grow(mid).area() <= max_area {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Some(bleed(grow(lo)))
}

/// Computes the device bounds of every layer (in `PushLayer` order): the
/// union of its content, intersected with its clip and the viewport.
///
/// Layers are limited to `view`, except that filtered layers (and what
/// they contain) may extend up to `world` (see [`filtered_rect`]). Layers
/// nested in a clipped or masked layer are also limited to its clip and
/// mask region bounds, unless it is filtered.
fn layer_bounds(
    commands: &[SceneCommand],
    view: IRect,
    world: IRect,
    max_layer_bytes: usize,
) -> Vec<Option<LayerRect>> {
    let mut out: Vec<Option<LayerRect>> = Vec::new();
    let mut stack: Vec<OpenLayer> = Vec::new();
    let close = |stack: &mut Vec<OpenLayer>, out: &mut Vec<Option<LayerRect>>| {
        if let Some(l) = stack.pop() {
            let ir = match l.fixed {
                Some(fixed) => fixed,
                None => {
                    let r = match l.clip {
                        Some(c) => l.content.zip(c).and_then(|(a, b)| a.intersection(&b)),
                        None => l.content,
                    };
                    r.and_then(|r| IRect::from_rect(&r, l.view)).map(LayerRect::new)
                }
            };
            if let Some(slot) = out.get_mut(l.index) {
                *slot = ir;
            }
            if let Some(top) = stack.last_mut() {
                top.content = union_opt(top.content, ir.map(|b| b.rect.to_rect()));
            }
        }
    };
    for cmd in commands {
        let b = match cmd {
            SceneCommand::Fill(_) | SceneCommand::Stroke(_) | SceneCommand::Image(_) => cmd.device_bounds(),
            SceneCommand::PushLayer(l) => {
                let clip = l.clip.as_ref().map(|c| clip_bounds(c, 0));
                // A mask region limits the layer like a clip does.
                let region = l
                    .mask
                    .as_ref()
                    .and_then(|m| m.region.as_ref())
                    .map(|r| device_bounds(&r.path, &r.transform));
                let limit = match (clip, region) {
                    (Some(a), Some(b)) => Some(a.zip(b).and_then(|(a, b)| a.intersection(&b))),
                    (a, None) => a,
                    (None, b) => b,
                };
                let parent_view = stack.last().map_or(view, |p| p.view);
                let fixed = l.filter.as_ref().map(|f| {
                    let r = f.region.transform(&f.transform);
                    let r = match limit {
                        Some(c) => c.and_then(|c| r.intersection(&c)),
                        None => Some(r),
                    };
                    filtered_rect(r, parent_view, view, world, max_layer_bytes)
                });
                let own_view = match (fixed, limit) {
                    (Some(fixed), _) => fixed.map_or(parent_view, |b| b.rect),
                    // A clip or mask region hides everything outside it, so
                    // nested layers need not extend (or rasterize) past it.
                    // Filtered layers are excluded above: their filter may
                    // pull content from outside the clip into it.
                    (None, Some(limit)) => limit.and_then(|r| IRect::from_rect(&r, parent_view)).unwrap_or(IRect {
                        x1: parent_view.x0,
                        y1: parent_view.y0,
                        ..parent_view
                    }),
                    (None, None) => parent_view,
                };
                stack.push(OpenLayer {
                    index: out.len(),
                    content: None,
                    clip: limit,
                    fixed,
                    view: own_view,
                });
                out.push(None);
                continue;
            }
            SceneCommand::PopLayer => {
                close(&mut stack, &mut out);
                continue;
            }
        };
        if let Some(top) = stack.last_mut() {
            top.content = union_opt(top.content, b);
        }
    }
    while !stack.is_empty() {
        close(&mut stack, &mut out);
    }
    out
}

/// How far, in whole pixels, filter regions extend past each side of a
/// `w`×`h` canvas (left, top, right, bottom), capped by [`MAX_FILTER_BLEED`].
fn filter_bleed(commands: &[SceneCommand], w: usize, h: usize) -> [usize; 4] {
    let canvas = Rect {
        x0: 0.0,
        y0: 0.0,
        x1: w as f32,
        y1: h as f32,
    };
    let cap = MAX_FILTER_BLEED as f32;
    let past = |v: f32| if v > 0.0 { v.ceil().min(cap) as usize } else { 0 };
    let mut pad = [0usize; 4];
    for cmd in commands {
        if let SceneCommand::PushLayer(l) = cmd
            && let Some(f) = &l.filter
        {
            let r = f.region.transform(&f.transform);
            if r.intersection(&canvas).is_none() {
                continue;
            }
            let p = [past(-r.x0), past(-r.y0), past(r.x1 - canvas.x1), past(r.y1 - canvas.y1)];
            for (a, b) in pad.iter_mut().zip(p) {
                *a = (*a).max(b);
            }
        }
    }
    pad
}

/// Maximum nesting of `clip-path` on `<clipPath>` elements honoured by the rasterizer.
const MAX_CLIP_NESTING: usize = 32;

/// Rows between cancellation checks.
const CANCEL_CHECK_ROWS: usize = 32;

#[derive(Clone, Copy)]
struct Edge {
    x0: f32,
    y0: f32,
    y1: f32,
    dir: i32,
    dxdy: f32,
}

/// A compositing layer backed by premultiplied 16-bit RGBA over `rect`.
///
/// 16-bit storage (not 8-bit) keeps repeated group opacity accurate: with
/// 8-bit premultiplied pixels, multiplying a small alpha by e.g. 0.99 rounds
/// back to the same value and deep nesting stops attenuating.
struct Layer {
    rect: IRect,
    data: Vec<u16>,
    opacity: f32,
    clip: Option<Vec<u8>>,
    blend: BlendMode,
    filter: Option<Box<crate::filter::Filter>>,
    /// Clipped rectangle to retry the filter on (see [`LayerRect`]).
    fallback: Option<IRect>,
}

impl Layer {
    /// A layer over `rect` backed by `data`: `rect.area() * 4` zeros (see
    /// [`Renderer::layer_buf`]).
    fn new(rect: IRect, opacity: f32, clip: Option<Vec<u8>>, data: Vec<u16>) -> Layer {
        Layer {
            rect,
            data,
            opacity: sanitize_opacity(opacity),
            clip,
            blend: BlendMode::Normal,
            filter: None,
            fallback: None,
        }
    }
}

fn sanitize_opacity(o: f32) -> f32 {
    if o.is_finite() { o.clamp_safe(0.0, 1.0) } else { 1.0 }
}

/// A layer that did not fit the limits: its opacity and clip are applied
/// to each child draw instead of to the composited group.
struct VirtualLayer {
    opacity: f32,
    clip: Option<(IRect, Vec<u8>)>,
}

enum Entry {
    Real(Layer),
    Virtual(VirtualLayer),
}

struct Renderer<'a> {
    tol: f32,
    limits: RenderLimits,
    cancel: Option<&'a AtomicBool>,
    stack: Vec<Entry>,
    live_bytes: usize,
    real_layers: usize,
    edges: Vec<Edge>,
    crossings: Vec<u64>,
    /// Coverage row buffers of the single-threaded scan.
    rows: RowBufs,
    /// Flattened fill geometry: points, and the end offset of each polyline.
    points: Vec<Point>,
    ends: Vec<usize>,
    luts: LutCache,
    /// Rendered pattern tiles keyed by (content identity, size, opacity).
    /// Their bytes (`tile_bytes`) count in `live_bytes` against
    /// `max_layer_bytes` while cached.
    tiles: HashMap<(usize, usize, usize, u32), Arc<TilePixels>>,
    tile_bytes: usize,
    /// Freed layer buffers, reused by later layers. Their bytes count with
    /// `live_bytes` against `max_layer_bytes`.
    spare: Vec<Vec<u16>>,
    spare_bytes: usize,
    /// Stack depth that `PopLayer` may not go below (the base of the
    /// command list currently being run).
    floor: usize,
    /// Current nesting of isolated sub-renders (masks, pattern tiles).
    nesting: usize,
    /// Rasterizer threads (1 = calling thread only).
    threads: usize,
    /// Top-level draws still allowed by `limits.max_scene_commands`.
    draws_left: usize,
    /// Pixel work still allowed by `limits.max_pixel_work`.
    work_left: u64,
}

/// Maximum number of spare layer buffers kept for reuse.
const MAX_SPARE_LAYERS: usize = 8;

/// Maximum nesting of isolated sub-renders (mask inside pattern inside …).
const MAX_SUBRENDER_NESTING: usize = 8;

/// Cache key of a gradient lookup table: stop-list identity, opacity bits
/// and linear-light interpolation.
type LutKey = (usize, u32, bool);

/// Gradient lookup tables shared between draws of the same gradient,
/// keyed by stop-list identity, opacity and interpolation space.
///
/// Entries hold a [`Weak`] to their stops, which keeps the allocation (not
/// the stops) alive: its address cannot be reused while the entry exists,
/// so a pointer key can never hit a different stop list, even across
/// frames of a long-lived [`Rasterizer`].
#[derive(Default)]
struct LutCache {
    map: HashMap<LutKey, (Weak<[GradientStop]>, Lut)>,
}

/// A gradient lookup table of premultiplied colors.
type Lut = Arc<[[f32; 4]]>;

/// Maximum number of cached gradient lookup tables.
const MAX_CACHED_LUTS: usize = 1024;

impl LutCache {
    fn get(&mut self, stops: &Arc<[GradientStop]>, opacity: f32, linear_rgb: bool) -> Arc<[[f32; 4]]> {
        let o = if opacity.is_finite() {
            opacity.clamp_safe(0.0, 1.0)
        } else {
            1.0
        };
        // The pointer is a cache key only; the cache holds no reference, so
        // a stale key can only cause a (correct) miss, never a wrong hit,
        // as long as the stops are alive during rendering (they are: the
        // scene owns them).
        let key = (
            Arc::as_ptr(stops) as *const GradientStop as usize,
            o.to_bits(),
            linear_rgb,
        );
        if let Some((_, l)) = self.map.get(&key) {
            return Arc::clone(l);
        }
        let lut: Arc<[[f32; 4]]> = build_lut(stops, linear_rgb).into_iter().map(|c| scale4(c, o)).collect();
        if self.map.len() >= MAX_CACHED_LUTS {
            self.prune();
        }
        if self.map.len() < MAX_CACHED_LUTS {
            self.map.insert(key, (Arc::downgrade(stops), Arc::clone(&lut)));
        }
        lut
    }

    /// Drops the tables of stop lists nobody holds any more (freeing their
    /// allocations).
    fn prune(&mut self) {
        self.map.retain(|_, (stops, _)| stops.strong_count() > 0);
    }
}

#[inline]
fn scale4(c: [f32; 4], k: f32) -> [f32; 4] {
    [c[0] * k, c[1] * k, c[2] * k, c[3] * k]
}

/// Coverage multiplier contributed by virtual layers above the target.
struct Modifiers<'m> {
    alpha: f32,
    clips: Vec<(&'m IRect, &'m [u8])>,
}

impl Modifiers<'_> {
    /// No virtual-layer opacity or clip is active.
    fn is_trivial(&self) -> bool {
        self.alpha >= 1.0 && self.clips.is_empty()
    }

    #[inline]
    fn at(&self, x: usize, y: usize) -> f32 {
        let mut a = self.alpha;
        for (r, m) in &self.clips {
            if x < r.x0 || x >= r.x1 || y < r.y0 || y >= r.y1 {
                return 0.0;
            }
            // An empty buffer means "fully hidden" (see push_layer).
            a *= m
                .get((y - r.y0) * r.w() + (x - r.x0))
                .map_or(0.0, |&v| v as f32 / 255.0);
        }
        a
    }
}

/// Splits the layer stack into the topmost real layer (mutable) and the
/// modifiers from the virtual layers above it.
fn target_and_modifiers(stack: &mut [Entry]) -> Option<(&mut Layer, Modifiers<'_>)> {
    let real = stack.iter().rposition(|e| matches!(e, Entry::Real(_)))?;
    let (lower, upper) = stack.split_at_mut(real + 1);
    let mut mods = Modifiers {
        alpha: 1.0,
        clips: Vec::new(),
    };
    for e in upper.iter() {
        if let Entry::Virtual(v) = e {
            mods.alpha *= v.opacity;
            if let Some((r, m)) = &v.clip {
                mods.clips.push((r, m.as_slice()));
            }
        }
    }
    match lower.last_mut() {
        Some(Entry::Real(l)) => Some((l, mods)),
        _ => None,
    }
}

impl Renderer<'_> {
    /// Builds the shader for a paint (pattern tiles are rendered here).
    fn shader(&mut self, paint: &Paint, object: &Transform) -> Result<Option<Shader>, SvgError> {
        let Paint::Pattern(p) = paint else {
            return Ok(Shader::new(paint, object, &mut self.luts));
        };
        let total = *object * p.transform;
        let Some(inv) = total.invert() else { return Ok(None) };
        let (tw0, th0) = (p.tile.width(), p.tile.height());
        if !(tw0 > 0.0 && th0 > 0.0) {
            return Ok(None);
        }
        // Tile resolution: device pixels per pattern unit along each axis.
        let sx = (total.a * total.a + total.b * total.b).sqrt() as f32;
        let sy = (total.c * total.c + total.d * total.d).sqrt() as f32;
        let mut tw = (tw0 * sx).ceil();
        let mut th = (th0 * sy).ceil();
        if !(tw.is_finite() && th.is_finite()) {
            return Ok(None);
        }
        tw = tw.clamp_safe(1.0, MAX_TILE_DIM as f32);
        th = th.clamp_safe(1.0, MAX_TILE_DIM as f32);
        let area = tw * th;
        if area > MAX_TILE_PIXELS as f32 {
            let k = (MAX_TILE_PIXELS as f32 / area).sqrt();
            tw = (tw * k).floor().max(1.0);
            th = (th * k).floor().max(1.0);
        }
        let (mut tw, mut th) = (tw as usize, th as usize);
        // The tile's render layer and its cached pixels must fit the layer
        // budget. Cached tiles are dropped first, then the tile resolution
        // is halved until it fits; a pattern that fits at no resolution is
        // not drawn.
        let need = |w: usize, h: usize| w * h * (LAYER_BYTES_PER_PIXEL + TILE_BYTES_PER_PIXEL);
        if !self.fits_live(need(tw, th)) {
            self.evict_tiles();
        }
        while !self.fits_live(need(tw, th)) && (tw > 1 || th > 1) {
            tw = tw.div_ceil(2);
            th = th.div_ceil(2);
        }
        if !self.fits_live(need(tw, th)) {
            return Ok(None);
        }
        let key = (
            Arc::as_ptr(&p.commands) as *const SceneCommand as usize,
            tw,
            th,
            p.opacity.to_bits(),
        );
        let tile_px = match self.tiles.get(&key) {
            Some(t) => Arc::clone(t),
            None => {
                let extra = Transform::scale(tw as f32 / tw0, th as f32 / th0);
                let commands = prefix_transform(&p.commands, &extra);
                let rect = IRect {
                    x0: 0,
                    y0: 0,
                    x1: tw,
                    y1: th,
                };
                let Some(layer) = self.render_isolated(&commands, rect, rect)? else {
                    return Ok(None);
                };
                let o = if p.opacity.is_finite() {
                    p.opacity.clamp_safe(0.0, 1.0)
                } else {
                    1.0
                };
                let data = layer
                    .data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|q| q.map(|c| c as f32 / U16_SCALE * o))
                    .collect();
                let t = Arc::new(TilePixels { w: tw, h: th, data });
                // Every tile is cached, so its bytes stay counted while a
                // draw samples it (no draw is in progress while another
                // tile is rendered, so evicting here frees nothing in use).
                if self.tiles.len() >= MAX_CACHED_TILES {
                    self.evict_tiles();
                }
                let bytes = tw * th * TILE_BYTES_PER_PIXEL;
                self.tile_bytes += bytes;
                self.live_bytes += bytes;
                self.tiles.insert(key, Arc::clone(&t));
                t
            }
        };
        Ok(Some(Shader::Pattern {
            inv,
            tile: p.tile,
            tile_px,
        }))
    }

    /// Renders `commands` into a fresh transparent layer covering `rect`
    /// and returns it (filtered layers may extend up to `world`). The
    /// current layer stack is preserved. Returns `Ok(None)` if the nesting
    /// or memory limits do not allow it.
    fn render_isolated(
        &mut self,
        commands: &[SceneCommand],
        rect: IRect,
        world: IRect,
    ) -> Result<Option<Layer>, SvgError> {
        let bytes = rect.area() * LAYER_BYTES_PER_PIXEL;
        let first = self.stack.is_empty();
        // The very first (base) canvas is always allowed; it is bounded by MAX_PIXELS.
        if !first && !self.can_isolate(rect) {
            return Ok(None);
        }
        let saved_stack = core::mem::take(&mut self.stack);
        let saved_floor = self.floor;
        self.nesting += 1;
        self.live_bytes += bytes;
        self.real_layers += 1;
        let data = self.layer_buf(rect.area() * 4);
        self.stack.push(Entry::Real(Layer::new(rect, 1.0, None, data)));
        self.floor = 1;
        let result = self.run(commands, rect, world);
        while self.stack.len() > 1 {
            self.pop_layer();
        }
        let layer = match self.stack.pop() {
            Some(Entry::Real(l)) => Some(l),
            _ => None,
        };
        self.live_bytes -= bytes;
        self.real_layers -= 1;
        self.nesting -= 1;
        self.stack = saved_stack;
        self.floor = saved_floor;
        result.map(|()| layer)
    }

    /// Whether the nesting and memory limits allow an isolated sub-render
    /// over `rect` (see [`render_isolated`](Self::render_isolated)).
    fn can_isolate(&self, rect: IRect) -> bool {
        self.nesting < MAX_SUBRENDER_NESTING
            && self
                .live_bytes
                .saturating_add(rect.area().saturating_mul(LAYER_BYTES_PER_PIXEL))
                <= self.limits.max_layer_bytes
    }

    /// Executes a command list on top of the current stack.
    fn run(&mut self, commands: &[SceneCommand], view: IRect, world: IRect) -> Result<(), SvgError> {
        let bounds = layer_bounds(commands, view, world, self.limits.max_layer_bytes);
        let mut push_index = 0usize;
        let mut skip_depth = 0usize;
        for (at, cmd) in commands.iter().enumerate() {
            if self.cancelled() {
                return Err(SvgError::Cancelled);
            }
            if skip_depth > 0 {
                match cmd {
                    SceneCommand::PushLayer(_) => {
                        push_index += 1;
                        skip_depth += 1;
                    }
                    SceneCommand::PopLayer => skip_depth -= 1,
                    _ => {}
                }
                continue;
            }
            match cmd {
                SceneCommand::Fill(_) | SceneCommand::Stroke(_) | SceneCommand::Image(_) if !self.take_draw() => {}
                SceneCommand::Fill(f) => self.fill(f)?,
                SceneCommand::Stroke(s) => self.stroke(s)?,
                SceneCommand::Image(i) => self.image(i)?,
                SceneCommand::PushLayer(l) => {
                    let b = bounds.get(push_index).copied().flatten();
                    push_index += 1;
                    // Layers count against `max_scene_commands` like draws;
                    // past it, a layer is skipped with its content.
                    match b {
                        Some(b) if self.take_draw() && self.charge_work(b.rect.area() as u64) => {
                            if let Some(f) = l.filter.as_deref()
                                && needs_filter_space(&f.transform)
                            {
                                // Rendered here as a whole; skip the content
                                // and the matching `PopLayer` below.
                                self.filtered_in_user_space(&commands[at..], l, f, b)?;
                                skip_depth = 1;
                            } else {
                                self.push_layer(l, b, true)?;
                            }
                        }
                        _ => skip_depth = 1,
                    }
                }
                SceneCommand::PopLayer => self.pop_layer(),
            }
        }
        // The last command may have been a filtered layer that stopped early.
        if self.cancelled() {
            return Err(SvgError::Cancelled);
        }
        Ok(())
    }

    /// A filtered layer whose transform rotates, skews or mirrors: filter
    /// effects are defined in the element's user space, so the content is
    /// rendered into an axis-aligned buffer in filter space (user space
    /// scaled by the transform's axis lengths, as resvg and browsers do),
    /// filtered there, and drawn back through the remaining rotation or
    /// skew as a smoothed image inside the layer, which then composites
    /// with its clip, mask, opacity and blend mode as usual.
    ///
    /// `from` starts at the layer's `PushLayer`. The buffer is the filter
    /// region over the visible layer mapped back, with edge bleed and at a
    /// resolution chosen by [`filter_space_buf`] within the device path's
    /// area caps; the filter itself keeps every budget and fallback of
    /// [`apply_filter`](Self::apply_filter).
    fn filtered_in_user_space(
        &mut self,
        from: &[SceneCommand],
        l: &LayerCommand,
        f: &crate::filter::Filter,
        bounds: LayerRect,
    ) -> Result<(), SvgError> {
        let t = f.transform;
        let (sx, sy) = (t.a.hypot(t.b), t.c.hypot(t.d));
        let inv = t.invert();
        // The content between this `PushLayer` and its `PopLayer`.
        let mut depth = 0usize;
        let end = from
            .iter()
            .position(|c| {
                match c {
                    SceneCommand::PushLayer(_) => depth += 1,
                    SceneCommand::PopLayer => depth = depth.saturating_sub(1),
                    _ => {}
                }
                depth == 0
            })
            .unwrap_or(from.len());
        let content = from.get(1..end).unwrap_or_default();
        let Some(inv) = inv.filter(|_| sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0) else {
            // Degenerate transform: nothing to filter (an empty layer).
            self.push_layer(l, LayerRect::new(bounds.fallback.unwrap_or(bounds.rect)), false)?;
            self.pop_layer();
            return Ok(());
        };
        // Filter space: device → user → scaled. The buffer covers the filter
        // region where it can reach the visible layer, grown towards the
        // layer's edge bleed within the device path's area cap, so memory
        // follows the visible area (times the transform's distortion of a
        // bounding box), never the bleed alone.
        let clipped = bounds.fallback.unwrap_or(bounds.rect);
        let to_filter = Transform::scale(sx, sy) * inv;
        let region = f.region.transform(&Transform::scale(sx, sy));
        let reach = |r: IRect| {
            region
                .intersection(&r.to_rect().transform(&to_filter))
                .filter(|r| r.width() >= 0.5 && r.height() >= 0.5)
        };
        let (bleed_max, core_max) = (
            bleed_cap(clipped.area(), self.limits.max_layer_bytes),
            area_cap(clipped.area()),
        );
        let buf = reach(clipped)
            .and_then(|core| filter_space_buf(core, reach(bounds.rect).unwrap_or(core), bleed_max, core_max));
        // The filter runs in the buffer: the layer needs no bleed.
        self.push_layer(l, LayerRect::new(clipped), false)?;
        if let Some(FilterBuf { x0, y0, w, h, k }) = buf {
            // Device → buffer pixels, and the filter's user → buffer pixels.
            let to_buf = Transform::translate(-x0, -y0) * Transform::scale(1.0 / k, 1.0 / k) * to_filter;
            let rect = IRect {
                x0: 0,
                y0: 0,
                x1: w,
                y1: h,
            };
            // Copy the content only once the buffer is known to fit.
            if self.charge_work(rect.area() as u64)
                && self.can_isolate(rect)
                && let Some(mut layer) = self.render_isolated(&prefix_transform(content, &to_buf), rect, rect)?
            {
                // The buffer and its RGBA copy stay counted until drawn, so
                // the filter's memory budget does not spend them twice.
                let held = layer.data.len() * 2 + w * h * 4;
                self.live_bytes += held;
                let filter = Prefix::new(to_buf).filter(f, 0);
                self.apply_filter(&mut layer, &filter);
                let mut rgba = vec![0u8; w * h * 4];
                to_rgba8(&mut rgba, &layer.data, false);
                drop(layer);
                let drawn = match Pixmap::from_rgba(w as u32, h as u32, rgba) {
                    Some(image) => self.image(&ImageCommand {
                        image: Arc::new(image),
                        transform: to_buf.invert().unwrap_or(Transform::IDENTITY),
                        smooth: true,
                    }),
                    None => Ok(()),
                };
                self.live_bytes -= held;
                drawn?;
            }
        }
        self.pop_layer();
        Ok(())
    }

    /// `n` zeros for a layer: a spare buffer if one is large enough, else
    /// a new one (zeroed by the allocator, which is cheaper than clearing)
    /// after dropping spares until spare and live bytes stay within
    /// `max_layer_bytes`.
    fn layer_buf(&mut self, n: usize) -> Vec<u16> {
        if let Some(i) = self.spare.iter().position(|b| b.capacity() >= n) {
            let mut b = self.spare.swap_remove(i);
            self.spare_bytes -= b.capacity() * 2;
            b.clear();
            b.resize(n, 0);
            return b;
        }
        self.evict_spare(n.saturating_mul(2));
        vec![0; n]
    }

    /// Whether `extra` more live bytes fit the layer budget (spare buffers
    /// are dropped first if they are in the way).
    fn fits_live(&mut self, extra: usize) -> bool {
        self.evict_spare(extra);
        self.live_bytes.saturating_add(extra) <= self.limits.max_layer_bytes
    }

    /// Drops every cached pattern tile and releases its bytes.
    fn evict_tiles(&mut self) {
        self.tiles.clear();
        self.live_bytes -= self.tile_bytes;
        self.tile_bytes = 0;
    }

    /// Drops spare buffers until `extra` more bytes fit the layer budget.
    fn evict_spare(&mut self, extra: usize) {
        while self.live_bytes.saturating_add(self.spare_bytes).saturating_add(extra) > self.limits.max_layer_bytes
            && let Some(b) = self.spare.pop()
        {
            self.spare_bytes -= b.capacity() * 2;
        }
    }

    /// Keeps a freed layer buffer for reuse if it fits the budget.
    fn recycle(&mut self, buf: Vec<u16>) {
        let bytes = buf.capacity() * 2;
        if self.spare.len() < MAX_SPARE_LAYERS
            && self.live_bytes.saturating_add(self.spare_bytes).saturating_add(bytes) <= self.limits.max_layer_bytes
        {
            self.spare_bytes += bytes;
            self.spare.push(buf);
        }
    }

    /// Spends one top-level draw from [`RenderLimits::max_scene_commands`],
    /// so a scene built by hand cannot bypass the limit the scene builder
    /// enforces. Draws inside masks and pattern tiles were already counted
    /// when they were emitted; they are bounded by their own data.
    /// Spends `units` of pixel work; `false` (and nothing left) when they
    /// do not fit `max_pixel_work`, which drops the rest of the scene.
    fn charge_work(&mut self, units: u64) -> bool {
        if units > self.work_left {
            self.work_left = 0;
            return false;
        }
        self.work_left -= units;
        true
    }

    fn take_draw(&mut self) -> bool {
        if self.work_left == 0 {
            return false;
        }
        if self.nesting > 1 {
            return true;
        }
        if self.draws_left == 0 {
            return false;
        }
        self.draws_left -= 1;
        true
    }

    fn cancelled(&self) -> bool {
        self.cancel.is_some_and(|c| c.load(Ordering::Relaxed))
    }

    /// The pixel rectangle draws are clipped to (the topmost real layer).
    fn target_rect(&self) -> Option<IRect> {
        self.stack.iter().rev().find_map(|e| match e {
            Entry::Real(l) => Some(l.rect),
            Entry::Virtual(_) => None,
        })
    }

    fn fill(&mut self, f: &FillCommand) -> Result<(), SvgError> {
        let Some(rect) = self.target_rect() else { return Ok(()) };
        let Some(shader) = self.shader(&f.paint, &f.transform)? else {
            return Ok(());
        };
        let cull = rect.to_rect().outset(1.0);
        let (mut points, mut ends) = (core::mem::take(&mut self.points), core::mem::take(&mut self.ends));
        // Stop flattening once the points could not fit the edge budget
        // (horizontal edges are dropped later, hence the factor 2): an
        // oversized path is skipped either way, but no longer after
        // flattening it completely.
        let max_points = flatten_budget(self.limits.max_path_edges);
        if !f
            .path
            .flatten_transformed_into(&f.transform, self.tol, Some(cull), max_points, &mut points, &mut ends)
        {
            points.clear();
            ends.clear();
            trim_points(&mut points, &mut ends, max_points);
            (self.points, self.ends) = (points, ends);
            return Ok(());
        }
        let mut start = 0;
        let polys = ends.iter().map(|&end| {
            let poly = points.get(start..end).unwrap_or_default();
            start = end;
            poly
        });
        let result = self.paint_polys(polys, f.rule, rect, &shader, f.anti_alias);
        (self.points, self.ends) = (points, ends);
        result
    }

    fn image(&mut self, img: &ImageCommand) -> Result<(), SvgError> {
        let Some(rect) = self.target_rect() else { return Ok(()) };
        let Some(inv) = img.transform.invert() else {
            return Ok(());
        };
        let r = image_rect(img);
        let quad = [
            Point::new(r.x0, r.y0),
            Point::new(r.x1, r.y0),
            Point::new(r.x1, r.y1),
            Point::new(r.x0, r.y1),
        ]
        .map(|p| img.transform.apply(p));
        let shader = Shader::Image {
            inv,
            image: Arc::clone(&img.image),
            smooth: img.smooth,
        };
        self.paint_polys(std::iter::once(&quad[..]), FillRule::NonZero, rect, &shader, true)
    }

    fn stroke(&mut self, s: &StrokeCommand) -> Result<(), SvgError> {
        let Some(rect) = self.target_rect() else { return Ok(()) };
        let scale = s.transform.max_scale();
        if !(scale.is_finite() && scale > 0.0) {
            return Ok(());
        }
        let Some(inv) = s.transform.invert() else { return Ok(()) };
        // Cull in user space: the device rect mapped back, grown by the
        // stroke's reach (in user units).
        let user_cull = rect
            .to_rect()
            .outset(1.0)
            .transform(&inv)
            .outset(stroke_extent(s) / scale);
        let user_tol = self.tol / scale;
        let budget = self.limits.max_path_edges;
        let Some(polys) = s
            .path
            .flatten_culled_limited(user_tol, Some(user_cull), flatten_budget(budget))
        else {
            return Ok(());
        };
        let outlines = match stroke_polylines(&polys, &s.style, user_tol, budget) {
            Some(o) => o,
            None => {
                // Degrade gracefully: cheap joins/caps, then give up.
                let cheap = StrokeStyle {
                    join: LineJoin::Bevel,
                    cap: LineCap::Butt,
                    ..s.style.clone()
                };
                match stroke_polylines(&polys, &cheap, user_tol, budget) {
                    Some(o) => o,
                    None => return Ok(()),
                }
            }
        };
        drop(polys);
        let device: Vec<Vec<Point>> = outlines
            .into_iter()
            .map(|poly| poly.into_iter().map(|p| s.transform.apply(p)).collect())
            .collect();
        let Some(shader) = self.shader(&s.paint, &s.transform)? else {
            return Ok(());
        };
        self.paint_polys(
            device.iter().map(Vec::as_slice),
            FillRule::NonZero,
            rect,
            &shader,
            s.anti_alias,
        )
    }

    fn paint_polys<'p>(
        &mut self,
        polys: impl Iterator<Item = &'p [Point]>,
        rule: FillRule,
        rect: IRect,
        shader: &Shader,
        anti_alias: bool,
    ) -> Result<(), SvgError> {
        let Some(edge_work) = self.build_edges(polys, rect) else {
            return Ok(());
        };
        let Some(setup) = ScanSetup::new(&mut self.edges, rect) else {
            return Ok(());
        };
        // The scanned area, plus the edges: a path of many tall edges costs
        // far more than its bounding box.
        let area = setup.rect.w().saturating_mul(setup.y_end - setup.y_start) as u64;
        if !self.charge_work(area.saturating_add(edge_work)) {
            return Ok(());
        }
        let edges = core::mem::take(&mut self.edges);
        let bands = self.bands(setup.y_end - setup.y_start, setup.rect.w(), edges.len());
        let mut crossings = core::mem::take(&mut self.crossings);
        let mut rows = core::mem::take(&mut self.rows);
        let cancel = self.cancel;
        let result = match target_and_modifiers(&mut self.stack) {
            Some((layer, mods)) if bands <= 1 => {
                let mut band = Band {
                    rect: layer.rect,
                    y0: layer.rect.y0,
                    y1: layer.rect.y1,
                    data: &mut layer.data,
                };
                setup.rows(
                    &edges,
                    &mut crossings,
                    &mut rows,
                    rule,
                    setup.y_start,
                    setup.y_end,
                    cancel,
                    |y, x0, row| {
                        blend_row(&mut band, &mods, shader, y, x0, row, anti_alias);
                    },
                )
            }
            Some((layer, mods)) => {
                let (edges, setup, mods) = (&edges, &setup, &mods);
                par_bands(
                    &mut layer.data,
                    layer.rect,
                    setup.y_start,
                    setup.y_end,
                    bands,
                    |mut band| {
                        let (y0, y1) = (band.y0, band.y1);
                        let bufs = &mut RowBufs::default();
                        setup.rows(edges, &mut Vec::new(), bufs, rule, y0, y1, cancel, |y, x0, row| {
                            blend_row(&mut band, mods, shader, y, x0, row, anti_alias);
                        })
                    },
                )
            }
            None => Ok(()),
        };
        self.edges = edges;
        self.crossings = crossings;
        self.rows = rows;
        result
    }

    /// Number of bands to split work over `rows` × `width` pixels into:
    /// 1 unless threads are enabled and the work is large enough. Each
    /// extra thread's scratch (a crossing per edge and a few row buffers)
    /// must fit the remaining layer budget, so limits hold in total.
    fn bands(&self, rows: usize, width: usize, edges: usize) -> usize {
        if self.threads <= 1 || rows.saturating_mul(width) < MIN_PARALLEL_PIXELS {
            return 1;
        }
        let scratch = edges.saturating_mul(8).saturating_add(width.saturating_mul(16)).max(1);
        let free = self.limits.max_layer_bytes.saturating_sub(self.live_bytes);
        self.threads
            .min(rows / MIN_BAND_ROWS)
            .min((free / scratch).saturating_add(1))
            .max(1)
    }

    /// Builds the edge list for polygons clipped to `rect` and returns its
    /// work in [`max_pixel_work`](RenderLimits::max_pixel_work) units (see
    /// [`edge_work`]). `None` if there is nothing to draw or the edge budget
    /// is exceeded.
    fn build_edges<'p>(&mut self, polys: impl Iterator<Item = &'p [Point]>, rect: IRect) -> Option<u64> {
        self.edges.clear();
        // Pixel rows the edges span inside `rect`.
        let mut rows = 0u64;
        let (left, right) = (rect.x0 as f32, rect.x1 as f32);
        let (top, bottom) = (rect.y0 as f32, rect.y1 as f32);
        for poly in polys {
            let n = poly.len();
            if n < 2 {
                continue;
            }
            for i in 0..n {
                let a = poly[i];
                let b = poly[(i + 1) % n];
                if !a.is_finite() || !b.is_finite() || a.y == b.y {
                    continue;
                }
                let (p, q, dir) = if a.y < b.y { (a, b, 1) } else { (b, a, -1) };
                // Edges entirely above or below the rect never affect it.
                if q.y <= top || p.y >= bottom {
                    continue;
                }
                // Edges entirely left or right only contribute winding (or
                // close spans): flatten them onto a vertical line just
                // outside the rect so the scan can stay narrow.
                let (x0, dxdy) = if p.x.max(q.x) < left {
                    (left - 1.0, 0.0)
                } else if p.x.min(q.x) >= right {
                    (right + 1.0, 0.0)
                } else {
                    let d = (q.x - p.x) / (q.y - p.y);
                    (p.x, if d.is_finite() { d } else { 0.0 })
                };
                self.edges.push(Edge {
                    x0,
                    y0: p.y,
                    y1: q.y,
                    dir,
                    dxdy,
                });
                // Both ends are finite, so is the span (`as` saturates).
                rows = rows.saturating_add((q.y.min(bottom).ceil() - p.y.max(top).floor()) as u64);
                if self.edges.len() > self.limits.max_path_edges {
                    self.edges.clear();
                    return None;
                }
            }
        }
        (!self.edges.is_empty()).then(|| edge_work(rows, self.edges.len()))
    }

    /// Pushes a layer for `l`, with its filter when `filtered` (a layer
    /// filtered in filter space pushes it without).
    fn push_layer(&mut self, l: &LayerCommand, bounds: LayerRect, filtered: bool) -> Result<(), SvgError> {
        let filter = l.filter.as_ref().filter(|_| filtered);
        let rect = bounds.rect;
        let bytes = rect.area() * LAYER_BYTES_PER_PIXEL;
        let needs_coverage = l.clip.is_some() || l.mask.is_some();
        let clip_bytes = if needs_coverage { rect.area() } else { 0 };
        let fits = self.real_layers < self.limits.max_layer_depth
            && self.live_bytes.saturating_add(bytes + clip_bytes) <= self.limits.max_layer_bytes;
        if fits {
            let clip = if needs_coverage {
                Some(self.layer_coverage(l, rect)?)
            } else {
                None
            };
            self.live_bytes += bytes + clip_bytes;
            self.real_layers += 1;
            let data = self.layer_buf(rect.area() * 4);
            let mut layer = Layer::new(rect, l.opacity, clip, data);
            layer.blend = l.blend;
            layer.filter = filter.cloned();
            layer.fallback = bounds.fallback;
            self.stack.push(Entry::Real(layer));
        } else {
            // Over budget: approximate by applying opacity and coverage to
            // each child draw. If even the coverage buffer does not fit, a
            // clipped/masked layer is hidden entirely rather than drawn
            // unclipped (never reveal content that was meant to be hidden).
            let clip = if filter.is_some() {
                // A filter needs its own buffer: hide rather than draw unfiltered.
                Some((rect, Vec::new()))
            } else if !needs_coverage {
                None
            } else if self.live_bytes.saturating_add(clip_bytes) <= self.limits.max_layer_bytes {
                self.live_bytes += clip_bytes;
                Some((rect, self.layer_coverage(l, rect)?))
            } else {
                Some((rect, Vec::new()))
            };
            self.stack.push(Entry::Virtual(VirtualLayer {
                opacity: sanitize_opacity(l.opacity),
                clip,
            }));
        }
        Ok(())
    }

    /// Runs a filter over a layer's pixels in place (transparent on failure).
    ///
    /// Order of attempts: full resolution; the clipped rectangle when edge
    /// bleed made the layer too large; then reduced resolution (the layer
    /// averaged down by an integer factor, filtered with a scaled
    /// transform and upsampled), so a filtered element at a large output
    /// size is drawn softer instead of disappearing.
    ///
    /// Each attempt costs its filter area times
    /// [`work_per_pixel`](crate::filter::work_per_pixel) of `max_pixel_work`.
    /// Attempts get cheaper in order and are charged only what they cost
    /// beyond the attempts before them; one the remaining budget cannot
    /// pay for is skipped, so a filter over the budget at full resolution
    /// degrades to a reduced one, like a filter over its memory limit. Only
    /// a filter that fits at no resolution is hidden, and spends the rest
    /// of the budget (which drops the rest of the scene).
    fn apply_filter(&mut self, layer: &mut Layer, filter: &crate::filter::Filter) {
        let per = crate::filter::work_per_pixel(filter);
        let cost =
            |r: IRect, k: usize| (r.w().div_ceil(k).saturating_mul(r.h().div_ceil(k)).saturating_mul(per)) as u64;
        let mut charged = 0u64;
        let stop = crate::filter::Stop(self.cancel);
        if self.afford(&mut charged, cost(layer.rect, 1)) && self.try_filter(layer, filter, 1) {
            return;
        }
        if let Some(clipped) = layer.fallback.take()
            && !stop.hit()
            && crop_layer(layer, clipped)
            && self.afford(&mut charged, cost(clipped, 1))
            && self.try_filter(layer, filter, 1)
        {
            return;
        }
        let area = layer.rect.area() as f64;
        let mut k = ((area / crate::filter::MAX_FILTER_PIXELS as f64).sqrt().ceil() as usize).max(2);
        let mut tries = 0;
        // Up to three attempts, over at most four halvings of resolution.
        for _ in 0..4 {
            if stop.hit() || tries == 3 {
                break;
            }
            if self.afford(&mut charged, cost(layer.rect, k)) {
                tries += 1;
                if self.try_filter(layer, filter, k) {
                    return;
                }
            }
            k *= 2;
        }
        if charged == 0 {
            // No resolution fits the budget: hidden, and the budget spent.
            self.work_left = 0;
        }
        layer.data.fill(0);
    }

    /// Raises what a filter has paid, `charged`, to `units`: `false` (and
    /// nothing spent) if the remaining work budget cannot pay the
    /// difference.
    fn afford(&mut self, charged: &mut u64, units: u64) -> bool {
        let extra = units.saturating_sub(*charged);
        if extra > self.work_left {
            return false;
        }
        self.work_left -= extra;
        *charged = (*charged).max(units);
        true
    }

    /// One filter attempt at `1/k` resolution; `false` if it could not run
    /// within limits (or was cancelled), leaving the layer unchanged.
    fn try_filter(&mut self, layer: &mut Layer, filter: &crate::filter::Filter, k: usize) -> bool {
        use crate::filter::{Buf, Filter, FilterKind, MAX_FE_IMAGES, MAX_FILTER_PIXELS};
        let r = layer.rect;
        let (sw, sh) = (r.w().div_ceil(k), r.h().div_ceil(k));
        if sw.saturating_mul(sh) > MAX_FILTER_PIXELS {
            return false;
        }
        let src = Buf::from_pixels(sw, sh, downsample(&layer.data, r, k));
        // feImage content is rendered up front, within the memory budget
        // (one f32 buffer each); content that does not fit is transparent.
        let image_bytes = (sw * sh).saturating_mul(16);
        let mut images = Vec::new();
        let mut used = 0usize;
        for p in &filter.primitives {
            let mut img = None;
            if let FilterKind::Image { commands } = &p.kind
                && used < MAX_FE_IMAGES
                && self
                    .live_bytes
                    .saturating_add(image_bytes.saturating_mul(used + 1))
                    .saturating_add(r.area().saturating_mul(LAYER_BYTES_PER_PIXEL))
                    <= self.limits.max_layer_bytes
            {
                used += 1;
                if let Ok(Some(content)) = self.render_isolated(commands, r, r) {
                    img = Some(Buf::from_pixels(sw, sh, downsample(&content.data, r, k)));
                    self.recycle(content.data);
                }
            }
            images.push(img);
        }
        let budget = self
            .limits
            .max_layer_bytes
            .saturating_sub(self.live_bytes)
            .saturating_sub(image_bytes.saturating_mul(used));
        let stop = crate::filter::Stop(self.cancel);
        let kf = k as f32;
        let scaled;
        let f = if k == 1 {
            filter
        } else {
            scaled = Filter {
                transform: Transform::scale(1.0 / k as f64, 1.0 / k as f64) * filter.transform,
                ..filter.clone()
            };
            &scaled
        };
        let origin = (r.x0 as f32 / kf, r.y0 as f32 / kf);
        let Some(out) = crate::filter::apply(f, &src, &images, origin, budget, stop) else {
            return false;
        };
        if k == 1 {
            for (d, s) in layer.data.as_chunks_mut::<4>().0.iter_mut().zip(&out.px) {
                *d = s.map(to_u16);
            }
        } else {
            upsample(&out, &mut layer.data, r, k);
        }
        true
    }

    /// Combined clip × mask coverage of a layer over `rect`.
    fn layer_coverage(&mut self, l: &LayerCommand, rect: IRect) -> Result<Vec<u8>, SvgError> {
        let mut cov = match (&l.clip, &l.mask) {
            (Some(c), _) => self.clip_mask(c, rect, 0),
            // A mask alone is the coverage (255 × v rounds back to v).
            (None, Some(m)) => return self.mask_values(m, rect, 0),
            (None, None) => vec![255; rect.area()],
        };
        if let Some(m) = &l.mask {
            let mv = self.mask_values(m, rect, 0)?;
            for (c, v) in cov.iter_mut().zip(mv) {
                *c = ((*c as u32 * v as u32 + 127) / 255) as u8;
            }
        }
        Ok(cov)
    }

    /// Renders a mask over `rect` and converts it to coverage.
    fn mask_values(&mut self, mask: &Mask, rect: IRect, depth: usize) -> Result<Vec<u8>, SvgError> {
        if depth >= MAX_SUBRENDER_NESTING {
            return Ok(vec![0; rect.area()]);
        }
        let Some(layer) = self.render_isolated(&mask.commands, rect, rect)? else {
            // Could not be rendered within limits: fully masked.
            return Ok(vec![0; rect.area()]);
        };
        let mut out: Vec<u8> = layer
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                let v = match mask.kind {
                    MaskKind::Luminance if mask.linear_rgb => {
                        // Unpremultiply, linearize, weight, premultiply.
                        let a = p[3] as f32;
                        if a <= 0.0 {
                            0.0
                        } else {
                            let lin = |c: u16| srgb_to_linear(c as f32 / a);
                            (0.2125 * lin(p[0]) + 0.7154 * lin(p[1]) + 0.0721 * lin(p[2])) * a / U16_SCALE
                        }
                    }
                    MaskKind::Luminance => {
                        (0.2125 * p[0] as f32 + 0.7154 * p[1] as f32 + 0.0721 * p[2] as f32) / U16_SCALE
                    }
                    MaskKind::Alpha => p[3] as f32 / U16_SCALE,
                };
                (v.clamp_safe(0.0, 1.0) * 255.0 + 0.5) as u8
            })
            .collect();
        drop(layer);
        if let Some(region) = &mask.region {
            let clip = ClipPath {
                shapes: vec![region.clone()],
                clip: None,
            };
            let r = self.clip_mask(&clip, rect, 0);
            for (o, c) in out.iter_mut().zip(r) {
                *o = ((*o as u32 * c as u32 + 127) / 255) as u8;
            }
        }
        if let Some(nested) = &mask.mask {
            let n = self.mask_values(nested, rect, depth + 1)?;
            for (o, c) in out.iter_mut().zip(n) {
                *o = ((*o as u32 * c as u32 + 127) / 255) as u8;
            }
        }
        Ok(out)
    }

    fn pop_layer(&mut self) {
        if self.stack.len() <= self.floor.max(1) {
            return;
        }
        match self.stack.pop() {
            Some(Entry::Real(mut layer)) => {
                // Still counted while its filter runs (the filter's memory
                // budget is what the other layers leave).
                let held = layer.data.len() * 2 + layer.clip.as_ref().map_or(0, Vec::len);
                self.real_layers -= 1;
                if let Some(filter) = layer.filter.take() {
                    self.apply_filter(&mut layer, &filter);
                }
                self.live_bytes -= held;
                let r = layer.rect;
                let bands = self.bands(r.h(), r.w(), 0);
                if let Some((dst, mods)) = target_and_modifiers(&mut self.stack) {
                    composite(dst, &mods, &layer, bands);
                }
                self.recycle(layer.data);
            }
            Some(Entry::Virtual(v)) => {
                self.live_bytes -= v.clip.as_ref().map_or(0, |(_, m)| m.len());
            }
            None => {}
        }
    }

    /// Builds a clip mask over `rect`: the union of all clip shapes,
    /// intersected with a nested clip if any.
    ///
    /// Work tracks each shape's own area, not the clip's: a shape is
    /// scanned only over its device bounds, and skipped outright when every
    /// row it touches is already fully covered (a run per row records the
    /// covered pixels). Without this a clip of many large shapes costs
    /// shapes × clip area.
    fn clip_mask(&mut self, clip: &ClipPath, rect: IRect, depth: usize) -> Vec<u8> {
        let mut acc = vec![0f32; rect.area()];
        // Per row, absolute `[x0, x1)` of a run whose coverage is exactly 1.
        let mut full = vec![(0usize, 0usize); rect.h()];
        let mut own_cache: Option<(Arc<ClipPath>, IRect, Vec<u8>)> = None;
        let cull = rect.to_rect().outset(1.0);
        for shape in &clip.shapes {
            if self.cancelled() {
                break;
            }
            if shape.clip.is_some() && depth >= MAX_CLIP_NESTING {
                continue;
            }
            // Device bounds (control polygon, grown by a pixel for
            // anti-aliasing), narrowed by the shape's own clip.
            let mut bounds = device_bounds(&shape.path, &shape.transform);
            if let Some(c) = &shape.clip {
                bounds = bounds.and_then(|b| b.intersection(&clip_bounds(c, depth + 1)?));
            }
            let Some(bounds) = bounds else { continue };
            // The skip test uses the exact pixel bounds (only pixels the
            // geometry touches get coverage); the scan keeps a margin for
            // rounding in flattening.
            let Some(sb) = IRect::from_rect(&bounds.outset(1.0), rect) else {
                continue;
            };
            if !self.charge_work(sb.area() as u64) {
                break;
            }
            let covered = IRect::from_rect(&bounds, rect).is_none_or(|tight| {
                full[tight.y0 - rect.y0..tight.y1 - rect.y0]
                    .iter()
                    .all(|&(a, b)| a <= tight.x0 && tight.x1 <= b)
            });
            if covered {
                continue;
            }
            let Some(polys) = shape.path.transform(&shape.transform).flatten_culled_limited(
                self.tol,
                Some(cull),
                flatten_budget(self.limits.max_path_edges),
            ) else {
                continue;
            };
            let Some(edge_work) = self.build_edges(polys.iter().map(|p| p.points.as_slice()), sb) else {
                continue;
            };
            drop(polys);
            if !self.charge_work(edge_work) {
                break;
            }
            // A shape with its own clip contributes only inside it. Children
            // usually share one clip, so the last mask is reused when it
            // covers this shape.
            let own: Option<(IRect, &[u8])> = match &shape.clip {
                None => None,
                Some(c) => {
                    let reuse = own_cache
                        .as_ref()
                        .is_some_and(|(k, r, _)| Arc::ptr_eq(k, c) && r.contains(sb));
                    if !reuse {
                        let edges = core::mem::take(&mut self.edges);
                        let m = self.clip_mask(c, sb, depth + 1);
                        self.edges = edges;
                        own_cache = Some((Arc::clone(c), sb, m));
                    }
                    own_cache.as_ref().map(|(_, r, m)| (*r, m.as_slice()))
                }
            };
            let edges = core::mem::take(&mut self.edges);
            let mut crossings = core::mem::take(&mut self.crossings);
            let mut rows = core::mem::take(&mut self.rows);
            let mut edges = edges;
            let _ = scan(
                &mut edges,
                &mut crossings,
                &mut rows,
                shape.rule,
                sb,
                self.cancel,
                |y, x0, row| {
                    let base = (y - rect.y0) * rect.w() + (x0 - rect.x0);
                    let Some(cells) = acc.get_mut(base..base + row.len()) else {
                        return;
                    };
                    match own {
                        None => cells.iter_mut().zip(row).for_each(|(m, &c)| union_cov(m, c)),
                        Some((kr, k)) => {
                            let kb = (y - kr.y0) * kr.w() + (x0 - kr.x0);
                            let Some(k) = k.get(kb..kb + row.len()) else { return };
                            cells
                                .iter_mut()
                                .zip(row)
                                .zip(k)
                                .for_each(|((m, &c), &k)| union_cov(m, c * k as f32 / 255.0));
                        }
                    }
                    if let Some(run) = full.get_mut(y - rect.y0) {
                        extend_full_run(run, cells, x0);
                    }
                },
            );
            self.edges = edges;
            self.crossings = crossings;
            self.rows = rows;
        }
        if let Some(nested) = &clip.clip {
            if depth < MAX_CLIP_NESTING {
                let n = self.clip_mask(nested, rect, depth + 1);
                for (a, b) in acc.iter_mut().zip(n) {
                    *a *= b as f32 / 255.0;
                }
            } else {
                acc.iter_mut().for_each(|v| *v = 0.0);
            }
        }
        acc.into_iter()
            .map(|v| (v.clamp_safe(0.0, 1.0) * 255.0 + 0.5) as u8)
            .collect()
    }
}

/// Coverage at or above which a clip pixel counts as fully covered. The
/// union of partial coverages only approaches 1 (and may stall just below
/// it in `f32`), so it snaps to exactly 1 here; the change is below a
/// sixteenth of an 8-bit step.
const FULL_COVERAGE: f32 = 1.0 - 1.0 / 4096.0;

/// Adds coverage `c` to `m` (union of independent coverages). Covered
/// pixels become exactly 1, so they are recognisable.
#[inline]
fn union_cov(m: &mut f32, c: f32) {
    if *m >= 1.0 {
        return;
    }
    let v = if c >= 1.0 { 1.0 } else { *m + c - *m * c };
    *m = if v >= FULL_COVERAGE { 1.0 } else { v };
}

/// Grows a row's fully covered run `[run.0, run.1)` with the covered runs
/// found in `cells` (absolute x of `cells[0]` is `x0`): a run touching the
/// current one is merged, a longer disjoint one replaces it.
fn extend_full_run(run: &mut (usize, usize), cells: &[f32], x0: usize) {
    let mut i = 0;
    while i < cells.len() {
        if cells[i] < 1.0 {
            i += 1;
            continue;
        }
        let s = i;
        while i < cells.len() && cells[i] >= 1.0 {
            i += 1;
        }
        let (a, b) = (x0 + s, x0 + i);
        if a <= run.1 && b >= run.0 && run.0 < run.1 {
            *run = (run.0.min(a), run.1.max(b));
        } else if b - a > run.1 - run.0 {
            *run = (a, b);
        }
    }
}

/// Work of scanning `n` edges spanning `rows` pixel rows in all, in
/// [`max_pixel_work`](RenderLimits::max_pixel_work) units: every edge is a
/// crossing on each sub-scanline it spans, kept in order by an insertion
/// sort while edges stay parallel (about one unit each, measured) and by a
/// full sort when they cross, whose cost per crossing grows with
/// `log2(n)`: about 4 units at 50 000 crossing edges. The weight follows
/// the crossing case, so a path of many tall edges can never cost more
/// time than it is charged.
fn edge_work(rows: u64, n: usize) -> u64 {
    let weight = u64::from(n.max(1).ilog2().div_ceil(4)).max(1);
    rows.saturating_mul(SUBSAMPLES as u64).saturating_mul(weight)
}

/// Scan-converts `edges` within `rect`, calling `emit(y, x0, coverage_row)`
/// for every row with coverage (`x0` is the absolute x of `row[0]`).
fn scan(
    edges: &mut [Edge],
    crossings: &mut Vec<u64>,
    bufs: &mut RowBufs,
    rule: FillRule,
    rect: IRect,
    cancel: Option<&AtomicBool>,
    emit: impl FnMut(usize, usize, &[f32]),
) -> Result<(), SvgError> {
    match ScanSetup::new(edges, rect) {
        Some(setup) => setup.rows(edges, crossings, bufs, rule, setup.y_start, setup.y_end, cancel, emit),
        None => Ok(()),
    }
}

/// Coverage accumulators of one scan, reused between fills.
#[derive(Default)]
struct RowBufs {
    direct: Vec<f32>,
    delta: Vec<f32>,
    row: Vec<f32>,
    /// Scratch for merging newly active crossings into the sorted list.
    merge: Vec<u64>,
}

impl RowBufs {
    fn bytes(&self) -> usize {
        (self.direct.capacity() + self.delta.capacity() + self.row.capacity()) * 4 + self.merge.capacity() * 8
    }
}

/// Per-fill scan state shared by every band of rows: the rows and columns
/// the edges can touch.
struct ScanSetup {
    /// `rect` narrowed to the edges' horizontal extent.
    rect: IRect,
    y_start: usize,
    y_end: usize,
}

impl ScanSetup {
    /// Puts `edges` in order of their top: edges then become active in
    /// index order, so same-x ties in the crossing order arrive sorted.
    fn new(edges: &mut [Edge], rect: IRect) -> Option<ScanSetup> {
        sort_by_top(edges);
        let (mut miny, mut maxy) = (f32::MAX, f32::MIN);
        for e in edges.iter() {
            miny = miny.min(e.y0);
            maxy = maxy.max(e.y1);
        }
        let y_start = (miny.floor().max(rect.y0 as f32) as usize).min(rect.y1);
        let y_end = (maxy.ceil().max(0.0) as usize).min(rect.y1);
        // Narrow the scan to the edges' horizontal extent: work per row is
        // then proportional to the shape's width, not the target's.
        let (mut minx, mut maxx) = (f32::MAX, f32::MIN);
        for e in edges.iter() {
            let x1 = e.x0 + (e.y1 - e.y0) * e.dxdy;
            minx = minx.min(e.x0.min(x1));
            maxx = maxx.max(e.x0.max(x1));
        }
        let x_lo = (minx.floor().max(rect.x0 as f32) as usize).min(rect.x1);
        let x_hi = ((maxx.ceil() + 1.0).max(0.0) as usize).clamp(x_lo, rect.x1);
        if x_lo >= x_hi || y_start >= y_end {
            return None;
        }
        Some(ScanSetup {
            rect: IRect {
                x0: x_lo,
                x1: x_hi,
                ..rect
            },
            y_start,
            y_end,
        })
    }

    /// Scans rows `[ys, ye)`. Each row's coverage depends only on the
    /// edges, never on the rows scanned before it (crossings are ordered
    /// by position, then activation rank), so bands of rows can be scanned
    /// independently and give the same pixels as one pass.
    #[expect(clippy::too_many_arguments, reason = "scan state passed by value for each band")]
    fn rows(
        &self,
        edges: &[Edge],
        crossings: &mut Vec<u64>,
        bufs: &mut RowBufs,
        rule: FillRule,
        ys: usize,
        ye: usize,
        cancel: Option<&AtomicBool>,
        mut emit: impl FnMut(usize, usize, &[f32]),
    ) -> Result<(), SvgError> {
        let rect = self.rect;
        let mw = rect.w();
        let RowBufs {
            direct,
            delta,
            row,
            merge,
        } = bufs;
        for (v, n) in [(&mut *direct, mw + 1), (&mut *delta, mw + 2), (&mut *row, mw)] {
            v.clear();
            v.resize(n, 0.0);
        }
        let w_sub = 1.0 / SUBSAMPLES as f32;
        let left = rect.x0 as f32;
        let right = mw as f32;
        // Active edges at the band's first sub-scanline.
        crossings.clear();
        let first_sy = ys as f32 + 0.5 * w_sub;
        // Crossings are `crossing_key(x, index)`: edges become active in
        // index order, so same-x ties arrive sorted.
        let edge = |c: u64| edges.get(c as u32 as usize);
        let mut next = edges.partition_point(|e| e.y0 <= first_sy);
        if ys > self.y_start {
            crossings.extend(
                edges[..next]
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.y1 > first_sy)
                    .map(|(rank, _)| rank as u64),
            );
        } else {
            next = 0;
        }
        let mut insertion_cooldown = 0usize;

        for py in ys..ye {
            if (py - ys).is_multiple_of(CANCEL_CHECK_ROWS) && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(SvgError::Cancelled);
            }
            let (mut lo, mut hi) = (mw, 0usize);
            for s in 0..SUBSAMPLES {
                let sy = py as f32 + (s as f32 + 0.5) * w_sub;
                // `crossings` holds (x, edge) for the active edges, kept sorted
                // across sub-scanlines: edge order changes little between
                // them, so an insertion sort repairs it in ~O(n).
                crossings.retain(|&c| edge(c).is_some_and(|e| e.y1 > sy));
                let kept = crossings.len();
                while let Some(e) = edges.get(next)
                    && e.y0 <= sy
                {
                    if e.y1 > sy {
                        crossings.push(next as u64);
                    }
                    next += 1;
                }
                if crossings.is_empty() {
                    continue;
                }
                for c in crossings.iter_mut() {
                    if let Some(ed) = edge(*c) {
                        *c = crossing_key(ed.x0 + (sy - ed.y0) * ed.dxdy, *c as u32);
                    }
                }
                // Crossings kept from the previous sub-scanline are nearly
                // sorted: an insertion sort repairs them, falling back to the
                // general sort for a while after heavy crossing. Newly active
                // edges (stroke outlines start many) are sorted on their own
                // and merged in, instead of re-sorting the whole list. Every
                // way gives the same order: the key (x, rank) is unique.
                let (old, new) = crossings.split_at_mut(kept);
                if insertion_cooldown == 0 {
                    if !sort_crossings(old) {
                        insertion_cooldown = 16;
                    }
                } else {
                    old.sort_unstable();
                    insertion_cooldown -= 1;
                }
                new.sort_unstable();
                merge_runs(crossings, kept, merge);
                let mut winding = 0i32;
                let mut span_start = 0f32;
                for &c in crossings.iter() {
                    let x = crossing_x(c);
                    let dir = edge(c).map_or(0, |e| e.dir);
                    let was_inside = inside(winding, rule);
                    winding = winding.saturating_add(dir);
                    let is_inside = inside(winding, rule);
                    if !was_inside && is_inside {
                        span_start = x;
                    } else if was_inside && !is_inside {
                        let a = (span_start - left).clamp_safe(0.0, right);
                        let b = (x - left).clamp_safe(0.0, right);
                        if b > a {
                            add_span(direct, delta, a, b, w_sub, mw);
                            lo = lo.min(a as usize);
                            hi = hi.max((b.ceil() as usize).min(mw));
                        }
                    }
                }
                // Edges right of the rect were dropped: a span still open here
                // extends to the right border.
                if inside(winding, rule) {
                    let a = (span_start - left).clamp_safe(0.0, right);
                    if right > a {
                        add_span(direct, delta, a, right, w_sub, mw);
                        lo = lo.min(a as usize);
                        hi = mw;
                    }
                }
            }
            if lo < hi {
                // Accumulators are zero outside [lo, hi + 1] (cleared below).
                let mut acc = 0.0f32;
                for x in lo..hi {
                    acc += delta[x];
                    row[x] = (direct[x] + acc).clamp_safe(0.0, 1.0);
                }
                emit(py, rect.x0 + lo, &row[lo..hi]);
                direct[lo..=hi.min(mw)].fill(0.0);
                delta[lo..=(hi + 1).min(mw + 1)].fill(0.0);
            }
        }
        Ok(())
    }
}

/// Sorts edges by their top. An index sort plus an in-place permutation:
/// moving 20-byte edges during the sort costs more than the indices.
fn sort_by_top(edges: &mut [Edge]) {
    let mut order: Vec<u32> = (0..edges.len() as u32).collect();
    order.sort_unstable_by(|&a, &b| edges[a as usize].y0.total_cmp(&edges[b as usize].y0));
    // Apply the permutation cycle by cycle, marking visited slots.
    const DONE: u32 = u32::MAX;
    for start in 0..order.len() {
        if order[start] == DONE {
            continue;
        }
        let first = edges[start];
        let mut j = start;
        loop {
            let k = order[j] as usize;
            order[j] = DONE;
            if k == start || k >= edges.len() {
                edges[j] = first;
                break;
            }
            edges[j] = edges[k];
            j = k;
        }
    }
}

/// A crossing packed into one integer whose order is (x by
/// [`f32::total_cmp`], then rank): sorting compares single integers.
#[inline]
fn crossing_key(x: f32, rank: u32) -> u64 {
    let b = x.to_bits();
    let ord = if b & 0x8000_0000 != 0 { !b } else { b | 0x8000_0000 };
    (u64::from(ord) << 32) | u64::from(rank)
}

/// The x of a [`crossing_key`].
#[inline]
fn crossing_x(c: u64) -> f32 {
    let ord = (c >> 32) as u32;
    f32::from_bits(if ord & 0x8000_0000 != 0 {
        ord & 0x7fff_ffff
    } else {
        !ord
    })
}

/// Sorts crossing keys: insertion sort (linear on the nearly sorted lists
/// consecutive sub-scanlines produce), falling back to an O(n log n) sort
/// once it has done more than a linear amount of work, so adversarial
/// inputs (many edges starting together) stay bounded.
/// Returns `false` if it had to fall back.
/// Merges the sorted runs `c[..mid]` and `c[mid..]` in O(n), using
/// `scratch` for the right run.
fn merge_runs(c: &mut [u64], mid: usize, scratch: &mut Vec<u64>) {
    let Some((&last_left, right)) = c.get(..mid).and_then(<[u64]>::last).zip(c.get(mid..)) else {
        return;
    };
    if right.first().is_none_or(|&first| last_left <= first) {
        return;
    }
    scratch.clear();
    scratch.extend_from_slice(right);
    let (mut i, mut w) = (mid, c.len());
    while let Some(&s) = scratch.last() {
        w -= 1;
        if i > 0 && c[i - 1] > s {
            c[w] = c[i - 1];
            i -= 1;
        } else {
            c[w] = s;
            scratch.pop();
        }
    }
}

fn sort_crossings(c: &mut [u64]) -> bool {
    let budget = c.len() * 8 + 64;
    let mut moves = 0usize;
    for i in 1..c.len() {
        let mut j = i;
        while j > 0 && c[j - 1] > c[j] {
            c.swap(j - 1, j);
            j -= 1;
            moves += 1;
            if moves > budget {
                c.sort_unstable();
                return false;
            }
        }
    }
    true
}

#[inline]
fn inside(winding: i32, rule: FillRule) -> bool {
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => winding & 1 != 0,
    }
}

/// Adds horizontal coverage `[a, b)` (local pixel coordinates, with
/// `0 <= a < b <= mw`) of weight `w`.
#[inline]
fn add_span(direct: &mut [f32], delta: &mut [f32], a: f32, b: f32, w: f32, mw: usize) {
    let ia = (a as usize).min(mw - 1);
    let ib = (b as usize).min(mw);
    if ib <= ia {
        direct[ia] += (b - a) * w;
        return;
    }
    direct[ia] += ((ia + 1) as f32 - a) * w;
    delta[ia + 1] += w;
    delta[ib] -= w;
    if ib < mw {
        direct[ib] += (b - ib as f32) * w;
    }
}

/// Bytes per pixel of a layer (premultiplied RGBA, 16 bits per channel).
const LAYER_BYTES_PER_PIXEL: usize = 8;

const U16_SCALE: f32 = 65535.0;

#[inline]
fn to_u16(v: f32) -> u16 {
    (v.clamp_safe(0.0, 1.0) * U16_SCALE + 0.5) as u16
}

/// Source-over blends a coverage row painted with `shader` into `layer`.
fn blend_row(
    layer: &mut Band<'_>,
    mods: &Modifiers<'_>,
    shader: &Shader,
    y: usize,
    x0: usize,
    row: &[f32],
    anti_alias: bool,
) {
    let r = layer.rect;
    if y < layer.y0 || y >= layer.y1 {
        return;
    }
    let line = (y - layer.y0) * r.w();
    if let Shader::Solid(src) = shader
        && mods.is_trivial()
        && x0 >= r.x0
        && x0 + row.len() <= r.x1
    {
        // Fast path: solid paint, no virtual-layer modifiers, row inside.
        let base = (line + x0 - r.x0) * 4;
        for (i, &cov) in row.iter().enumerate() {
            let cov = if anti_alias || cov <= 0.0 {
                cov
            } else {
                (cov >= 0.5) as u8 as f32
            };
            let sa = src[3] * cov;
            if sa <= 0.0 {
                continue;
            }
            let d = &mut layer.data[base + i * 4..base + i * 4 + 4];
            if sa >= 1.0 {
                d.copy_from_slice(&[to_u16(src[0]), to_u16(src[1]), to_u16(src[2]), u16::MAX]);
                continue;
            }
            let inv = 1.0 - sa;
            for k in 0..3 {
                d[k] = to_u16(src[k] * cov + d[k] as f32 / U16_SCALE * inv);
            }
            d[3] = to_u16(sa + d[3] as f32 / U16_SCALE * inv);
        }
        return;
    }
    // Linear gradients: `t` is affine in x, so step it along the row
    // instead of transforming every pixel.
    let linear_step = match shader {
        Shader::Linear {
            inv, p0, d, inv_len2, ..
        } => {
            let p = inv.apply(Point::new(x0 as f32 + 0.5, y as f32 + 0.5));
            let step = (inv.a * d.x as f64 + inv.b * d.y as f64) as f32 * inv_len2;
            Some(((p - *p0).dot(*d) * inv_len2, step))
        }
        _ => None,
    };
    for (i, &cov) in row.iter().enumerate() {
        let x = x0 + i;
        // Without anti-aliasing a pixel is in or out by its coverage.
        let cov = if anti_alias || cov <= 0.0 {
            cov
        } else {
            (cov >= 0.5) as u8 as f32
        };
        if cov <= 0.0 || x < r.x0 || x >= r.x1 {
            continue;
        }
        let c = cov * mods.at(x, y);
        if c <= 0.0 {
            continue;
        }
        let src = match (linear_step, shader) {
            (Some((t0, dt)), Shader::Linear { lut, spread, .. }) => {
                lut_lookup(lut, apply_spread(t0 + dt * i as f32, *spread))
            }
            _ => shader.shade(x as f32 + 0.5, y as f32 + 0.5),
        };
        let sa = src[3] * c;
        if sa <= 0.0 {
            continue;
        }
        let o = (line + x - r.x0) * 4;
        let d = &mut layer.data[o..o + 4];
        if sa >= 1.0 {
            // Opaque: no need to read the destination.
            d.copy_from_slice(&[to_u16(src[0] * c), to_u16(src[1] * c), to_u16(src[2] * c), u16::MAX]);
            continue;
        }
        let inv = 1.0 - sa;
        for k in 0..3 {
            d[k] = to_u16(src[k] * c + d[k] as f32 / U16_SCALE * inv);
        }
        d[3] = to_u16(sa + d[3] as f32 / U16_SCALE * inv);
    }
}

/// Composites `layer` into `dst` with the layer's opacity and clip, in
/// `bands` bands of rows.
fn composite(dst: &mut Layer, mods: &Modifiers<'_>, layer: &Layer, bands: usize) {
    let (r, d) = (layer.rect, dst.rect);
    let (ys, ye) = (r.y0.max(d.y0), r.y1.min(d.y1));
    let _ = par_bands(&mut dst.data, d, ys, ye, bands, |mut band| {
        composite_band(&mut band, mods, layer);
        Ok(())
    });
}

/// Composites the rows of `layer` that fall in `dst`'s band.
fn composite_band(dst: &mut Band<'_>, mods: &Modifiers<'_>, layer: &Layer) {
    let r = layer.rect;
    let (ys, ye) = (r.y0.max(dst.y0), r.y1.min(dst.y1));
    let dw = dst.rect.w();
    // Fast path: plain source-over of an unclipped layer inside `dst`.
    if layer.blend == BlendMode::Normal
        && layer.clip.is_none()
        && mods.is_trivial()
        && r.x0 >= dst.rect.x0
        && r.x1 <= dst.rect.x1
    {
        let f = layer.opacity;
        for y in ys..ye {
            let src = &layer.data[(y - r.y0) * r.w() * 4..(y - r.y0 + 1) * r.w() * 4];
            let o = ((y - dst.y0) * dw + (r.x0 - dst.rect.x0)) * 4;
            let dline = &mut dst.data[o..o + r.w() * 4];
            for (d, s) in dline.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                if s[3] == 0 {
                    continue;
                }
                let sa = s[3] as f32 / U16_SCALE * f;
                let inv = 1.0 - sa;
                for k in 0..3 {
                    d[k] = to_u16(s[k] as f32 / U16_SCALE * f + d[k] as f32 / U16_SCALE * inv);
                }
                d[3] = to_u16(sa + d[3] as f32 / U16_SCALE * inv);
            }
        }
        return;
    }
    for y in ys..ye {
        for x in r.x0..r.x1 {
            if x < dst.rect.x0 || x >= dst.rect.x1 {
                continue;
            }
            let li = (y - r.y0) * r.w() + (x - r.x0);
            let s = &layer.data[li * 4..li * 4 + 4];
            if s[3] == 0 {
                continue;
            }
            let mut f = layer.opacity * mods.at(x, y);
            if let Some(clip) = &layer.clip {
                f *= clip[li] as f32 / 255.0;
            }
            if f <= 0.0 {
                continue;
            }
            let sa = s[3] as f32 / U16_SCALE * f;
            let inv = 1.0 - sa;
            let o = ((y - dst.y0) * dw + (x - dst.rect.x0)) * 4;
            let d = &mut dst.data[o..o + 4];
            if layer.blend == BlendMode::Normal {
                for k in 0..3 {
                    d[k] = to_u16(s[k] as f32 / U16_SCALE * f + d[k] as f32 / U16_SCALE * inv);
                }
                d[3] = to_u16(sa + d[3] as f32 / U16_SCALE * inv);
            } else {
                let src = [0, 1, 2].map(|k| s[k] as f32 / U16_SCALE * f);
                let dstp = [0, 1, 2].map(|k| d[k] as f32 / U16_SCALE);
                let da = d[3] as f32 / U16_SCALE;
                let out = blend_pixel(layer.blend, src, sa, dstp, da);
                for k in 0..3 {
                    d[k] = to_u16(out[k]);
                }
                d[3] = to_u16(blend_alpha(layer.blend, sa, da));
            }
        }
    }
}

/// Blends premultiplied source `s` (alpha `sa`) onto premultiplied
/// backdrop `b` (alpha `ba`) with a CSS blend mode; returns premultiplied
/// color: `cs·as·(1−ab) + cb·ab·(1−as) + as·ab·B(cb, cs)`.
pub(crate) fn blend_premul(mode: BlendMode, s: [f32; 3], sa: f32, b: [f32; 3], ba: f32) -> [f32; 3] {
    blend_pixel(mode, s, sa, b, ba)
}

/// Result alpha of blending alpha `sa` onto `ba`: source-over, except
/// `plus-lighter`, which adds.
pub(crate) fn blend_alpha(mode: BlendMode, sa: f32, ba: f32) -> f32 {
    if mode == BlendMode::PlusLighter {
        (sa + ba).min(1.0)
    } else {
        sa + ba - sa * ba
    }
}

fn blend_pixel(mode: BlendMode, s: [f32; 3], sa: f32, b: [f32; 3], ba: f32) -> [f32; 3] {
    if mode == BlendMode::PlusLighter {
        // A compositing operator on premultiplied values, not a blend
        // function of unpremultiplied colors.
        return [0, 1, 2].map(|k| (s[k] + b[k]).min(1.0));
    }
    let un = |c: [f32; 3], a: f32| {
        if a > 0.0 {
            c.map(|v| (v / a).clamp_safe(0.0, 1.0))
        } else {
            [0.0; 3]
        }
    };
    let (cs, cb) = (un(s, sa), un(b, ba));
    let mixed = blend_colors(mode, cb, cs);
    [0, 1, 2].map(|k| s[k] * (1.0 - ba) + b[k] * (1.0 - sa) + sa * ba * mixed[k])
}

fn blend_colors(mode: BlendMode, cb: [f32; 3], cs: [f32; 3]) -> [f32; 3] {
    let sep = |f: fn(f32, f32) -> f32| [f(cb[0], cs[0]), f(cb[1], cs[1]), f(cb[2], cs[2])];
    fn hard_light(b: f32, s: f32) -> f32 {
        if s <= 0.5 {
            b * 2.0 * s
        } else {
            let s2 = 2.0 * s - 1.0;
            b + s2 - b * s2
        }
    }
    match mode {
        BlendMode::Normal => cs,
        BlendMode::Multiply => sep(|b, s| b * s),
        BlendMode::Screen => sep(|b, s| b + s - b * s),
        BlendMode::Overlay => sep(|b, s| hard_light(s, b)),
        BlendMode::Darken => sep(f32::min),
        BlendMode::Lighten => sep(f32::max),
        BlendMode::ColorDodge => sep(|b, s| {
            if b <= 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }),
        BlendMode::ColorBurn => sep(|b, s| {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }),
        BlendMode::HardLight => sep(hard_light),
        BlendMode::SoftLight => sep(|b, s| {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 {
                    ((16.0 * b - 12.0) * b + 4.0) * b
                } else {
                    b.sqrt()
                };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }),
        BlendMode::Difference => sep(|b, s| (b - s).abs()),
        BlendMode::Exclusion => sep(|b, s| b + s - 2.0 * b * s),
        BlendMode::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        BlendMode::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        BlendMode::Color => set_lum(cs, lum(cb)),
        BlendMode::Luminosity => set_lum(cb, lum(cs)),
        // Handled in `blend_pixel` (premultiplied sum).
        BlendMode::PlusLighter => cs,
    }
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn clip_color(c: [f32; 3]) -> [f32; 3] {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    let mut out = c;
    if n < 0.0 && l - n > 1e-9 {
        out = out.map(|v| l + (v - l) * l / (l - n));
    }
    if x > 1.0 && x - l > 1e-9 {
        out = out.map(|v| l + (v - l) * (1.0 - l) / (x - l));
    }
    out
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    clip_color(c.map(|v| v + d))
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let (mx, mn) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
    if mx - mn <= 1e-9 {
        return [0.0; 3];
    }
    c.map(|v| (v - mn) * s / (mx - mn))
}

fn premul(c: Color) -> [f32; 4] {
    let a = c.a as f32 / 255.0;
    [
        c.r as f32 / 255.0 * a,
        c.g as f32 / 255.0 * a,
        c.b as f32 / 255.0 * a,
        a,
    ]
}

const LUT_SIZE: usize = 256;

enum Shader {
    Solid([f32; 4]),
    Linear {
        inv: Transform,
        p0: Point,
        d: Point,
        inv_len2: f32,
        lut: Arc<[[f32; 4]]>,
        spread: SpreadMethod,
    },
    Radial {
        inv: Transform,
        c: Point,
        r: f32,
        f: Point,
        fr: f32,
        lut: Arc<[[f32; 4]]>,
        spread: SpreadMethod,
    },
    Image {
        /// Device → image pixel space.
        inv: Transform,
        image: Arc<Pixmap>,
        smooth: bool,
    },
    Pattern {
        /// Device → pattern space.
        inv: Transform,
        tile: Rect,
        tile_px: Arc<TilePixels>,
    },
}

/// The pixel rectangle of an image command, in image space.
fn image_rect(i: &ImageCommand) -> Rect {
    Rect::from_xywh(0.0, 0.0, i.image.width() as f32, i.image.height() as f32)
}

/// Premultiplied `f32` color of an image pixel (clamped to the edge).
fn image_texel(img: &Pixmap, x: i64, y: i64) -> [f32; 4] {
    let (w, h) = (img.width() as i64, img.height() as i64);
    if w == 0 || h == 0 {
        // Callers skip empty images today; `Pixmap::from_rgba` allows them,
        // so keep the clamp below from ever seeing `min > max`.
        return [0.0; 4];
    }
    let (x, y) = (x.clamp(0, w - 1) as usize, y.clamp(0, h - 1) as usize);
    let o = (y * w as usize + x) * 4;
    let p = &img.data()[o..o + 4];
    let a = p[3] as f32 / 255.0;
    [
        p[0] as f32 / 255.0 * a,
        p[1] as f32 / 255.0 * a,
        p[2] as f32 / 255.0 * a,
        a,
    ]
}

/// A rendered pattern tile: premultiplied `f32` RGBA, `w × h` pixels.
struct TilePixels {
    w: usize,
    h: usize,
    data: Vec<[f32; 4]>,
}

impl TilePixels {
    /// Bilinear sample with wrap-around at tile-local pixel position (u, v).
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let (w, h) = (self.w as f32, self.h as f32);
        let u = (u - 0.5).rem_euclid(w);
        let v = (v - 0.5).rem_euclid(h);
        let (x0, y0) = ((u as usize).min(self.w - 1), (v as usize).min(self.h - 1));
        let (x1, y1) = ((x0 + 1) % self.w, (y0 + 1) % self.h);
        let (fx, fy) = (u - x0 as f32, v - y0 as f32);
        let p = |x: usize, y: usize| self.data[y * self.w + x];
        let (a, b, c, d) = (p(x0, y0), p(x1, y0), p(x0, y1), p(x1, y1));
        let mut out = [0.0; 4];
        for k in 0..4 {
            let top = a[k] + (b[k] - a[k]) * fx;
            let bot = c[k] + (d[k] - c[k]) * fx;
            out[k] = top + (bot - top) * fy;
        }
        out
    }
}

/// Maximum pattern tile size in pixels (per axis and in total).
const MAX_TILE_DIM: usize = 2048;
const MAX_TILE_PIXELS: usize = 1 << 20;
/// Maximum number of cached pattern tiles.
const MAX_CACHED_TILES: usize = 64;
/// Bytes per cached pattern tile pixel (premultiplied `f32` RGBA).
const TILE_BYTES_PER_PIXEL: usize = size_of::<[f32; 4]>();

/// Returns `commands` with `extra` prepended to every user→device transform
/// (draws, clip shapes, mask regions and mask content, recursively).
///
/// The copy is depth-bounded, so a hand-built scene nested arbitrarily deep
/// cannot overflow the stack: content the rasterizer would never render
/// (masks and `feImage` content past [`MAX_SUBRENDER_NESTING`] sub-renders,
/// nested masks past the same depth, clips past [`MAX_CLIP_NESTING`]) is
/// replaced by an empty mask, image or clip, which renders exactly as the
/// dropped content did: fully masked, transparent or fully clipped. Clips
/// shared through an [`Arc`] stay shared in the copy.
pub(crate) fn prefix_transform(commands: &[SceneCommand], extra: &Transform) -> Vec<SceneCommand> {
    Prefix::new(*extra).commands(commands, 0)
}

/// State of one [`prefix_transform`] copy.
struct Prefix {
    extra: Transform,
    /// Copies of shared clips, by source address and clip depth (the
    /// sources outlive the copy, so an address cannot be reused).
    shared: HashMap<(usize, usize), Arc<ClipPath>>,
}

impl Prefix {
    fn new(extra: Transform) -> Prefix {
        Prefix {
            extra,
            shared: HashMap::new(),
        }
    }

    /// Copies `commands`, run `sub` sub-renders below the copy's root.
    fn commands(&mut self, commands: &[SceneCommand], sub: usize) -> Vec<SceneCommand> {
        let e = self.extra;
        commands
            .iter()
            .map(|c| match c {
                SceneCommand::Fill(f) => SceneCommand::Fill(FillCommand {
                    transform: e * f.transform,
                    ..f.clone()
                }),
                SceneCommand::Stroke(s) => SceneCommand::Stroke(StrokeCommand {
                    transform: e * s.transform,
                    ..s.clone()
                }),
                SceneCommand::Image(i) => SceneCommand::Image(ImageCommand {
                    transform: e * i.transform,
                    ..i.clone()
                }),
                SceneCommand::PushLayer(l) => SceneCommand::PushLayer(self.layer(l, sub)),
                other => other.clone(),
            })
            .collect()
    }

    /// Copies a layer, field by field: cloning it whole would copy its
    /// mask (however deep) only to replace it.
    fn layer(&mut self, l: &LayerCommand, sub: usize) -> LayerCommand {
        LayerCommand {
            opacity: l.opacity,
            clip: l.clip.as_ref().map(|c| self.clip(c, 0)),
            mask: l.mask.as_ref().map(|m| Box::new(self.mask(m, sub, 0))),
            blend: l.blend,
            filter: l.filter.as_ref().map(|f| Box::new(self.filter(f, sub))),
        }
    }

    /// Copies a filter whose layer runs `sub` sub-renders deep.
    fn filter(&mut self, f: &crate::filter::Filter, sub: usize) -> crate::filter::Filter {
        use crate::filter::{FilterKind, FilterPrimitive};
        crate::filter::Filter {
            region: f.region,
            transform: self.extra * f.transform,
            primitives: f
                .primitives
                .iter()
                .map(|p| FilterPrimitive {
                    kind: match &p.kind {
                        FilterKind::Image { commands } => FilterKind::Image {
                            commands: if sub < MAX_SUBRENDER_NESTING {
                                self.commands(commands, sub + 1)
                            } else {
                                Vec::new()
                            },
                        },
                        other => other.clone(),
                    },
                    subregion: p.subregion,
                    linear_rgb: p.linear_rgb,
                })
                .collect(),
        }
    }

    /// Copies a clip at clip nesting `depth` (see [`Renderer::clip_mask`]).
    fn clip(&mut self, c: &ClipPath, depth: usize) -> ClipPath {
        ClipPath {
            shapes: c.shapes.iter().map(|s| self.shape(s, depth)).collect(),
            clip: c.clip.as_ref().map(|n| {
                Box::new(if depth < MAX_CLIP_NESTING {
                    self.clip(n, depth + 1)
                } else {
                    // Past the limit a nested clip hides everything.
                    ClipPath::default()
                })
            }),
        }
    }

    /// Copies a clip shape whose clip has nesting `depth`.
    fn shape(&mut self, s: &ClipShape, depth: usize) -> ClipShape {
        let clip = s.clip.as_ref().map(|n| {
            if depth >= MAX_CLIP_NESTING {
                // Past the limit the shape is skipped: an empty own clip
                // keeps it contributing nothing.
                return Arc::new(ClipPath::default());
            }
            let key = (Arc::as_ptr(n) as usize, depth);
            if let Some(done) = self.shared.get(&key) {
                return Arc::clone(done);
            }
            let copy = Arc::new(self.clip(n, depth + 1));
            self.shared.insert(key, Arc::clone(&copy));
            copy
        });
        ClipShape {
            transform: self.extra * s.transform,
            clip,
            ..s.clone()
        }
    }

    /// Copies a mask whose content runs `sub` sub-renders deep, `chain`
    /// links down a chain of nested masks (see [`Renderer::mask_values`]).
    fn mask(&mut self, m: &Mask, sub: usize, chain: usize) -> Mask {
        if sub >= MAX_SUBRENDER_NESTING || chain >= MAX_SUBRENDER_NESTING {
            // Never rendered: fully masked, like the empty mask.
            return Mask {
                kind: m.kind,
                region: None,
                commands: Vec::new(),
                mask: None,
                linear_rgb: m.linear_rgb,
            };
        }
        Mask {
            kind: m.kind,
            region: m.region.as_ref().map(|r| self.shape(r, 0)),
            commands: self.commands(&m.commands, sub + 1),
            mask: m.mask.as_ref().map(|n| Box::new(self.mask(n, sub, chain + 1))),
            linear_rgb: m.linear_rgb,
        }
    }
}

/// Builds the gradient lookup table in a single merge walk over the stops
/// (O(stops + LUT_SIZE)).
fn build_lut(stops: &[GradientStop], linear_rgb: bool) -> Vec<[f32; 4]> {
    let Some((first, last)) = stops.first().zip(stops.last()) else {
        return vec![[0.0; 4]; LUT_SIZE];
    };
    let mut j = 0usize;
    Vec::from_fn(LUT_SIZE, |i| {
        let t = i as f32 / (LUT_SIZE - 1) as f32;
        if t <= first.offset {
            return premul(first.color);
        }
        if t >= last.offset {
            return premul(last.color);
        }
        while j + 2 < stops.len() && stops[j + 1].offset < t {
            j += 1;
        }
        let (s0, s1) = (stops[j], stops[(j + 1).min(stops.len() - 1)]);
        let span = s1.offset - s0.offset;
        let k = if span > 1e-6 {
            ((t - s0.offset) / span).clamp_safe(0.0, 1.0)
        } else {
            1.0
        };
        // SVG gradients interpolate unpremultiplied color (as resvg and
        // the major browsers do), then premultiply: a transparent white
        // stop fading into blue tints the middle of the ramp.
        // With linearRGB the color channels are mixed in linear light.
        let (a, b) = (s0.color, s1.color);
        let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k) / 255.0;
        let alpha = mix(a.a, b.a);
        let channel = |x: u8, y: u8| {
            if linear_rgb {
                let (x, y) = (srgb_to_linear(x as f32 / 255.0), srgb_to_linear(y as f32 / 255.0));
                linear_to_srgb(x + (y - x) * k)
            } else {
                mix(x, y)
            }
        };
        [
            channel(a.r, b.r) * alpha,
            channel(a.g, b.g) * alpha,
            channel(a.b, b.b) * alpha,
            alpha,
        ]
    })
}

fn apply_spread(t: f32, spread: SpreadMethod) -> f32 {
    match spread {
        SpreadMethod::Pad => t.clamp_safe(0.0, 1.0),
        SpreadMethod::Repeat => t - t.floor(),
        SpreadMethod::Reflect => {
            let m = t.rem_euclid(2.0);
            if m > 1.0 { 2.0 - m } else { m }
        }
    }
}

fn lut_lookup(lut: &[[f32; 4]], t: f32) -> [f32; 4] {
    let t = if t.is_finite() { t } else { 0.0 };
    let i = (t.clamp_safe(0.0, 1.0) * (LUT_SIZE - 1) as f32 + 0.5) as usize;
    lut[i.min(LUT_SIZE - 1)]
}

impl Shader {
    fn new(paint: &Paint, object: &Transform, cache: &mut LutCache) -> Option<Shader> {
        match paint {
            Paint::Solid(c) => Some(Shader::Solid(premul(*c))),
            Paint::LinearGradient(g) => {
                if g.stops.is_empty() {
                    return None;
                }
                let last = scale4(premul(g.stops[g.stops.len() - 1].color), g.opacity);
                let p0 = Point::new(g.x1, g.y1);
                let d = Point::new(g.x2 - g.x1, g.y2 - g.y1);
                let len2 = d.dot(d);
                if g.stops.len() == 1 || len2 <= 1e-12 {
                    return Some(Shader::Solid(last));
                }
                let inv = (*object * g.transform).invert()?;
                Some(Shader::Linear {
                    inv,
                    p0,
                    d,
                    inv_len2: 1.0 / len2,
                    lut: cache.get(&g.stops, g.opacity, g.linear_rgb),
                    spread: g.spread,
                })
            }
            Paint::Pattern(_) => None,
            Paint::RadialGradient(g) => {
                if g.stops.is_empty() {
                    return None;
                }
                let last = scale4(premul(g.stops[g.stops.len() - 1].color), g.opacity);
                // A NaN radius (from a hand-built scene) would make the
                // clamp below panic.
                if g.stops.len() == 1 || g.r.is_nan() || g.r <= 1e-9 {
                    return Some(Shader::Solid(last));
                }
                let inv = (*object * g.transform).invert()?;
                let c = Point::new(g.cx, g.cy);
                let f = Point::new(g.fx, g.fy);
                if !(f.is_finite() && c.is_finite() && g.r.is_finite()) {
                    return None;
                }
                // SVG 2 two-point conical gradient: the focal circle may be
                // larger than the end circle or lie outside it (a cone; the
                // rest stays transparent). NaN and infinite radii become 0.
                let fr = if g.fr > 0.0 && g.fr.is_finite() { g.fr } else { 0.0 };
                Some(Shader::Radial {
                    inv,
                    c,
                    r: g.r,
                    f,
                    fr,
                    lut: cache.get(&g.stops, g.opacity, g.linear_rgb),
                    spread: g.spread,
                })
            }
        }
    }

    #[inline]
    fn shade(&self, x: f32, y: f32) -> [f32; 4] {
        match self {
            Shader::Solid(c) => *c,
            Shader::Linear {
                inv,
                p0,
                d,
                inv_len2,
                lut,
                spread,
            } => {
                let p = inv.apply(Point::new(x, y));
                let t = (p - *p0).dot(*d) * inv_len2;
                lut_lookup(lut, apply_spread(t, *spread))
            }
            Shader::Image { inv, image, smooth } => {
                let p = inv.apply(Point::new(x, y));
                if !p.is_finite() || image.width() == 0 || image.height() == 0 {
                    return [0.0; 4];
                }
                if !*smooth {
                    return image_texel(image, p.x.floor() as i64, p.y.floor() as i64);
                }
                let (u, v) = (p.x - 0.5, p.y - 0.5);
                let (x0, y0) = (u.floor(), v.floor());
                let (fx, fy) = (u - x0, v - y0);
                // The casts saturate at huge coordinates; so must the neighbours.
                let (x0, y0) = (x0 as i64, y0 as i64);
                let (x1, y1) = (x0.saturating_add(1), y0.saturating_add(1));
                let (a, b) = (image_texel(image, x0, y0), image_texel(image, x1, y0));
                let (c, d) = (image_texel(image, x0, y1), image_texel(image, x1, y1));
                [0, 1, 2, 3].map(|k| {
                    let top = a[k] + (b[k] - a[k]) * fx;
                    let bot = c[k] + (d[k] - c[k]) * fx;
                    top + (bot - top) * fy
                })
            }
            Shader::Pattern { inv, tile, tile_px } => {
                let p = inv.apply(Point::new(x, y));
                let u = (p.x - tile.x0) / tile.width() * tile_px.w as f32;
                let v = (p.y - tile.y0) / tile.height() * tile_px.h as f32;
                if !(u.is_finite() && v.is_finite()) {
                    return [0.0; 4];
                }
                tile_px.sample(u, v)
            }
            Shader::Radial {
                inv,
                c,
                r,
                f,
                fr,
                lut,
                spread,
            } => {
                let p = inv.apply(Point::new(x, y));
                // Two-point conical: find the largest t with |p - c(t)| = r(t)
                // where c(t) = f + t (c - f) and r(t) = fr + t (r - fr).
                let cd = *c - *f;
                let pd = p - *f;
                let dr = r - fr;
                let a = cd.dot(cd) - dr * dr;
                let b = pd.dot(cd) + fr * dr;
                let cc = pd.dot(pd) - fr * fr;
                let t = if a.abs() < 1e-9 {
                    if b.abs() < 1e-12 {
                        // Concentric circles of equal radius: the inside
                        // is before the start, the outside past the end.
                        if dr.abs() < 1e-9 && cd.dot(cd) < 1e-12 {
                            if pd.dot(pd) <= fr * fr { f32::MIN } else { f32::MAX }
                        } else {
                            return [0.0; 4];
                        }
                    } else {
                        cc / (2.0 * b)
                    }
                } else {
                    let disc = b * b - a * cc;
                    if disc < 0.0 {
                        return [0.0; 4];
                    }
                    let sq = disc.sqrt();
                    let t1 = (b + sq) / a;
                    let t2 = (b - sq) / a;
                    let (hi, lo) = (t1.max(t2), t1.min(t2));
                    if fr + hi * dr >= 0.0 { hi } else { lo }
                };
                // Only circles of non-negative radius are drawn.
                if !(fr + t * dr >= 0.0 || t == f32::MIN) {
                    return [0.0; 4];
                }
                lut_lookup(lut, apply_spread(t, *spread))
            }
        }
    }
}

/// Minimal PNG encoder using stored (uncompressed) deflate blocks.
mod png {
    fn crc_table() -> [u32; 256] {
        let mut t = [0u32; 256];
        for (n, slot) in t.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *slot = c;
        }
        t
    }

    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8], table: &[u32; 256]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc = 0xFFFF_FFFFu32;
        for &b in &out[start..] {
            crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
        }
        out.extend_from_slice(&(crc ^ 0xFFFF_FFFF).to_be_bytes());
    }

    pub(super) fn encode(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
        let table = crc_table();
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr, &table);

        let stride = width as usize * 4;
        let mut raw = Vec::with_capacity((stride + 1) * height as usize);
        for row in rgba.chunks_exact(stride.max(1)).take(height as usize) {
            raw.push(0);
            raw.extend_from_slice(row);
        }
        let mut z = vec![0x78, 0x01];
        let mut blocks = raw.chunks(65535).peekable();
        if blocks.peek().is_none() {
            z.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
        }
        while let Some(block) = blocks.next() {
            let last = blocks.peek().is_none();
            z.push(last as u8);
            let len = block.len() as u16;
            z.extend_from_slice(&len.to_le_bytes());
            z.extend_from_slice(&(!len).to_le_bytes());
            z.extend_from_slice(block);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in &raw {
            a = (a + byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());
        chunk(&mut out, b"IDAT", &z, &table);
        chunk(&mut out, b"IEND", &[], &table);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_runs_equals_a_full_sort() {
        let mut scratch = Vec::new();
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % 50
        };
        for n in 0..40usize {
            for mid in 0..=n {
                let mut v: Vec<u64> = (0..n).map(|_| next()).collect();
                v[..mid].sort_unstable();
                v[mid..].sort_unstable();
                let mut expected = v.clone();
                expected.sort_unstable();
                merge_runs(&mut v, mid, &mut scratch);
                assert_eq!(v, expected, "n={n} mid={mid}");
            }
        }
    }

    fn square(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<Point> {
        vec![
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ]
    }

    /// Rasterizes polygons into a dense coverage grid for inspection.
    fn coverage(polys: &[Vec<Point>], rule: FillRule, w: usize, h: usize) -> Vec<f32> {
        let mut r = Renderer::new(&RasterOptions::default(), Scratch::default());
        let rect = IRect {
            x0: 0,
            y0: 0,
            x1: w,
            y1: h,
        };
        let mut out = vec![0f32; w * h];
        if r.build_edges(polys.iter().map(Vec::as_slice), rect).is_some() {
            let mut edges = r.edges.clone();
            scan(
                &mut edges,
                &mut r.crossings,
                &mut r.rows,
                rule,
                rect,
                None,
                |y, x0, row| {
                    out[y * w + x0..y * w + x0 + row.len()].copy_from_slice(row);
                },
            )
            .unwrap();
        }
        out
    }

    #[test]
    fn exact_pixel_coverage() {
        let m = coverage(&[square(1.0, 1.0, 3.0, 3.0)], FillRule::NonZero, 4, 4);
        assert!((m[4 + 1] - 1.0).abs() < 1e-5);
        assert!((m[2 * 4 + 2] - 1.0).abs() < 1e-5);
        assert!(m[4 + 3].abs() < 1e-5);
    }

    #[test]
    fn half_pixel_coverage() {
        let m = coverage(&[square(0.5, 0.0, 2.0, 1.0)], FillRule::NonZero, 4, 1);
        assert!((m[0] - 0.5).abs() < 1e-5);
        assert!((m[1] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn evenodd_hole() {
        let polys = [square(0.0, 0.0, 6.0, 6.0), square(2.0, 2.0, 4.0, 4.0)];
        let nz = coverage(&polys, FillRule::NonZero, 6, 6);
        let eo = coverage(&polys, FillRule::EvenOdd, 6, 6);
        assert!((nz[3 * 6 + 3] - 1.0).abs() < 1e-5);
        assert!(eo[3 * 6 + 3].abs() < 1e-5);
    }

    #[test]
    fn edges_left_of_rect_keep_winding() {
        // A shape extending far to the left: its left edge is collapsed
        // onto the rect border but interior pixels stay fully covered.
        let m = coverage(&[square(-1e6, 0.0, 2.0, 2.0)], FillRule::NonZero, 4, 2);
        assert!((m[0] - 1.0).abs() < 1e-5 && (m[1] - 1.0).abs() < 1e-5);
        assert!(m[2].abs() < 1e-5);
    }

    #[test]
    fn offscreen_and_non_finite_input() {
        assert!(
            coverage(&[square(-10.0, -10.0, -5.0, -5.0)], FillRule::NonZero, 4, 4)
                .iter()
                .all(|v| *v == 0.0)
        );
        let _ = coverage(&[square(f32::NAN, 0.0, f32::INFINITY, 1.0)], FillRule::NonZero, 4, 4);
    }

    #[test]
    fn png_signature() {
        let pm = Pixmap::new(3, 2).unwrap();
        let png = pm.encode_png();
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn jobs_complete_when_threads_cannot_start() {
        use std::sync::atomic::AtomicUsize;
        for spawn in [false, true] {
            let done = AtomicUsize::new(0);
            let jobs: Vec<usize> = (0..9).collect();
            let r = run_jobs_with(
                jobs,
                |i| {
                    done.fetch_add(1, Ordering::Relaxed);
                    if i == 4 || i == 7 {
                        Err(SvgError::Cancelled)
                    } else {
                        Ok(())
                    }
                },
                spawn,
            );
            // Every job runs exactly once, and the error is reported.
            assert_eq!(done.load(Ordering::Relaxed), 9);
            assert_eq!(r, Err(SvgError::Cancelled));
        }
        assert_eq!(run_jobs_with(vec![1, 2, 3], |_| Ok(()), false), Ok(()));
    }

    #[test]
    fn pixmap_limits() {
        assert!(Pixmap::new(0, 10).is_none());
        assert!(Pixmap::new(100_000, 100_000).is_none());
    }
}

/// Regression tests for rasterizer resource bounds (see also
/// `tests/raster_budgets.rs`).
#[cfg(test)]
mod budget_regressions {
    use super::*;
    use crate::PatternPaint;

    /// `n` fills of one pixel each, every one painted with its own
    /// 1024 × 1024 pattern tile (16 MiB of cached pixels per tile).
    fn tile_flood(n: usize) -> Vec<SceneCommand> {
        (0..n)
            .map(|i| {
                let dot = square(i as f32, 0.0, i as f32 + 1.0, 1.0);
                let tile = PatternPaint::new(
                    Rect::from_xywh(0.0, 0.0, 1024.0, 1024.0),
                    Transform::IDENTITY,
                    vec![fill(&dot, Color::rgb(255, 0, 0))],
                );
                SceneCommand::Fill(FillCommand::new(
                    square(0.0, 0.0, 64.0, 64.0),
                    Transform::IDENTITY,
                    Paint::from(tile),
                    FillRule::NonZero,
                ))
            })
            .collect()
    }

    /// Cached pattern tiles were not counted against `max_layer_bytes`:
    /// 64 distinct tiles held 1 GiB whatever the budget. They now count,
    /// and a tile that does not fit is rendered at a lower resolution.
    #[test]
    fn pattern_tiles_count_against_the_layer_budget() {
        let budget = 8 << 20;
        let limits = RenderLimits::default().max_layer_bytes(budget);
        let mut r = Renderer::new(&RasterOptions::default().limits(limits), Scratch::default());
        let rect = IRect {
            x0: 0,
            y0: 0,
            x1: 64,
            y1: 64,
        };
        let layer = r.render_isolated(&tile_flood(64), rect, rect).unwrap().unwrap();
        let cached: usize = r.tiles.values().map(|t| t.w * t.h * TILE_BYTES_PER_PIXEL).sum();
        assert_eq!(cached, r.tile_bytes);
        assert!(cached > 0 && cached <= budget, "{cached} bytes of tiles");
        assert_eq!(r.live_bytes, r.tile_bytes);
        // The last tile's dot (at x = 63) is still drawn, at reduced resolution.
        assert!(layer.data.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        r.evict_tiles();
        assert_eq!((r.live_bytes, r.tile_bytes), (0, 0));
    }

    fn square(x0: f32, y0: f32, x1: f32, y1: f32) -> Arc<Path> {
        Arc::new(Path::rect(x0, y0, x1 - x0, y1 - y0, 0.0, 0.0))
    }

    fn fill(path: &Arc<Path>, c: Color) -> SceneCommand {
        SceneCommand::Fill(FillCommand::new(
            Arc::clone(path),
            Transform::IDENTITY,
            Paint::Solid(c),
            FillRule::NonZero,
        ))
    }

    /// A layer masked `depth` masks deep (through mask content), each
    /// mask also chained to a nested mask `depth` long.
    fn masked(depth: usize, path: &Arc<Path>) -> LayerCommand {
        let leaf = || Mask::new(MaskKind::Alpha, vec![fill(path, Color::WHITE)]);
        let chain = |n: usize| {
            let mut m = leaf();
            for _ in 0..n {
                let mut outer = leaf();
                outer.mask = Some(Box::new(m));
                m = outer;
            }
            m
        };
        let mut m = chain(depth.min(12));
        for _ in 0..depth {
            let mut l = LayerCommand::new(1.0);
            l.mask = Some(Box::new(m));
            m = Mask::new(
                MaskKind::Alpha,
                vec![
                    SceneCommand::PushLayer(l),
                    fill(path, Color::WHITE),
                    SceneCommand::PopLayer,
                ],
            );
            m.mask = Some(Box::new(chain(depth.min(12))));
        }
        let mut l = LayerCommand::new(1.0);
        l.mask = Some(Box::new(m));
        l
    }

    /// A layer clipped by a clip chain and a shape-clip chain `depth` deep.
    fn clipped(depth: usize, path: &Arc<Path>) -> LayerCommand {
        let shape = || ClipShape::new(Arc::clone(path), Transform::IDENTITY, FillRule::NonZero);
        let mut c = ClipPath::new(vec![shape()]);
        for _ in 0..depth {
            let mut s = shape();
            s.clip = Some(Arc::new(c.clone()));
            c = ClipPath::new(vec![s, shape()]);
            c.clip = Some(Box::new(ClipPath::new(vec![shape()])));
        }
        let mut l = LayerCommand::new(1.0);
        l.clip = Some(c);
        l
    }

    /// The depth of the deepest mask reached through layers in mask content.
    fn mask_depth(commands: &[SceneCommand]) -> usize {
        let mut depth = 0;
        let mut next = commands.iter().find_map(|c| match c {
            SceneCommand::PushLayer(l) => l.mask.as_deref(),
            _ => None,
        });
        while let Some(m) = next {
            depth += 1;
            next = m.commands.iter().find_map(|c| match c {
                SceneCommand::PushLayer(l) => l.mask.as_deref(),
                _ => None,
            });
        }
        depth
    }

    /// The filter-space buffer always fits its cap (the rounded
    /// reduced-resolution buffer used to land just over it, and the element
    /// vanished), covers the visible area, and keeps full resolution when
    /// the visible area fits.
    #[test]
    fn filter_space_buf_fits_and_covers() {
        let rect = |x0: f32, y0: f32, x1: f32, y1: f32| Rect { x0, y0, x1, y1 };
        let check = |core: Rect, reach: Rect, bleed: usize, cap: usize| {
            let b = filter_space_buf(core, reach, bleed, cap).expect("a buffer");
            assert!(b.w * b.h <= cap.max(bleed), "{b:?} over {cap}");
            assert!(b.x0 * b.k <= f64::from(core.x0) + 1e-3 && b.y0 * b.k <= f64::from(core.y0) + 1e-3);
            assert!((b.x0 + b.w as f64) * b.k >= f64::from(core.x1) - 1e-3);
            assert!((b.y0 + b.h as f64) * b.k >= f64::from(core.y1) - 1e-3);
            b
        };
        // `rot10.svg` at 4096²: a full canvas rotated by 10° (a 4744² box in
        // filter space), larger than `MAX_FILTER_PIXELS`.
        let core = rect(-324.0, -324.0, 4420.0, 4420.0);
        let reach = core.outset(4096.0);
        let max = crate::filter::MAX_FILTER_PIXELS;
        let b = check(core, reach, max / 2, max);
        assert!(b.k > 1.0 && b.k < 1.25, "{b:?}");
        // A visible area that fits keeps full resolution and the margin.
        let b = check(
            rect(0.0, 0.0, 300.0, 200.0),
            rect(-1e4, -1e4, 1e4, 1e4),
            1 << 18,
            1 << 20,
        );
        assert_eq!(b.k, 1.0);
        assert!(b.x0 <= -MIN_FILTER_SPACE_MARGIN as f64);
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n) as f32
        };
        for _ in 0..if cfg!(miri) { 20 } else { 2000 } {
            let (x, y) = (next(20_000) - 10_000.0, next(20_000) - 10_000.0);
            let core = rect(x, y, x + 0.5 + next(30_000), y + 0.5 + next(30_000));
            let reach = core.outset(next(5000));
            let cap = (1usize << 10) + next(1 << 24) as usize;
            check(core, reach, cap / (1 + next(8) as usize), cap);
        }
    }

    /// A filter over the remaining work budget at full resolution runs
    /// at reduced resolution instead of vanishing.
    #[test]
    fn filter_over_the_work_budget_degrades() {
        let kernel = vec!["1"; 225].join(" ");
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><filter id="f" x="0" y="0" width="1" height="1"><feConvolveMatrix order="15" kernelMatrix="{kernel}"/></filter><rect width="100" height="100" fill="red" filter="url(#f)"/></svg>"#
        );
        let size = if cfg!(miri) { 24 } else { 128 };
        let scene = crate::SvgDocument::parse(&svg)
            .unwrap()
            .flatten(size, size, Color::TRANSPARENT);
        let per = scene
            .commands()
            .iter()
            .find_map(|c| match c {
                SceneCommand::PushLayer(l) => l.filter.as_deref().map(crate::filter::work_per_pixel),
                _ => None,
            })
            .unwrap() as u64;
        assert!(per >= 64, "a 15×15 convolution weighs {per}");
        let area = u64::from(size * size);
        let render = |work: u64| {
            let opts = RasterOptions::default().limits(RenderLimits::default().max_pixel_work(work));
            render_scene_with_options(&scene, &opts).unwrap()
        };
        let centre = |p: &Pixmap| p.pixel(size / 2, size / 2).unwrap();
        let red = Color::rgb(255, 0, 0);
        assert_eq!(centre(&render(u64::MAX)), red);
        // The layer and the fill cost a few times the area; the filter at
        // full resolution `per` times it, at half resolution a quarter.
        let p = render(area * (per / 2 + 8));
        assert_eq!(centre(&p), red, "half the full filter cost");
    }

    /// Edge work follows the measured scan cost. 100 000 full-height
    /// edges at 1024 rows take ~2 s and fit the default budget (2³², ~10 s);
    /// 400 000 (9 s) and the 4M-edge projection (~6 min) do not.
    #[test]
    fn edge_work_tracks_scan_cost() {
        let default = RenderLimits::default().max_pixel_work;
        assert!(edge_work(100_000 * 1024, 100_000) < default);
        assert!(edge_work(400_000 * 1024, 400_000) > default);
        assert!(edge_work(4_000_000 * 4096, 4_000_000) > default * 16);
        assert_eq!(edge_work(64, 4), 64 * SUBSAMPLES as u64);
        assert_eq!(edge_work(0, 0), 0);
        assert_eq!(edge_work(u64::MAX, usize::MAX), u64::MAX);
    }

    /// The depth-bounded copy renders exactly like the original, which
    /// shows the dropped content was never drawn (or drawn as "hidden").
    #[test]
    fn bounded_prefix_copy_renders_the_same() {
        let path = square(4.0, 4.0, 28.0, 28.0);
        let depths: &[usize] = if cfg!(miri) {
            &[2, 9]
        } else {
            &[0, 2, 6, 7, 8, 9, 12, 40]
        };
        for &depth in depths {
            for layer in [masked(depth, &path), clipped(depth, &path)] {
                let commands = vec![
                    SceneCommand::PushLayer(layer),
                    fill(&path, Color::rgb(200, 10, 10)),
                    SceneCommand::PopLayer,
                ];
                let copy = prefix_transform(&commands, &Transform::IDENTITY);
                let a = render_scene(&VectorScene::new(32, 32, commands), 0.25);
                let b = render_scene(&VectorScene::new(32, 32, copy), 0.25);
                assert!(a.data() == b.data(), "depth {depth}");
            }
        }
    }

    /// A mask nested far past the sub-render limit is copied only as
    /// deep as the rasterizer renders (the original overflowed the stack).
    #[test]
    fn deep_mask_copy_is_bounded() {
        let path = square(2.0, 2.0, 20.0, 20.0);
        let depth = if cfg!(miri) { 200 } else { 1000 };
        let commands = vec![SceneCommand::PushLayer(masked(depth, &path)), SceneCommand::PopLayer];
        assert_eq!(mask_depth(&commands), depth + 1);
        let copy = prefix_transform(&commands, &Transform::scale(2.0, 2.0));
        assert!(mask_depth(&copy) <= MAX_SUBRENDER_NESTING + 1, "{}", mask_depth(&copy));
    }
}

/// Kani model-checking proofs (`cargo kani`): exhaustive over all inputs
/// within the stated bounds. See `docs/verification.md`.
#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// The crossing-key bit trick is lossless for every `f32` bit pattern.
    #[kani::proof]
    fn crossing_key_round_trips() {
        let x: f32 = kani::any();
        let rank: u32 = kani::any();
        assert_eq!(crossing_x(crossing_key(x, rank)).to_bits(), x.to_bits());
        assert_eq!(crossing_key(x, rank) as u32, rank);
    }

    /// Integer order of keys is `f32::total_cmp` order, then rank.
    #[kani::proof]
    fn crossing_key_orders_like_total_cmp() {
        let (a, b): (f32, f32) = (kani::any(), kani::any());
        let (ra, rb): (u32, u32) = (kani::any(), kani::any());
        let expected = a.total_cmp(&b).then(ra.cmp(&rb));
        assert_eq!(crossing_key(a, ra).cmp(&crossing_key(b, rb)), expected);
    }

    /// Insertion sort always sorts, without needing its fallback, for
    /// lengths up to 4 (the move budget is never exceeded that short).
    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::stub(<[u64]>::sort_unstable, no_fallback)]
    fn sort_crossings_sorts() {
        let mut keys: [u64; 4] = kani::any();
        let len: usize = kani::any_where(|&n| n <= 4);
        let c = &mut keys[..len];
        let _ = sort_crossings(c);
        for i in 1..len {
            assert!(c[i - 1] <= c[i]);
        }
    }

    #[expect(dead_code, reason = "only referenced by `kani::stub`, which rustc does not see")]
    fn no_fallback<T>(_: &mut [T]) {
        panic!("fallback sort reached");
    }

    /// Channel conversion saturates and maps NaN to 0, for every `f32`.
    #[kani::proof]
    fn to_u16_saturates() {
        let v: f32 = kani::any();
        let out = to_u16(v);
        if v.is_nan() || v <= 0.0 {
            assert_eq!(out, 0);
        }
        if v >= 1.0 {
            assert_eq!(out, u16::MAX);
        }
    }

    /// Opacity is always in `[0, 1]`, whatever the input.
    #[kani::proof]
    fn sanitize_opacity_is_unit() {
        let o = sanitize_opacity(kani::any());
        assert!((0.0..=1.0).contains(&o));
    }

    /// Gradient LUT lookups never index out of bounds, for every `f32`.
    #[kani::proof]
    fn lut_lookup_in_bounds() {
        let lut = [[0.0f32; 4]; LUT_SIZE];
        let _ = lut_lookup(&lut, kani::any());
    }

    /// `add_span` stays in bounds under its documented precondition
    /// `0 <= a < b <= mw` and coverage weight `|w| <= 1` (row widths up to 4).
    #[kani::proof]
    fn add_span_in_bounds() {
        let mw: usize = kani::any_where(|&n| (1..=4).contains(&n));
        let (a, b): (f32, f32) = (kani::any(), kani::any());
        kani::assume(a >= 0.0 && a < b && b <= mw as f32);
        let w: f32 = kani::any_where(|w: &f32| (-1.0..=1.0).contains(w));
        let mut direct = [0.0f32; 4];
        let mut delta = [0.0f32; 5];
        add_span(&mut direct[..mw], &mut delta[..=mw], a, b, w, mw);
    }
}
