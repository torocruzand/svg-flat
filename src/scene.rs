//! Resolved vector draw list ([`VectorScene`]) and the document → scene builder.
//!
//! A scene is a flat list of commands: fills, strokes, images and layers
//! (for group opacity, clip paths, masks, filters and blend modes). All
//! styles, `<use>` references, gradients and units are resolved; each path
//! carries the full user-space → device-pixel transform, so GPU renderers
//! can consume it directly.

use crate::filter::{CompositeOp, EdgeMode, Filter, FilterInput, FilterKind, FilterPrimitive, LightSource, TransferFn};
use crate::geometry::{Point, Rect};
use crate::lexer::{parse_number_list, parse_number_list_strict, parse_single_number};
use crate::num::ClampSafe as _;
use crate::path::Path;
use crate::raster::{Pixmap, RenderLimits, render_scene};
use crate::stroke::{LineCap, LineJoin, StrokeStyle};
use crate::style::{Color, FillRule, Length, SpecPaint, parse_color, parse_url};
use crate::transform::{AspectRatio, Transform, ViewBox, view_box_transform};
use crate::xml::NodeId;
use crate::{RenderOptions, SvgDocument, SvgError};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

mod text;

/// A resolved, renderer-agnostic draw list.
///
/// Build one by flattening a document ([`SvgDocument::flatten`],
/// [`SvgDocument::flatten_into`] to reuse its memory every frame), from a
/// command list ([`VectorScene::new`]), or command by command. The
/// `push_*` methods enforce the scene's [`RenderLimits`].
///
/// ```
/// use svg_flat::{Color, FillCommand, FillRule, LayerCommand, Paint, Path, Transform, VectorScene};
///
/// let mut scene = VectorScene::new(32, 32, Vec::new());
/// scene.push_layer(LayerCommand::new(0.5))?;
/// scene.push_fill(FillCommand::new(
///     Path::rect(4.0, 4.0, 24.0, 24.0, 0.0, 0.0),
///     Transform::IDENTITY,
///     Paint::Solid(Color::rgb(0, 0, 255)),
///     FillRule::NonZero,
/// ))?;
/// scene.pop_layer()?;
///
/// let pixmap = scene.render();
/// assert_eq!(pixmap.pixel(16, 16).map(|c| c.b), Some(255));
/// assert_eq!(pixmap.pixel(16, 16).map(|c| c.a), Some(128));
/// # Ok::<(), svg_flat::SvgError>(())
/// ```
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct VectorScene {
    /// Target width in pixels.
    pub width: u32,
    /// Target height in pixels.
    pub height: u32,
    /// Draw commands in painter's order.
    commands: Vec<SceneCommand>,
    /// Limits the scene is built under: they bound the commands that may
    /// be added and the capacity kept by [`clear`](Self::clear).
    limits: RenderLimits,
    /// Layers pushed and not yet popped.
    open_layers: usize,
    /// Draws and layer pushes, counted against `limits.max_scene_commands`.
    used: usize,
}

/// Closes the layer opened last in `commands` and returns `true`, or, when
/// it only applies opacity to a single fill or stroke, folds the opacity
/// into that draw's paint, drops the layer and returns `false`.
///
/// The fold is exact: a fill or stroke covers each pixel once (a stroke
/// outline is filled as one non-zero union), so compositing it through an
/// opacity layer equals drawing it with that much less paint alpha (up to
/// one 8-bit rounding of an opaque solid color's alpha, as for shape
/// opacity; translucent solid colors keep their layer).
/// Pattern opacity applies to the whole tile, like group opacity.
fn close_layer(commands: &mut Vec<SceneCommand>) -> bool {
    if let [.., SceneCommand::PushLayer(l), draw] = commands.as_mut_slice()
        && l.clip.is_none()
        && l.mask.is_none()
        && l.filter.is_none()
        && l.blend == BlendMode::Normal
        && (0.0..=1.0).contains(&l.opacity)
        && fold_opacity(draw, l.opacity)
    {
        let n = commands.len();
        commands.swap(n - 2, n - 1);
        commands.pop();
        return false;
    }
    commands.push(SceneCommand::PopLayer);
    true
}

/// Multiplies a fill or stroke's paint by `opacity` (in `0..=1`); `false`
/// if the draw cannot take it.
fn fold_opacity(draw: &mut SceneCommand, opacity: f32) -> bool {
    let paint = match draw {
        SceneCommand::Fill(f) => &mut f.paint,
        SceneCommand::Stroke(s) => &mut s.paint,
        _ => return false,
    };
    let scale = |o: &mut f32| {
        // A non-finite paint opacity renders as 1; keep that layer as is.
        if !(0.0..=1.0).contains(o) {
            return false;
        }
        *o *= opacity;
        true
    };
    match paint {
        // An 8-bit alpha is rounded at most once (from opaque, as shape
        // opacity is): chained folds would stall deep opacity nesting,
        // which is what the 16-bit layers are for.
        Paint::Solid(c) if c.a == 255 => {
            *c = c.with_opacity(opacity);
            true
        }
        Paint::Solid(_) => false,
        Paint::LinearGradient(g) => scale(&mut g.opacity),
        Paint::RadialGradient(g) => scale(&mut g.opacity),
        Paint::Pattern(p) => scale(&mut p.opacity),
    }
}

/// Maximum number of simultaneously open layers in a [`VectorScene`] built
/// command by command (the same ceiling as document nesting).
pub const MAX_LAYER_NESTING: usize = crate::MAX_DEPTH_CEILING;

impl PartialEq for VectorScene {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.commands == other.commands
    }
}

impl VectorScene {
    /// Rasterizes the scene with the built-in CPU rasterizer.
    #[must_use]
    pub fn render(&self) -> Pixmap {
        render_scene(self, 0.1)
    }

    /// Draw commands in painter's order.
    #[must_use]
    pub fn commands(&self) -> &[SceneCommand] {
        &self.commands
    }

    /// Consumes the scene, returning its commands.
    #[must_use]
    pub fn into_commands(self) -> Vec<SceneCommand> {
        self.commands
    }

    /// The limits the scene is built under (the defaults unless set by
    /// [`with_limits`](Self::with_limits) or a flatten).
    #[must_use]
    pub fn limits(&self) -> RenderLimits {
        self.limits
    }

    /// Sets the limits the scene is built under.
    #[must_use]
    pub fn with_limits(mut self, limits: RenderLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Appends a fill.
    ///
    /// # Errors
    ///
    /// [`SvgError::SceneCommandLimit`] when the scene already holds
    /// [`RenderLimits::max_scene_commands`] draws and layers.
    pub fn push_fill(&mut self, fill: FillCommand) -> Result<(), SvgError> {
        self.push_counted(SceneCommand::Fill(fill))
    }

    /// Appends a stroke.
    ///
    /// # Errors
    ///
    /// As [`push_fill`](Self::push_fill).
    pub fn push_stroke(&mut self, stroke: StrokeCommand) -> Result<(), SvgError> {
        self.push_counted(SceneCommand::Stroke(stroke))
    }

    /// Appends an image.
    ///
    /// # Errors
    ///
    /// As [`push_fill`](Self::push_fill).
    pub fn push_image(&mut self, image: ImageCommand) -> Result<(), SvgError> {
        self.push_counted(SceneCommand::Image(image))
    }

    /// Opens a layer; draws until the matching [`pop_layer`](Self::pop_layer)
    /// are composited with its opacity, clip, mask, blend mode and filter.
    ///
    /// # Errors
    ///
    /// [`SvgError::LayerNesting`] beyond [`MAX_LAYER_NESTING`] open layers,
    /// or as [`push_fill`](Self::push_fill) (a layer counts as a command).
    pub fn push_layer(&mut self, layer: LayerCommand) -> Result<(), SvgError> {
        if self.open_layers >= MAX_LAYER_NESTING {
            return Err(SvgError::LayerNesting {
                limit: MAX_LAYER_NESTING,
            });
        }
        self.push_counted(SceneCommand::PushLayer(layer))?;
        self.open_layers += 1;
        Ok(())
    }

    /// Closes the most recent layer.
    ///
    /// # Errors
    ///
    /// [`SvgError::UnbalancedLayer`] when no layer is open.
    pub fn pop_layer(&mut self) -> Result<(), SvgError> {
        if self.open_layers == 0 {
            return Err(SvgError::UnbalancedLayer);
        }
        self.open_layers -= 1;
        if !close_layer(&mut self.commands) {
            // The layer was folded into its only draw: it no longer counts.
            self.used = self.used.saturating_sub(1);
        }
        Ok(())
    }

    /// Appends `doc` drawn at its intrinsic size ([`SvgDocument::size`],
    /// in CSS pixels) and mapped into the scene by `transform`, clipped to
    /// its viewport like an SVG `<image>`. Use it to place icons or charts
    /// in a scene built by hand.
    ///
    /// The document is flattened with `options` (its glyph outliner, image
    /// decoder and cancellation flag apply), and its commands count against
    /// this scene's limits: either it fits whole, or the scene is left
    /// unchanged. As when flattening, content beyond `options`' own
    /// `max_scene_commands` is dropped. A document whose root `width` or
    /// `height` is zero ([`SvgDocument::is_empty_viewport`]) adds nothing
    /// and returns `Ok`.
    ///
    /// # Errors
    ///
    /// [`SvgError::SceneCommandLimit`] or [`SvgError::LayerNesting`] when
    /// the document does not fit, [`SvgError::Cancelled`] when the cancel
    /// flag is set.
    pub fn push_document(
        &mut self,
        doc: &SvgDocument,
        transform: Transform,
        current_color: Color,
        options: &RenderOptions<'_>,
    ) -> Result<(), SvgError> {
        let limit = self.limits.max_scene_commands;
        // One command for the clip layer, the rest for the document. Its
        // build may emit one draw more than fits, which reveals overflow
        // without building anything larger.
        let room = limit.saturating_sub(self.used).saturating_sub(1);
        if doc.is_empty_viewport() {
            // Rendering disabled (SVG 2 §8.2): nothing to add.
            return Ok(());
        }
        if self.used >= limit {
            return Err(SvgError::SceneCommandLimit { limit });
        }
        let (iw, ih) = doc.size();
        let (pw, ph) = (iw.ceil().max(1.0) as u32, ih.ceil().max(1.0) as u32);
        let opts = RenderOptions {
            limits: RenderLimits {
                max_scene_commands: options.limits.max_scene_commands.min(room.saturating_add(1)),
                ..options.limits
            },
            ..*options
        };
        let (commands, ..) = build_commands(doc, pw, ph, current_color, &opts, 0, usize::MAX, Vec::new());
        if options
            .cancel
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(SvgError::Cancelled);
        }
        let (mut used, mut depth, mut deepest) = (1usize, 0usize, 0usize);
        for c in &commands {
            match c {
                SceneCommand::PushLayer(_) => {
                    used += 1;
                    depth += 1;
                    deepest = deepest.max(depth);
                }
                SceneCommand::PopLayer => depth = depth.saturating_sub(1),
                _ => used += 1,
            }
        }
        if used > limit.saturating_sub(self.used) {
            return Err(SvgError::SceneCommandLimit { limit });
        }
        if self.open_layers.saturating_add(1).saturating_add(deepest) > MAX_LAYER_NESTING {
            return Err(SvgError::LayerNesting {
                limit: MAX_LAYER_NESTING,
            });
        }
        let placement = transform * Transform::scale(iw / pw as f32, ih / ph as f32);
        let mut clip = LayerCommand::new(1.0);
        clip.clip = Some(ClipPath::new(vec![ClipShape::new(
            Path::rect(0.0, 0.0, iw, ih, 0.0, 0.0),
            transform,
            FillRule::NonZero,
        )]));
        self.commands.reserve(commands.len() + 2);
        self.commands.push(SceneCommand::PushLayer(clip));
        self.commands
            .extend(crate::raster::prefix_transform(&commands, &placement));
        self.commands.push(SceneCommand::PopLayer);
        self.used += used;
        Ok(())
    }

    /// Lays `request` out with [`TextRequest::layout`] and appends it,
    /// mapped into the scene by `transform` (the anchor point is the
    /// origin of `transform`'s space), as the fills a `<text>` element with
    /// that `fill` would emit: one non-zero, anti-aliased fill per shaped
    /// run. Returns the layout, for its advance and ink bounds.
    ///
    /// Either every fill fits in [`RenderLimits::max_scene_commands`] or
    /// the scene is left unchanged. As with any fill, the rasterizer skips
    /// an outline that flattens to more than
    /// [`RenderLimits::max_path_edges`] edges.
    ///
    /// # Errors
    ///
    /// [`SvgError::TextTooLong`] as in [`TextRequest::layout`], and
    /// [`SvgError::SceneCommandLimit`] when the fills do not fit.
    ///
    /// ```
    /// use svg_flat::{Color, GlyphOutliner, Path, TextAnchor, TextOutline, TextRequest, Transform, VectorScene};
    ///
    /// struct Boxes;
    /// impl GlyphOutliner for Boxes {
    ///     fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
    ///         let w = req.text.chars().count() as f32 * req.font_size / 2.0;
    ///         let mut out = TextOutline::default();
    ///         out.path = Path::rect(0.0, -req.font_size * 0.7, w, req.font_size * 0.7, 0.0, 0.0);
    ///         out.advance = w;
    ///         Some(out)
    ///     }
    /// }
    ///
    /// let mut scene = VectorScene::new(100, 40, Vec::new());
    /// let req = TextRequest::new("Q3", "sans-serif", 20.0);
    /// // Centred on (50, 30), rotated 90° clockwise around that point.
    /// let at = Transform::translate(50.0, 30.0) * Transform::rotate(90.0);
    /// let label = scene.push_text(&Boxes, &req, TextAnchor::Middle, at, Color::BLACK.into())?;
    /// assert_eq!(label.advance, 20.0);
    /// assert_eq!(scene.commands().len(), 1);
    /// # Ok::<(), svg_flat::SvgError>(())
    /// ```
    pub fn push_text(
        &mut self,
        outliner: &dyn GlyphOutliner,
        request: &TextRequest<'_>,
        anchor: TextAnchor,
        transform: Transform,
        mut paint: Paint,
    ) -> Result<TextOutline, SvgError> {
        let limit = self.limits.max_scene_commands;
        if self.used >= limit {
            return Err(SvgError::SceneCommandLimit { limit });
        }
        let (runs, advance) = text::layout_request(outliner, request, anchor)?;
        // `<text>` emits no fill for an empty run.
        let fills = runs.iter().filter(|p| !p.is_empty()).count();
        if fills > limit - self.used {
            return Err(SvgError::SceneCommandLimit { limit });
        }
        let path = concat_paths(&runs);
        self.commands.reserve(fills);
        // The paint is cloned for every fill but the last, which takes it.
        let mut left = fills;
        for run in runs.into_iter().filter(|p| !p.is_empty()) {
            left -= 1;
            let paint = if left == 0 {
                std::mem::replace(&mut paint, Paint::Solid(Color::TRANSPARENT))
            } else {
                paint.clone()
            };
            self.commands.push(SceneCommand::Fill(FillCommand::new(
                run,
                transform,
                paint,
                FillRule::NonZero,
            )));
        }
        self.used += fills;
        Ok(TextOutline { path, advance })
    }

    /// Layers opened by [`push_layer`](Self::push_layer) (or a command
    /// list) and not yet closed. The rasterizer closes any left open.
    #[must_use]
    pub fn open_layers(&self) -> usize {
        self.open_layers
    }

    fn push_counted(&mut self, cmd: SceneCommand) -> Result<(), SvgError> {
        let limit = self.limits.max_scene_commands;
        if self.used >= limit {
            return Err(SvgError::SceneCommandLimit { limit });
        }
        self.used += 1;
        self.commands.push(cmd);
        Ok(())
    }

    /// Recomputes the layer and budget counters from the command list.
    fn recount(&mut self) {
        let (mut open, mut used) = (0usize, 0usize);
        for c in &self.commands {
            match c {
                SceneCommand::PushLayer(_) => {
                    open += 1;
                    used += 1;
                }
                SceneCommand::PopLayer => open = open.saturating_sub(1),
                _ => used += 1,
            }
        }
        self.open_layers = open;
        self.used = used;
    }

    /// Removes all commands, keeping the allocation for the next frame.
    /// Kept capacity is bounded: above
    /// [`retained_commands`](Self::retained_commands) it shrinks back, so
    /// one huge frame does not pin its memory forever.
    pub fn clear(&mut self) {
        self.commands.clear();
        self.open_layers = 0;
        self.used = 0;
        let keep = self.retained_commands();
        if self.commands.capacity() > keep {
            self.commands.shrink_to(keep);
        }
    }

    /// Most commands' worth of capacity [`clear`](Self::clear) keeps:
    /// twice [`RenderLimits::max_scene_commands`] (draws plus the layers
    /// around them).
    #[must_use]
    pub fn retained_commands(&self) -> usize {
        self.limits.max_scene_commands.saturating_mul(2)
    }

    /// Capacity of the command list.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.commands.capacity()
    }

    /// Returns `true` if the scene draws nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.commands.iter().any(|c| {
            matches!(
                c,
                SceneCommand::Fill(_) | SceneCommand::Stroke(_) | SceneCommand::Image(_)
            )
        })
    }
}

/// A single draw command.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum SceneCommand {
    /// Fill a path.
    Fill(FillCommand),
    /// Stroke a path.
    Stroke(StrokeCommand),
    /// Begin an isolated layer; everything until the matching
    /// [`PopLayer`](SceneCommand::PopLayer) is composited with the layer's
    /// opacity and clip.
    PushLayer(LayerCommand),
    /// End the most recent layer.
    PopLayer,
    /// Draw a raster image.
    Image(ImageCommand),
}

/// Draws `image`: its pixel grid `(0, 0)–(width, height)` is mapped to
/// device pixels by `transform`.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ImageCommand {
    /// Straight-alpha RGBA pixels (shared between uses).
    pub image: Arc<Pixmap>,
    /// Image pixel space → device pixels.
    pub transform: Transform,
    /// Smooth (bilinear) sampling; `false` for `image-rendering: pixelated`.
    pub smooth: bool,
}

/// Decodes embedded raster formats svg-flat does not decode itself (JPEG,
/// GIF, WebP, …). PNG and SVG `data:` images are always handled natively.
pub trait ImageDecoder {
    /// Decodes `data` of media type `mime` (e.g. `image/jpeg`) into a
    /// straight-alpha RGBA pixmap. Images larger than
    /// [`MAX_IMAGE_PIXELS`](crate::image::MAX_IMAGE_PIXELS) are discarded.
    fn decode(&self, mime: &str, data: &[u8]) -> Option<Pixmap>;
}

/// A decoded `<image>` source.
#[derive(Clone)]
enum ImageSource {
    Raster(Arc<Pixmap>),
    /// A nested document and the bytes it holds ([`document_bytes`]).
    Svg(Arc<SvgDocument>, usize),
}

/// Fills `path` (in user space) transformed by `transform` (user → pixels).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct FillCommand {
    /// Geometry in user space (shared: `<use>` instances reference the same path).
    pub path: Arc<Path>,
    /// User space → device pixels.
    pub transform: Transform,
    /// Paint (gradients are in user space, see their own `transform`).
    pub paint: Paint,
    /// Fill rule.
    pub rule: FillRule,
    /// Anti-aliasing (`false` for `shape-rendering: crispEdges` / `optimizeSpeed`).
    pub anti_alias: bool,
}

/// Strokes `path` (in user space); stroke geometry is in user units.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct StrokeCommand {
    /// Geometry in user space (shared: `<use>` instances reference the same path).
    pub path: Arc<Path>,
    /// User space → device pixels.
    pub transform: Transform,
    /// Paint.
    pub paint: Paint,
    /// Stroke parameters in user units.
    pub style: StrokeStyle,
    /// Anti-aliasing (`false` for `shape-rendering: crispEdges` / `optimizeSpeed`).
    pub anti_alias: bool,
}

/// Parameters of an isolated compositing layer.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct LayerCommand {
    /// Group opacity (0..=1).
    pub opacity: f32,
    /// Optional clip.
    pub clip: Option<ClipPath>,
    /// Optional mask.
    pub mask: Option<Box<Mask>>,
    /// How the layer is blended onto what is below (`mix-blend-mode`).
    pub blend: BlendMode,
    /// Filter effects applied to the layer before clip, mask and opacity.
    pub filter: Option<Box<Filter>>,
}

/// Compositing blend modes (CSS Compositing Level 1 `mix-blend-mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum BlendMode {
    /// `normal`: the source replaces the backdrop.
    #[default]
    Normal,
    /// `multiply`: backdrop × source (darkens).
    Multiply,
    /// `screen`: inverse of multiplying the inverses (lightens).
    Screen,
    /// `overlay`: multiply or screen, depending on the backdrop.
    Overlay,
    /// `darken`: the darker of backdrop and source.
    Darken,
    /// `lighten`: the lighter of backdrop and source.
    Lighten,
    /// `color-dodge`: brightens the backdrop towards the source.
    ColorDodge,
    /// `color-burn`: darkens the backdrop towards the source.
    ColorBurn,
    /// `hard-light`: multiply or screen, depending on the source.
    HardLight,
    /// `soft-light`: a softer version of `hard-light`.
    SoftLight,
    /// `difference`: the absolute difference of backdrop and source.
    Difference,
    /// `exclusion`: like `difference`, with lower contrast.
    Exclusion,
    /// `hue`: the source hue with the backdrop saturation and luminosity.
    Hue,
    /// `saturation`: the source saturation with the backdrop hue and luminosity.
    Saturation,
    /// `color`: the source hue and saturation with the backdrop luminosity.
    Color,
    /// `luminosity`: the source luminosity with the backdrop hue and saturation.
    Luminosity,
    /// `plus-lighter` (Compositing 2): premultiplied source and backdrop
    /// added and clamped, alpha included (`min(1, Cs + Cb)`).
    PlusLighter,
}

impl BlendMode {
    /// Parses a `mix-blend-mode` keyword.
    #[must_use]
    pub fn parse(s: &str) -> Option<BlendMode> {
        Some(match s.trim() {
            "normal" => BlendMode::Normal,
            "multiply" => BlendMode::Multiply,
            "screen" => BlendMode::Screen,
            "overlay" => BlendMode::Overlay,
            "darken" => BlendMode::Darken,
            "lighten" => BlendMode::Lighten,
            "color-dodge" => BlendMode::ColorDodge,
            "color-burn" => BlendMode::ColorBurn,
            "hard-light" => BlendMode::HardLight,
            "soft-light" => BlendMode::SoftLight,
            "difference" => BlendMode::Difference,
            "exclusion" => BlendMode::Exclusion,
            "hue" => BlendMode::Hue,
            "saturation" => BlendMode::Saturation,
            "color" => BlendMode::Color,
            "luminosity" => BlendMode::Luminosity,
            "plus-lighter" => BlendMode::PlusLighter,
            _ => return None,
        })
    }
}

/// How a mask's rendered content becomes coverage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum MaskKind {
    /// Luminance of the content (sRGB coefficients 0.2125, 0.7154, 0.0721)
    /// times its alpha.
    #[default]
    Luminance,
    /// Alpha of the content.
    Alpha,
}

/// A mask: content rendered offscreen whose luminance (or alpha) scales
/// the layer's coverage, restricted to `region`.
#[derive(Clone, Debug, PartialEq, Default)]
#[non_exhaustive]
pub struct Mask {
    /// Luminance or alpha mask.
    pub kind: MaskKind,
    /// The mask region (outside it the mask is 0), if any.
    pub region: Option<ClipShape>,
    /// Mask content, in the same form as a scene's commands.
    pub commands: Vec<SceneCommand>,
    /// A nested mask (from `mask` on the `<mask>` element itself).
    pub mask: Option<Box<Mask>>,
    /// Compute luminance from linear-light colors
    /// (`color-interpolation: linearRGB` on the `<mask>`).
    pub linear_rgb: bool,
}

/// A clip region: the union of `shapes`, intersected with `clip` if present.
#[derive(Clone, Debug, PartialEq, Default)]
#[non_exhaustive]
pub struct ClipPath {
    /// Shapes whose union forms the clip region (empty = clip everything).
    pub shapes: Vec<ClipShape>,
    /// A nested clip (from `clip-path` on the `<clipPath>` element itself).
    pub clip: Option<Box<ClipPath>>,
}

/// One clip shape.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ClipShape {
    /// Geometry in its own user space.
    pub path: Arc<Path>,
    /// User space → device pixels.
    pub transform: Transform,
    /// `clip-rule`.
    pub rule: FillRule,
    /// The shape's own clip (from `clip-path` on a `<clipPath>` child):
    /// only the part of the shape inside it contributes.
    pub clip: Option<Arc<ClipPath>>,
}

/// A resolved paint.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Paint {
    /// A solid color (opacity already folded into alpha).
    Solid(Color),
    /// A linear gradient (boxed to keep [`SceneCommand`] small).
    LinearGradient(Box<LinearGradient>),
    /// A radial gradient (boxed to keep [`SceneCommand`] small).
    RadialGradient(Box<RadialGradient>),
    /// A repeating pattern tile (boxed to keep [`SceneCommand`] small).
    Pattern(Box<PatternPaint>),
}

impl From<Color> for Paint {
    fn from(c: Color) -> Self {
        Paint::Solid(c)
    }
}

impl From<LinearGradient> for Paint {
    fn from(g: LinearGradient) -> Self {
        Paint::LinearGradient(Box::new(g))
    }
}

impl From<RadialGradient> for Paint {
    fn from(g: RadialGradient) -> Self {
        Paint::RadialGradient(Box::new(g))
    }
}

/// Identity of shared path geometry, for host-side caches (GPU vertex
/// buffers, tessellations) that should survive across frames.
///
/// Equal ids mean the same shared allocation. A document caches the
/// geometry of its shape elements for as long as it lives, so flattening
/// it again yields the same ids. (A basic shape whose percentage units
/// resolve differently between uses, such as a `<symbol>` drawn at two
/// sizes, gets new geometry; so do basic shapes past the first 65,536.) An id is only
/// meaningful while its allocation lives: keep a [`Weak`](std::sync::Weak)
/// to the path next to a cached entry, which also rules out the address
/// being reused for another path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PathId(usize);

impl PathId {
    /// The id of `path`'s shared allocation.
    #[must_use]
    pub fn of(path: &Arc<Path>) -> PathId {
        PathId(Arc::as_ptr(path) as usize)
    }
}

/// Identity of a shared gradient stop list (see [`PathId`] for the
/// stability rules): a document resolves the stops of a gradient once per
/// current color, so a host can key gradient textures or lookup tables by
/// this id across frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GradientId(usize);

impl GradientId {
    /// The id of a stop list's shared allocation.
    #[must_use]
    pub fn of(stops: &Arc<[GradientStop]>) -> GradientId {
        GradientId(Arc::as_ptr(stops) as *const GradientStop as usize)
    }
}

impl FillCommand {
    /// Identity of the shared geometry (see [`PathId`]).
    #[must_use]
    pub fn path_id(&self) -> PathId {
        PathId::of(&self.path)
    }
}

impl StrokeCommand {
    /// Identity of the shared geometry (see [`PathId`]).
    #[must_use]
    pub fn path_id(&self) -> PathId {
        PathId::of(&self.path)
    }
}

impl LinearGradient {
    /// Identity of the shared stop list (see [`GradientId`]).
    #[must_use]
    pub fn stops_id(&self) -> GradientId {
        GradientId::of(&self.stops)
    }
}

impl RadialGradient {
    /// Identity of the shared stop list (see [`GradientId`]).
    #[must_use]
    pub fn stops_id(&self) -> GradientId {
        GradientId::of(&self.stops)
    }
}

impl From<PatternPaint> for Paint {
    fn from(p: PatternPaint) -> Self {
        Paint::Pattern(Box::new(p))
    }
}

/// A pattern paint: `commands` drawn into a `tile.width() × tile.height()`
/// tile which repeats over the plane.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct PatternPaint {
    /// The tile rectangle in pattern space; its origin is where tile-local
    /// (0, 0) lands, and the tile repeats with its width and height.
    pub tile: Rect,
    /// Pattern space → user space of the painted path (`patternTransform`).
    pub transform: Transform,
    /// Tile content in tile-local coordinates (origin at the tile's
    /// top-left corner), as scene commands. Shared between uses.
    pub commands: Arc<[SceneCommand]>,
    /// Opacity applied to the whole tile (`fill-opacity` etc.).
    pub opacity: f32,
}

/// Gradient spread method.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum SpreadMethod {
    /// Extend the end colors.
    #[default]
    Pad,
    /// Mirror the gradient.
    Reflect,
    /// Repeat the gradient.
    Repeat,
}

/// A gradient color stop (opacity already folded into alpha).
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct GradientStop {
    /// Offset in `0..=1`, non-decreasing across stops.
    pub offset: f32,
    /// Color.
    pub color: Color,
}

/// A linear gradient. Coordinates are in gradient space; `transform` maps
/// gradient space to the user space of the painted path (it already
/// includes `objectBoundingBox` mapping and `gradientTransform`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct LinearGradient {
    /// Start x.
    pub x1: f32,
    /// Start y.
    pub y1: f32,
    /// End x.
    pub x2: f32,
    /// End y.
    pub y2: f32,
    /// Color stops (at least one, at most [`MAX_GRADIENT_STOPS`]), shared
    /// between commands that use the same gradient.
    pub stops: Arc<[GradientStop]>,
    /// Spread method.
    pub spread: SpreadMethod,
    /// Gradient space → user space.
    pub transform: Transform,
    /// Opacity multiplied into every stop (`fill-opacity` × element opacity).
    pub opacity: f32,
    /// Interpolate stops in linear light (`color-interpolation: linearRGB`)
    /// instead of sRGB.
    pub linear_rgb: bool,
}

/// A (two-point conical) radial gradient; see [`LinearGradient`] for the
/// coordinate conventions.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct RadialGradient {
    /// End circle center x.
    pub cx: f32,
    /// End circle center y.
    pub cy: f32,
    /// End circle radius.
    pub r: f32,
    /// Focal (start) circle center x.
    pub fx: f32,
    /// Focal (start) circle center y.
    pub fy: f32,
    /// Focal circle radius.
    pub fr: f32,
    /// Color stops (at least one, at most [`MAX_GRADIENT_STOPS`]), shared
    /// between commands that use the same gradient.
    pub stops: Arc<[GradientStop]>,
    /// Spread method.
    pub spread: SpreadMethod,
    /// Gradient space → user space.
    pub transform: Transform,
    /// Opacity multiplied into every stop (`fill-opacity` × element opacity).
    pub opacity: f32,
    /// Interpolate stops in linear light (`color-interpolation: linearRGB`)
    /// instead of sRGB.
    pub linear_rgb: bool,
}

/// Maximum nesting of markers (a marker whose content has markers …).
const MAX_MARKER_NESTING: usize = 4;

/// A path vertex where a marker may be placed.
#[derive(Clone, Copy, Debug, PartialEq)]
struct MarkerVertex {
    point: Point,
    /// Orientation for `orient="auto"`, in degrees.
    angle: f32,
}

fn direction_angle(d: Point) -> f32 {
    d.y.atan2(d.x).to_degrees()
}

/// Bisector angle of incoming and outgoing directions (SVG marker orient).
fn bisect(d_in: Option<Point>, d_out: Option<Point>) -> f32 {
    match (d_in.and_then(Point::normalize), d_out.and_then(Point::normalize)) {
        (Some(a), Some(b)) => match (a + b).normalize() {
            Some(m) => direction_angle(m),
            None => direction_angle(a),
        },
        (Some(a), None) | (None, Some(a)) => direction_angle(a),
        (None, None) => 0.0,
    }
}

/// Start and end tangents of a segment from `p0` (falling back through
/// control points for degenerate curves).
fn tangents(p0: Point, seg: &crate::path::PathSegment) -> (Point, Point, Point) {
    use crate::path::PathSegment as S;
    let pick = |cands: &[Point]| cands.iter().copied().find(|d| d.length() > 1e-9).unwrap_or_default();
    match *seg {
        S::MoveTo(p) | S::LineTo(p) => (p, p - p0, p - p0),
        S::QuadTo(c, p) => (p, pick(&[c - p0, p - p0]), pick(&[p - c, p - p0])),
        S::CubicTo(c1, c2, p) => (p, pick(&[c1 - p0, c2 - p0, p - p0]), pick(&[p - c2, p - c1, p - p0])),
        S::Close => (p0, Point::default(), Point::default()),
    }
}

/// Marker vertices of a path, in order (first = start, last = end).
///
/// Every segment end is a vertex; its `auto` orientation bisects the
/// incoming and outgoing tangents. A closed subpath's start vertex uses the
/// closing segment as its incoming direction.
fn marker_vertices(path: &Path) -> Vec<MarkerVertex> {
    use crate::path::PathSegment as S;
    let mut out: Vec<MarkerVertex> = Vec::new();
    let (mut cur, mut start) = (Point::default(), Point::default());
    let mut first_index = 0usize;
    let mut first_out: Option<Point> = None;
    let mut last_in: Option<Point> = None;
    let add_segment = |out: &mut Vec<MarkerVertex>,
                       end: Point,
                       t0: Point,
                       t1: Point,
                       last_in: &mut Option<Point>,
                       first_out: &mut Option<Point>| {
        if let Some(last) = out.last_mut() {
            last.angle = bisect(*last_in, Some(t0));
        }
        first_out.get_or_insert(t0);
        out.push(MarkerVertex {
            point: end,
            angle: direction_angle(t1),
        });
        *last_in = Some(t1);
    };
    for seg in path.segments() {
        match *seg {
            S::MoveTo(p) => {
                out.push(MarkerVertex { point: p, angle: 0.0 });
                first_index = out.len() - 1;
                first_out = None;
                last_in = None;
                cur = p;
                start = p;
            }
            S::Close => {
                let d = start - cur;
                if d.length() > 1e-9 {
                    add_segment(&mut out, start, d, d, &mut last_in, &mut first_out);
                }
                let angle = bisect(last_in, first_out);
                if let Some(last) = out.last_mut() {
                    last.angle = angle;
                }
                if let Some(first) = out.get_mut(first_index) {
                    first.angle = angle;
                }
                cur = start;
                last_in = None;
            }
            _ => {
                let (end, t0, t1) = tangents(cur, seg);
                add_segment(&mut out, end, t0, t1, &mut last_in, &mut first_out);
                cur = end;
            }
        }
    }
    out
}

/// The filter primitives being assembled for one element.
#[derive(Default)]
struct FilterChain {
    prims: Vec<FilterPrimitive>,
    region: Option<Rect>,
    /// Alpha-extraction primitives already created per source index.
    alpha_of: HashMap<Option<usize>, usize>,
}

const IDENTITY_MATRIX: [f32; 20] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0,
];

impl FilterChain {
    /// Output of the chain so far (`None`: the element's own rendering).
    fn last_output(&self) -> Option<usize> {
        self.prims.len().checked_sub(1)
    }

    /// `SourceGraphic` for a filter in the chain: the previous filter's output.
    fn source(&self, start: Option<usize>) -> FilterInput {
        start.map_or(FilterInput::SourceGraphic, FilterInput::Result)
    }

    /// `SourceAlpha` for a filter in the chain.
    fn source_alpha(&mut self, start: Option<usize>) -> FilterInput {
        let Some(i) = start else {
            return FilterInput::SourceAlpha;
        };
        if let Some(&a) = self.alpha_of.get(&start) {
            return FilterInput::Result(a);
        }
        let mut m = [0.0; 20];
        m[18] = 1.0;
        let sub = self
            .prims
            .get(i)
            .map_or(Rect::from_xywh(0.0, 0.0, 0.0, 0.0), |p| p.subregion);
        self.prims.push(FilterPrimitive {
            kind: FilterKind::ColorMatrix {
                input: FilterInput::Result(i),
                matrix: m,
            },
            subregion: sub,
            linear_rgb: false,
        });
        let a = self.prims.len() - 1;
        self.alpha_of.insert(start, a);
        FilterInput::Result(a)
    }
}

fn saturate_matrix(s: f32) -> [f32; 20] {
    [
        0.213 + 0.787 * s,
        0.715 - 0.715 * s,
        0.072 - 0.072 * s,
        0.0,
        0.0,
        0.213 - 0.213 * s,
        0.715 + 0.285 * s,
        0.072 - 0.072 * s,
        0.0,
        0.0,
        0.213 - 0.213 * s,
        0.715 - 0.715 * s,
        0.072 + 0.928 * s,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
    ]
}

fn hue_rotate_matrix(deg: f32) -> [f32; 20] {
    let (s, c) = deg.to_radians().sin_cos();
    [
        0.213 + c * 0.787 - s * 0.213,
        0.715 - c * 0.715 - s * 0.715,
        0.072 - c * 0.072 + s * 0.928,
        0.0,
        0.0,
        0.213 - c * 0.213 + s * 0.143,
        0.715 + c * 0.285 + s * 0.140,
        0.072 - c * 0.072 - s * 0.283,
        0.0,
        0.0,
        0.213 - c * 0.213 - s * 0.787,
        0.715 - c * 0.715 + s * 0.715,
        0.072 + c * 0.928 + s * 0.072,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
    ]
}

/// Splits `a(…) b(…)` into (name, args) pairs, honouring nested parens.
/// Checks the argument syntax of one entry of a `filter` list (`url()` and
/// the CSS filter functions). Unknown functions are invalid.
fn css_filter_syntax_ok(name: &str, args: &str) -> bool {
    let a = args.trim();
    let amount = || {
        a.is_empty()
            || a.strip_suffix('%')
                .map_or_else(|| parse_single_number(a), parse_single_number)
                .is_some_and(|v| v >= 0.0)
    };
    match name {
        "url" => true,
        "blur" => a.is_empty() || Length::parse(a).is_some_and(|l| l.value >= 0.0),
        "grayscale" | "sepia" | "saturate" | "invert" | "opacity" | "brightness" | "contrast" => amount(),
        // An angle needs a unit, except zero.
        "hue-rotate" => {
            a.is_empty()
                || parse_single_number(a) == Some(0.0)
                || (a.ends_with(char::is_alphabetic) && parse_angle(a).is_some())
        }
        // Two or three lengths and at most one color, space separated.
        "drop-shadow" => {
            let (mut lengths, mut colors) = (0, 0);
            for tok in split_css_tokens(a) {
                if Length::parse(tok).is_some() {
                    lengths += 1;
                } else if !tok.contains(',') && (tok.eq_ignore_ascii_case("currentcolor") || parse_color(tok).is_some())
                {
                    colors += 1;
                } else {
                    return false;
                }
            }
            (2..=3).contains(&lengths) && colors <= 1
        }
        _ => false,
    }
}

fn split_functions(s: &str) -> Option<Vec<(&str, &str)>> {
    let mut out = Vec::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        let open = rest.find('(')?;
        let name = rest[..open].trim();
        let mut depth = 0usize;
        let mut close = None;
        for (i, ch) in rest[open..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close?;
        if name.is_empty() || out.len() >= crate::filter::MAX_PRIMITIVES {
            return None;
        }
        out.push((name, &rest[open + 1..close]));
        rest = rest[close + 1..].trim_start();
    }
    Some(out)
}

/// Splits CSS arguments on whitespace outside parentheses.
fn split_css_tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, None);
    for (i, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if c.is_ascii_whitespace() && depth == 0 => {
                if let Some(st) = start.take() {
                    out.push(&s[st..i]);
                }
                continue;
            }
            _ => {}
        }
        if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

/// Parses a CSS `transform-origin` (one or two values; keywords or
/// lengths, in either order for keywords) into a point, resolving
/// percentages and keywords against `reference` (width, height). A third
/// (z) value is ignored. Returns `None` if the value is invalid.
fn parse_origin(value: &str, reference: (f32, f32)) -> Option<(f32, f32)> {
    let parts: Vec<&str> = value.split_ascii_whitespace().take(4).collect();
    let is_x_kw = |p: &str| matches!(p, "left" | "right");
    let is_y_kw = |p: &str| matches!(p, "top" | "bottom");
    let (x, y) = match parts.as_slice() {
        [] => return None,
        [one] if is_y_kw(one) => ("center", *one),
        [one] => (*one, "center"),
        [a, b, ..] if is_y_kw(a) || is_x_kw(b) => (*b, *a),
        [a, b, ..] => (*a, *b),
    };
    let axis = |v: &str, r: f32, start: &str, end: &str| -> Option<f32> {
        match v {
            "center" => Some(r / 2.0),
            _ if v == start => Some(0.0),
            _ if v == end => Some(r),
            _ => Length::parse(v).map(|l| l.resolve(16.0, r)).filter(|v| v.is_finite()),
        }
    };
    Some((
        axis(x, reference.0, "left", "right")?,
        axis(y, reference.1, "top", "bottom")?,
    ))
}

/// Applies `transform-origin` to a transform: `T(o) · t · T(-o)`.
fn with_origin(t: Transform, origin: Option<&str>, reference: (f32, f32), offset: (f32, f32)) -> Transform {
    let Some((ox, oy)) = origin.and_then(|v| parse_origin(v, reference)) else {
        return t;
    };
    let (ox, oy) = (ox + offset.0, oy + offset.1);
    if ox == 0.0 && oy == 0.0 {
        return t;
    }
    Transform::translate(ox, oy) * t * Transform::translate(-ox, -oy)
}

/// Parses `paint-order` (`normal`, or a permutation prefix of
/// `fill`/`stroke`/`markers`; omitted items follow in default order).
fn parse_paint_order(s: &str) -> Option<[u8; 3]> {
    if s.trim() == "normal" {
        return Some([0, 1, 2]);
    }
    let mut order: Vec<u8> = Vec::with_capacity(3);
    for word in s.split_ascii_whitespace() {
        let v = match word {
            "fill" => 0,
            "stroke" => 1,
            "markers" => 2,
            _ => return None,
        };
        if order.contains(&v) {
            return None;
        }
        order.push(v);
    }
    for v in 0..3u8 {
        if !order.contains(&v) {
            order.push(v);
        }
    }
    order.try_into().ok()
}

/// Parses a CSS angle (`45`, `45deg`, `0.5turn`, `1rad`, `50grad`) into degrees.
fn parse_angle(s: &str) -> Option<f32> {
    let s = s.trim();
    let (num, factor) = if let Some(v) = s.strip_suffix("deg") {
        (v, 1.0)
    } else if let Some(v) = s.strip_suffix("grad") {
        (v, 0.9)
    } else if let Some(v) = s.strip_suffix("rad") {
        (v, 180.0 / std::f32::consts::PI)
    } else if let Some(v) = s.strip_suffix("turn") {
        (v, 360.0)
    } else {
        (s, 1.0)
    };
    parse_single_number(num).map(|n| n * factor).filter(|v| v.is_finite())
}

/// Maximum nesting of patterns (a pattern whose content uses a pattern …).
const MAX_PATTERN_NESTING: usize = 4;

/// Budget spends between polls of `RenderOptions::cancel` while building.
const CANCEL_CHECK_VISITS: u32 = 256;

/// Maximum number of clip shapes, copies of per-child clips included, in one
/// resolved `clip-path`. Clipped children of a `<clipPath>` that reference
/// further clipped clip paths would otherwise multiply without bound.
const MAX_CLIP_SHAPES: usize = 1 << 16;

/// Number of shapes in a clip tree.
fn clip_size(c: &ClipPath) -> usize {
    let own = c
        .shapes
        .iter()
        .map(|s| 1usize.saturating_add(s.clip.as_deref().map_or(0, clip_size)))
        .fold(0usize, usize::saturating_add);
    own.saturating_add(c.clip.as_deref().map_or(0, clip_size))
}

/// Sniffs SVG content in a `data:` URI without a media type: gzip data, or
/// markup with an `<svg` tag in its first KiB.
fn looks_like_svg(data: &[u8]) -> bool {
    if data.starts_with(&[0x1f, 0x8b]) {
        return true;
    }
    let head = &data[..data.len().min(1024)];
    let text = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    text.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'<') && text.windows(4).any(|w| w == b"<svg")
}

/// Whether a `data:` URI declares the `image/svg+xml` media type (read
/// without decoding its payload).
fn declares_svg(href: &str) -> bool {
    href.trim()
        .strip_prefix("data:")
        .and_then(|rest| rest.split([',', ';']).next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("image/svg+xml"))
}

/// Maximum nesting of `feImage` content (an `feImage` showing an element
/// whose own filter uses `feImage` …). Each filter renders at most
/// `filter::MAX_FE_IMAGES` images, so this bounds the sub-renders at 16.
const MAX_FE_IMAGE_NESTING: usize = 2;

/// Maximum nesting of masks (a mask whose content is itself masked …).
const MAX_MASK_NESTING: usize = 8;

/// Maximum number of distinct resolved gradients kept in the builder cache.
const MAX_CACHED_GRADIENTS: usize = 4096;

/// Maximum number of basic shapes (`rect`, `circle`, `ellipse`, `line`)
/// whose geometry a document keeps to give them stable [`PathId`]s; later
/// ones get a new id on every flatten. About 400 bytes each at most.
const MAX_CACHED_SHAPES: usize = 1 << 16;

/// Gradient stops beyond this count are ignored (a 256-entry color ramp
/// cannot show more detail, and it bounds per-paint work).
pub const MAX_GRADIENT_STOPS: usize = 1024;

/// A request to outline a run of text, passed to a [`GlyphOutliner`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct TextRequest<'a> {
    /// The text (whitespace already collapsed).
    pub text: &'a str,
    /// The CSS `font-family` value, verbatim (e.g. `"Inter, sans-serif"`).
    pub font_family: &'a str,
    /// Font size in user units.
    pub font_size: f32,
    /// Numeric font weight (100..=900).
    pub font_weight: u16,
    /// Italic / oblique.
    pub italic: bool,
    /// The text is one right-to-left bidi run (an odd embedding level from
    /// [`GlyphOutliner::bidi_levels`]), still in logical order. Shape it
    /// right to left; the outline still runs from the origin to the right
    /// (`+advance`).
    pub rtl: bool,
    /// Horizontal, or vertical (`writing-mode: vertical-rl` and friends)
    /// with the glyph orientation to use.
    pub orientation: TextOrientation,
}

/// Maximum characters laid out for one `<text>` element (more are dropped)
/// or one [`TextRequest::layout`] / [`VectorScene::push_text`] call (more
/// are an [`SvgError::TextTooLong`]), counted after whitespace collapsing.
pub const MAX_TEXT_CHARS: usize = 1 << 20;

impl<'a> TextRequest<'a> {
    /// A request for `text` in `font_family` at `font_size` user units,
    /// with weight 400, upright, left-to-right and horizontal.
    ///
    /// ```
    /// use svg_flat::{TextOrientation, TextRequest};
    ///
    /// let req = TextRequest::new("Revenue", "Inter, sans-serif", 12.0).weight(700);
    /// assert_eq!(req.font_weight, 700);
    /// assert!(!req.italic && !req.rtl);
    /// assert_eq!(req.orientation, TextOrientation::Horizontal);
    /// ```
    #[must_use]
    pub fn new(text: &'a str, font_family: &'a str, font_size: f32) -> Self {
        TextRequest {
            text,
            font_family,
            font_size,
            font_weight: 400,
            italic: false,
            rtl: false,
            orientation: TextOrientation::Horizontal,
        }
    }

    /// Sets the numeric font weight, clamped to 100..=900.
    #[must_use]
    pub fn weight(mut self, weight: u16) -> Self {
        self.font_weight = weight.clamp(100, 900);
        self
    }

    /// Sets italic / oblique.
    #[must_use]
    pub fn italic(mut self, italic: bool) -> Self {
        self.italic = italic;
        self
    }

    /// Sets right-to-left. For [`layout`](Self::layout) and
    /// [`VectorScene::push_text`] this is the paragraph's base direction
    /// (`direction: rtl`); the outliner then gets one request per bidi run.
    #[must_use]
    pub fn rtl(mut self, rtl: bool) -> Self {
        self.rtl = rtl;
        self
    }

    /// Sets the orientation. For [`layout`](Self::layout) and
    /// [`VectorScene::push_text`], `Mixed` and `Upright` lay the text out
    /// vertically (`writing-mode: vertical-rl`) along +y.
    #[must_use]
    pub fn orientation(mut self, orientation: TextOrientation) -> Self {
        self.orientation = orientation;
        self
    }

    /// Lays the text out through `outliner` exactly as a `<text>` element
    /// with the same font properties, `direction`, `writing-mode` and
    /// `text-anchor` (at x = y = 0) would be, without parsing a document.
    /// Use it to measure labels: `advance` is the laid-out width (height
    /// for vertical text) and `path.bounds()` the ink box.
    ///
    /// As in `<text>`, tabs and line breaks become spaces, runs of spaces
    /// collapse to one and leading and trailing spaces are dropped; the
    /// paragraph is split into bidi runs with
    /// [`GlyphOutliner::bidi_levels`], each run is outlined on its own
    /// (in logical order, with its direction) and the runs are placed in
    /// visual order. A run the outliner can't shape is skipped, and a
    /// non-finite advance counts as zero. A `font_size` that is not finite
    /// and positive gives an empty outline without calling the outliner.
    ///
    /// The outline's path is in user units with the anchor point at the
    /// origin and y pointing down.
    ///
    /// # Errors
    ///
    /// [`SvgError::TextTooLong`] when the collapsed text has more than
    /// [`MAX_TEXT_CHARS`] characters.
    ///
    /// ```
    /// use svg_flat::{GlyphOutliner, Path, TextAnchor, TextOutline, TextRequest};
    ///
    /// /// Every character is a box half an em wide.
    /// struct Boxes;
    /// impl GlyphOutliner for Boxes {
    ///     fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
    ///         let em = req.font_size;
    ///         let mut path = Path::new();
    ///         for i in 0..req.text.chars().count() {
    ///             path.extend(&Path::rect(i as f32 * em / 2.0, -em * 0.7, em * 0.4, em * 0.7, 0.0, 0.0));
    ///         }
    ///         let mut out = TextOutline::default();
    ///         out.advance = req.text.chars().count() as f32 * em / 2.0;
    ///         out.path = path;
    ///         Some(out)
    ///     }
    /// }
    ///
    /// let req = TextRequest::new("  1,250  ", "sans-serif", 10.0);
    /// let start = req.layout(&Boxes, TextAnchor::Start)?;
    /// assert_eq!(start.advance, 25.0); // "1,250": five boxes of 5 units
    /// let end = req.layout(&Boxes, TextAnchor::End)?;
    /// assert_eq!(end.path.bounds().map(|r| r.x0), Some(-25.0));
    /// # Ok::<(), svg_flat::SvgError>(())
    /// ```
    pub fn layout(&self, outliner: &dyn GlyphOutliner, anchor: TextAnchor) -> Result<TextOutline, SvgError> {
        let (runs, advance) = text::layout_request(outliner, self, anchor)?;
        Ok(TextOutline {
            path: concat_paths(&runs),
            advance,
        })
    }
}

/// The paths joined into one.
fn concat_paths(paths: &[Path]) -> Path {
    let mut out = Path::new();
    for p in paths {
        out.extend(p);
    }
    out
}

/// Where laid-out text sits relative to its anchor point (SVG
/// `text-anchor`): in left-to-right text, `Start` puts the point at the
/// left end, in right-to-left text at the right end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TextAnchor {
    /// The text starts at the anchor point.
    #[default]
    Start,
    /// The text is centred on the anchor point.
    Middle,
    /// The text ends at the anchor point.
    End,
}

/// How a [`TextRequest`] is laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TextOrientation {
    /// Horizontal text: outlines start at the origin on the alphabetic
    /// baseline and advance along +x. Sideways glyphs in vertical text are
    /// requested this way and rotated by svg-flat.
    Horizontal,
    /// Vertical text, `text-orientation: mixed`: the host sets each glyph
    /// upright or sideways by its Unicode vertical orientation (UAX #50).
    /// Outlines start at the origin, are centred on the vertical line
    /// x = 0, and advance along +y (y down); `advance` is vertical.
    Mixed,
    /// Vertical text with every glyph upright; laid out like `Mixed`.
    Upright,
}

/// Glyph outlines for a run of text.
#[derive(Clone, Debug, PartialEq, Default)]
#[non_exhaustive]
pub struct TextOutline {
    /// Outlines in user units, with the origin at the start of the baseline
    /// and y pointing down.
    pub path: Path,
    /// Horizontal advance of the whole run in user units.
    pub advance: f32,
}

/// Pluggable text shaping. Implement this with e.g. `cosmic-text`,
/// `rustybuzz` + `ttf-parser`, or a host engine's font system to render
/// `<text>` elements without svg-flat bundling any font code.
///
/// svg-flat embeds no Unicode tables. The two provided methods ask the host
/// for the Unicode answers its shaper already has; their defaults treat
/// every `char` as its own cluster and all text as left-to-right.
///
/// * [`grapheme_boundaries`](GlyphOutliner::grapheme_boundaries): with
///   `unicode-segmentation`, return
///   `text.grapheme_indices(true).map(|(i, _)| i).collect()`. cosmic-text
///   and rustybuzz hosts can return the starts of the shaper's clusters
///   instead.
/// * [`bidi_levels`](GlyphOutliner::bidi_levels): with `unicode-bidi`, build
///   `BidiInfo::new(text, Some(Level::rtl() or Level::ltr()))` and return
///   one `level.number()` per `char` (its `levels` are per byte: take the
///   level at each `char_indices` offset). cosmic-text depends on
///   `unicode-bidi` too, so the crate is usually already in the build.
///
/// The answers are untrusted: out-of-range, unsorted or duplicate
/// boundaries are dropped, levels are clamped to 125, and a level list of
/// the wrong length is ignored.
pub trait GlyphOutliner {
    /// Returns outlines for `request`, or `None` if the text can't be shaped.
    fn outline(&self, request: &TextRequest<'_>) -> Option<TextOutline>;

    /// Byte offsets in `text` where extended grapheme clusters start (UAX
    /// #29). `0` and `text.len()` may be included or not. svg-flat never
    /// shapes or positions a cluster's characters apart.
    ///
    /// The default makes every `char` its own cluster.
    fn grapheme_boundaries(&self, text: &str) -> Vec<usize> {
        text.char_indices().map(|(i, _)| i).collect()
    }

    /// Resolved bidi embedding levels (UAX #9), one per `char` of the
    /// paragraph `text`, whose base direction is right-to-left when `rtl` is
    /// set. `text` may contain explicit embedding, override and isolate
    /// controls (U+202A..U+202E, U+2066..U+2069) that svg-flat inserted for
    /// `unicode-bidi`; give them any level.
    ///
    /// The default returns level 0 (left-to-right) for everything, so no
    /// text is reordered.
    fn bidi_levels(&self, text: &str, rtl: bool) -> Vec<u8> {
        let _ = rtl;
        vec![0; text.chars().count()]
    }
}

// Constructors for scene types (they are `#[non_exhaustive]`, so code
// outside this crate builds them through these).

impl VectorScene {
    /// A scene of `width × height` pixels with the given commands.
    ///
    /// The list is not checked against the limits (the rasterizer enforces
    /// them when rendering), but it counts towards them for commands added
    /// later with [`push_fill`](Self::push_fill) and friends.
    #[must_use]
    pub fn new(width: u32, height: u32, commands: Vec<SceneCommand>) -> Self {
        let mut scene = VectorScene {
            width,
            height,
            commands,
            limits: RenderLimits::default(),
            open_layers: 0,
            used: 0,
        };
        scene.recount();
        scene
    }
}

impl FillCommand {
    /// An anti-aliased fill.
    pub fn new(path: impl Into<Arc<Path>>, transform: Transform, paint: Paint, rule: FillRule) -> Self {
        FillCommand {
            path: path.into(),
            transform,
            paint,
            rule,
            anti_alias: true,
        }
    }
}

impl StrokeCommand {
    /// An anti-aliased stroke.
    pub fn new(path: impl Into<Arc<Path>>, transform: Transform, paint: Paint, style: StrokeStyle) -> Self {
        StrokeCommand {
            path: path.into(),
            transform,
            paint,
            style,
            anti_alias: true,
        }
    }
}

impl ImageCommand {
    /// A smoothly sampled image placed by `transform` (image pixels → device).
    #[must_use]
    pub fn new(image: Arc<Pixmap>, transform: Transform) -> Self {
        ImageCommand {
            image,
            transform,
            smooth: true,
        }
    }
}

impl LayerCommand {
    /// A layer with `opacity` and no clip, mask, filter or blending.
    #[must_use]
    pub fn new(opacity: f32) -> Self {
        LayerCommand {
            opacity,
            clip: None,
            mask: None,
            blend: BlendMode::Normal,
            filter: None,
        }
    }
}

impl ClipPath {
    /// The union of `shapes`.
    #[must_use]
    pub fn new(shapes: Vec<ClipShape>) -> Self {
        ClipPath { shapes, clip: None }
    }
}

impl ClipShape {
    /// A clip shape.
    pub fn new(path: impl Into<Arc<Path>>, transform: Transform, rule: FillRule) -> Self {
        ClipShape {
            path: path.into(),
            transform,
            rule,
            clip: None,
        }
    }
}

impl Mask {
    /// A mask rendered from `commands`, without a region or nested mask.
    #[must_use]
    pub fn new(kind: MaskKind, commands: Vec<SceneCommand>) -> Self {
        Mask {
            kind,
            region: None,
            commands,
            mask: None,
            linear_rgb: false,
        }
    }
}

impl PatternPaint {
    /// A fully opaque pattern.
    pub fn new(tile: Rect, transform: Transform, commands: impl Into<Arc<[SceneCommand]>>) -> Self {
        PatternPaint {
            tile,
            transform,
            commands: commands.into(),
            opacity: 1.0,
        }
    }
}

impl GradientStop {
    /// A stop at `offset` (0..=1).
    #[must_use]
    pub fn new(offset: f32, color: Color) -> Self {
        GradientStop { offset, color }
    }
}

impl LinearGradient {
    /// A padded, untransformed, opaque linear gradient.
    pub fn new(x1: f32, y1: f32, x2: f32, y2: f32, stops: impl Into<Arc<[GradientStop]>>) -> Self {
        LinearGradient {
            x1,
            y1,
            x2,
            y2,
            stops: stops.into(),
            spread: SpreadMethod::Pad,
            transform: Transform::IDENTITY,
            opacity: 1.0,
            linear_rgb: false,
        }
    }
}

impl RadialGradient {
    /// A padded, untransformed, opaque radial gradient with the focal point
    /// at the center.
    pub fn new(cx: f32, cy: f32, r: f32, stops: impl Into<Arc<[GradientStop]>>) -> Self {
        RadialGradient {
            cx,
            cy,
            r,
            fx: cx,
            fy: cy,
            fr: 0.0,
            stops: stops.into(),
            spread: SpreadMethod::Pad,
            transform: Transform::IDENTITY,
            opacity: 1.0,
            linear_rgb: false,
        }
    }
}

impl TextOutline {
    /// Outlines (origin at the start of the baseline, y down) and advance.
    #[must_use]
    pub fn new(path: Path, advance: f32) -> Self {
        TextOutline { path, advance }
    }
}

// ----------------------------------------------------------------------------
// Builder
// ----------------------------------------------------------------------------

/// An element whose bounding box waits for its children's boxes.
struct BboxFrame {
    id: NodeId,
    depth: usize,
    kind: BboxKind,
}

enum BboxKind {
    /// Union of the element children from index `next` on; `pending` is
    /// the child whose box is being computed.
    Group {
        next: usize,
        pending: Option<NodeId>,
        acc: Option<Rect>,
    },
    /// `<use>`: the target's box mapped by `xform`.
    Use {
        target: NodeId,
        xform: Transform,
        entered: bool,
        result: Option<Rect>,
    },
}

/// Pending work of the iterative scene walk ([`Builder::run`]).
enum Task {
    /// Render one element with its parent's computed style.
    Node {
        id: NodeId,
        parent: Rc<Style>,
        t: Transform,
        vp: Viewport,
        depth: usize,
    },
    /// Render the element children of `parent` from index `next` on.
    Children {
        parent: NodeId,
        next: usize,
        style: Rc<Style>,
        t: Transform,
        vp: Viewport,
        depth: usize,
    },
    /// Close a layer opened by the element being rendered.
    PopLayer,
    /// Leave a `<use>` instance.
    PopUse,
}

#[derive(Clone, Copy, Debug)]
struct Viewport {
    w: f32,
    h: f32,
}

impl Viewport {
    fn diag(&self) -> f32 {
        ((self.w * self.w + self.h * self.h) / 2.0).sqrt()
    }
}

/// A `text-decoration` declared on a text content element. It applies to
/// the element's text and its descendants', drawn with the declaring
/// element's paint and font size.
#[derive(Clone, Debug)]
struct Decoration {
    node: NodeId,
    /// [`UNDERLINE`] | [`OVERLINE`] | [`LINE_THROUGH`].
    lines: u8,
    /// The declaring element's style (with no decorations of its own).
    style: Style,
}

const UNDERLINE: u8 = 1;
const OVERLINE: u8 = 2;
const LINE_THROUGH: u8 = 4;

/// Decorations kept per text run; deeper declarations are ignored.
const MAX_DECORATIONS: usize = 32;

/// Glyph orientation in vertical text.
#[derive(Clone, Copy, Debug, PartialEq)]
enum GlyphOrientation {
    Mixed,
    Upright,
    Sideways,
}

/// `unicode-bidi` (not inherited).
#[derive(Clone, Copy, Debug, PartialEq)]
enum UnicodeBidi {
    Normal,
    Embed,
    Isolate,
    Override,
    IsolateOverride,
    Plaintext,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Anchor {
    Start,
    Middle,
    End,
}

#[derive(Clone, Debug)]
struct Style {
    fill: SpecPaint,
    fill_opacity: f32,
    fill_rule: FillRule,
    stroke: SpecPaint,
    stroke_width: f32,
    stroke_opacity: f32,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    /// Normalized dash pattern (even length, positive sum) or empty.
    dash: Arc<[f32]>,
    dash_offset: f32,
    visible: bool,
    color: Color,
    clip_rule: FillRule,
    font_family: Arc<str>,
    font_size: f32,
    font_weight: u16,
    italic: bool,
    anchor: Anchor,
    /// `direction: rtl`.
    rtl: bool,
    unicode_bidi: UnicodeBidi,
    /// Total `baseline-shift` of the text content element and its text
    /// ancestors, in user units, positive toward the over side.
    baseline_shift: f32,
    /// A vertical `writing-mode` (used from the `<text>` element).
    vertical: bool,
    /// `text-orientation` / `glyph-orientation-vertical`.
    orientation: GlyphOrientation,
    /// `text-decoration`s of the element and its text ancestors.
    decorations: Arc<[Decoration]>,
    /// `marker-start`, `marker-mid`, `marker-end` targets (`url(...)` value).
    markers: [Option<Arc<str>>; 3],
    /// `paint-order` as indices: 0 = fill, 1 = stroke, 2 = markers.
    paint_order: [u8; 3],
    /// `shape-rendering` allows anti-aliasing.
    anti_alias: bool,
    letter_spacing: f32,
    word_spacing: f32,
    /// `image-rendering` allows smoothing.
    smooth_images: bool,
    /// Fill and stroke of the context element (SVG 2 `context-fill` /
    /// `context-stroke`): the nearest `<use>` ancestor or the shape a marker
    /// is drawn on.
    context: Option<Rc<[ContextPaint; 2]>>,
}

/// One paint of a context element. A paint server is resolved in the
/// context element's user space and against its bounding box, so those are
/// kept with it.
#[derive(Clone, Debug)]
struct ContextPaint {
    /// Never a context paint itself.
    spec: SpecPaint,
    transform: Transform,
    bbox: Option<Rect>,
    vp: Viewport,
}

impl Style {
    /// Replaces a context paint by the context element's color (`none`
    /// without a context element, as in resvg and browsers). A context paint
    /// server stays a context paint and is resolved when drawing.
    fn resolve_context(&self, v: SpecPaint) -> SpecPaint {
        let slot = match v {
            SpecPaint::ContextFill => 0,
            SpecPaint::ContextStroke => 1,
            v => return v,
        };
        match self.context.as_deref().map(|c| &c[slot].spec) {
            Some(SpecPaint::Url(..)) => v,
            Some(spec) => spec.clone(),
            None => SpecPaint::None,
        }
    }

    /// Makes this element's (already cascaded) fill and stroke the context
    /// for its descendants: `transform` is its user space and `bbox` (only
    /// needed for paint servers) its bounding box there. `currentColor` is
    /// frozen to this element's color.
    fn set_context(&mut self, transform: Transform, vp: Viewport, bbox: impl Fn() -> Option<Rect>) {
        let mut bbox_cache = None;
        let mut entry = |p: &SpecPaint| match (p, self.context.as_deref()) {
            // Inherited from an outer context element: keep its space.
            (SpecPaint::ContextFill, Some(c)) => c[0].clone(),
            (SpecPaint::ContextStroke, Some(c)) => c[1].clone(),
            _ => ContextPaint {
                spec: match p {
                    SpecPaint::CurrentColor => SpecPaint::Color(self.color),
                    SpecPaint::ContextFill | SpecPaint::ContextStroke => SpecPaint::None,
                    p => p.clone(),
                },
                transform,
                bbox: if matches!(p, SpecPaint::Url(..)) {
                    *bbox_cache.get_or_insert_with(&bbox)
                } else {
                    None
                },
                vp,
            },
        };
        let paints = [entry(&self.fill), entry(&self.stroke)];
        self.context = Some(Rc::new(paints));
    }

    fn initial(color: Color) -> Style {
        Style {
            fill: SpecPaint::Color(Color::BLACK),
            fill_opacity: 1.0,
            fill_rule: FillRule::NonZero,
            stroke: SpecPaint::None,
            stroke_width: 1.0,
            stroke_opacity: 1.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
            dash: Arc::from([]),
            dash_offset: 0.0,
            visible: true,
            color,
            clip_rule: FillRule::NonZero,
            font_family: Arc::from("sans-serif"),
            font_size: 16.0,
            font_weight: 400,
            italic: false,
            anchor: Anchor::Start,
            rtl: false,
            unicode_bidi: UnicodeBidi::Normal,
            baseline_shift: 0.0,
            vertical: false,
            orientation: GlyphOrientation::Mixed,
            decorations: Arc::from(Vec::new()),
            markers: [None, None, None],
            paint_order: [0, 1, 2],
            anti_alias: true,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            smooth_images: true,
            context: None,
        }
    }
}

/// The lines of a `text-decoration` value; other keywords (style, color)
/// are ignored.
fn parse_text_decoration(v: &str) -> u8 {
    v.split_ascii_whitespace()
        .map(|t| match t {
            "underline" => UNDERLINE,
            "overline" => OVERLINE,
            "line-through" => LINE_THROUGH,
            _ => 0,
        })
        .fold(0, |a, b| a | b)
}

fn parse_opacity(v: &str) -> Option<f32> {
    let v = v.trim();
    let n = if let Some(p) = v.strip_suffix('%') {
        parse_single_number(p)? / 100.0
    } else {
        parse_single_number(v)?
    };
    Some(n.clamp_safe(0.0, 1.0))
}

fn parse_font_size(v: &str, parent: f32) -> Option<f32> {
    let named = match v.trim() {
        "xx-small" => Some(9.0),
        "x-small" => Some(10.0),
        "small" => Some(13.0),
        "medium" => Some(16.0),
        "large" => Some(18.0),
        "x-large" => Some(24.0),
        "xx-large" => Some(32.0),
        "larger" => Some(parent * 1.2),
        "smaller" => Some(parent / 1.2),
        _ => None,
    };
    let size = named.or_else(|| Length::parse(v).map(|l| l.resolve(parent, parent)))?;
    if size.is_finite() && size >= 0.0 {
        Some(size)
    } else {
        None
    }
}

/// Element names that can be rendered.
const SHAPES: &[&str] = &["path", "rect", "circle", "ellipse", "line", "polyline", "polygon"];

fn is_renderable(name: &str) -> bool {
    SHAPES.contains(&name) || matches!(name, "g" | "a" | "switch" | "svg" | "use" | "text" | "image")
}

/// A shared, resolved list of gradient stops.
type StopList = Arc<[GradientStop]>;

struct Builder<'d, 'o> {
    options: RenderOptions<'o>,
    /// Nesting of SVG documents rendered as images (only one level allowed).
    image_depth: usize,
    /// Nesting of `feImage` content (capped at `MAX_FE_IMAGE_NESTING`).
    fe_image_depth: usize,
    /// Images resolved per `<image>` / `feImage` node in this build, so
    /// every `<use>` instance of a node costs O(1) whatever its `href` length.
    image_nodes: HashMap<NodeId, Option<ImageSource>>,
    /// Images resolved in this build keyed by their URI's length and hash
    /// (computed once per node), so identical `data:` URIs on different
    /// nodes are decoded (and charged to `image_bytes_left`) once. The
    /// node names the `href`, compared on a hit to rule out collisions.
    image_uris: HashMap<(usize, u64), (NodeId, Option<ImageSource>)>,
    /// Remaining decoded-image budget (`RenderLimits::max_image_bytes`).
    image_bytes_left: usize,
    doc: &'d SvgDocument,
    outliner: Option<&'o dyn GlyphOutliner>,
    commands: Vec<SceneCommand>,
    use_stack: Vec<NodeId>,
    clip_stack: Vec<NodeId>,
    /// Clip shapes (clones included) emitted for the clip being built;
    /// capped by `MAX_CLIP_SHAPES`.
    clip_shapes: usize,
    mask_stack: Vec<NodeId>,
    marker_stack: Vec<NodeId>,
    pattern_stack: Vec<NodeId>,
    /// Depth of the element most recently entered (used to bound recursion
    /// for content rendered from paint servers).
    cur_depth: usize,
    /// Rendered pattern content keyed by (content owner, content transform).
    pattern_cache: HashMap<(NodeId, [u64; 6]), Arc<[SceneCommand]>>,
    current_color: Color,
    /// Root viewport size (for `transform-origin` percentages).
    root_size: (f32, f32),
    languages: &'o [&'o str],
    /// Remaining element visits (rendering, bounding boxes, clips).
    budget: Cell<usize>,
    /// Budget spends so far (drives cancellation polling).
    ticks: Cell<u32>,
    /// Set when the host's cancellation flag stopped the build.
    cancelled: Cell<bool>,
    /// Remaining fill/stroke commands that may be emitted.
    draw_budget: usize,
    max_depth: usize,
}

/// Per-document caches shared by every flatten of a document, so repeated
/// renders (animation frames, GPU re-uploads) reuse parsed geometry and
/// resolved gradient stops, and their [`PathId`]s and [`GradientId`]s stay
/// stable.
///
/// Only work that does not depend on the render is cached: geometry of
/// `path` / `polyline` / `polygon` (no units), stops per (owner,
/// current color) and decoded `data:` images. Basic shapes (`rect`,
/// `circle`, `ellipse`, `line`) may use viewport units, so they are built
/// on every flatten and the cache only keeps the last `Arc` per node to
/// hand out again while the geometry is unchanged (stable [`PathId`]s).
/// An entry is stored only once it is complete, so a cancelled or
/// budget-limited build never leaves a wrong entry behind. Memory is
/// bounded: one path per node (`max_nodes`), at most
/// [`MAX_CACHED_SHAPES`] basic shapes and `MAX_CACHED_GRADIENTS` stop
/// lists, raster images within the
/// `max_image_bytes` of the build that decoded them, and nested SVG
/// documents within the nested-parse allowance ([`NestedAllowance`]).
#[derive(Default)]
pub(crate) struct DocCache {
    paths: OnceLock<Box<[PathSlot]>>,
    shapes: Mutex<HashMap<NodeId, Arc<Path>>>,
    stops: Mutex<HashMap<(NodeId, Color), Option<StopList>>>,
    images: Mutex<ImageCache>,
    /// Unset until the first nested SVG image is parsed.
    nested: Mutex<Option<NestedAllowance>>,
}

/// What every build of a document may still spend, over the document's
/// lifetime, on decoding and parsing SVG documents nested as `data:`
/// images: in total a quarter of its `max_input_bytes`
/// ([`NESTED_INPUT_SHARE`]) of decoded text (or of parsed size, when
/// larger), not a fresh `max_input_bytes` per distinct URI, and one
/// `max_css_work` of stylesheet matching between them, not one each.
///
/// Each parse takes a grant of half what is left and returns the unused
/// part, so a failing document cannot starve the ones after it. Parsed
/// documents are always kept in the [`DocCache`] (the allowance bounds
/// them), so later builds never parse them again.
#[derive(Clone, Copy)]
struct NestedAllowance {
    input: usize,
    css_work: usize,
}

/// A part of the [`NestedAllowance`] taken by one nested parse.
#[derive(Clone, Copy)]
struct NestedGrant {
    input: usize,
    css_work: usize,
}

/// The nested-parse allowance of a document is its `max_input_bytes`
/// divided by this (16 MiB by default; the first nested document may use
/// half of it).
const NESTED_INPUT_SHARE: usize = 4;

/// Parsed bytes per node a nested document may use (node, children,
/// properties and parent links take about 110; this also covers the
/// transient per-node tables of the cascade). Bounds the node count of a
/// nested parse by its byte grant.
const NESTED_NODE_BYTES: usize = 256;

/// Estimated heap bytes a parsed document holds: its nodes, names,
/// attribute and text strings, computed properties and ids. O(nodes +
/// attributes).
fn document_bytes(doc: &SvgDocument) -> usize {
    use crate::xml::{Attribute, Node, NodeKind};
    use std::mem::size_of;
    let per_node = size_of::<Node>() + size_of::<Vec<crate::style::Decl>>() + size_of::<NodeId>();
    let mut n = doc.nodes.len().saturating_mul(per_node);
    for node in &doc.nodes {
        n = n.saturating_add(node.children.len().saturating_mul(size_of::<NodeId>()));
        match &node.kind {
            NodeKind::Element { name, attrs } => {
                n = n
                    .saturating_add(name.len())
                    .saturating_add(attrs.len().saturating_mul(size_of::<Attribute>()));
                for a in attrs {
                    n = n.saturating_add(a.name.len()).saturating_add(a.value.len());
                }
            }
            NodeKind::Text(t) => n = n.saturating_add(t.len()),
        }
    }
    for list in &doc.props {
        n = n.saturating_add(list.len().saturating_mul(size_of::<crate::style::Decl>()));
        // Values shared by many nodes (stylesheet declarations) come from
        // the `<style>` text, already counted; per-node copies are not.
        for (_, v) in list {
            if Arc::strong_count(v) == 1 {
                n = n.saturating_add(v.len());
            }
        }
    }
    for k in doc.ids.keys() {
        n = n.saturating_add(k.len()).saturating_add(size_of::<(String, NodeId)>());
    }
    n
}

/// Decoded `data:` images shared by every build of a document, keyed by
/// the URI's length and hash (an entry names the node whose `href` it
/// came from, so a hash collision is detected by comparing the text).
/// Holds at most the `max_image_bytes` of the build that stored them.
#[derive(Default)]
struct ImageCache {
    map: HashMap<(usize, u64), (NodeId, ImageSource)>,
    bytes: usize,
}

/// Decoded bytes an image source holds (nested documents count their
/// parsed size; their own images are cached by the nested document).
fn image_source_bytes(source: &ImageSource) -> usize {
    match source {
        ImageSource::Raster(p) => (p.width() as usize)
            .saturating_mul(p.height() as usize)
            .saturating_mul(4),
        ImageSource::Svg(_, bytes) => *bytes,
    }
}

/// The cache key of a `data:` URI: its length and a hash of its text.
fn uri_key(href: &str) -> (usize, u64) {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    (
        href.len(),
        BuildHasherDefault::<DefaultHasher>::default().hash_one(href),
    )
}

/// Cached geometry of one node: unset until first use, `None` when the
/// element has no valid geometry.
type PathSlot = OnceLock<Option<Arc<Path>>>;

impl std::fmt::Debug for DocCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DocCache")
    }
}

impl DocCache {
    /// The cache slot of node `id` (`None` for an out-of-range id).
    fn path_slot(&self, doc: &SvgDocument, id: NodeId) -> Option<&PathSlot> {
        self.paths
            .get_or_init(|| (0..doc.node_count()).map(|_| OnceLock::new()).collect())
            .get(id)
    }

    /// `path`, as the `Arc` handed out for node `id` last time when the
    /// geometry is unchanged, so its [`PathId`] stays stable across
    /// flattens.
    fn shape(&self, id: NodeId, path: Path) -> Arc<Path> {
        let mut map = self.shapes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = map.get(&id)
            && **cached == path
        {
            return Arc::clone(cached);
        }
        let path = Arc::new(path);
        if map.len() < MAX_CACHED_SHAPES || map.contains_key(&id) {
            map.insert(id, Arc::clone(&path));
        }
        path
    }

    fn stops(&self, key: (NodeId, Color)) -> Option<Option<StopList>> {
        self.stops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned()
    }

    fn insert_stops(&self, key: (NodeId, Color), stops: Option<StopList>) {
        let mut map = self.stops.lock().unwrap_or_else(PoisonError::into_inner);
        if map.len() < MAX_CACHED_GRADIENTS {
            map.insert(key, stops);
        }
    }

    /// A previously decoded image with this exact `href` text, whose
    /// [`uri_key`] is `key`.
    fn image(&self, doc: &SvgDocument, key: (usize, u64), href: &str) -> Option<ImageSource> {
        let cache = self.images.lock().unwrap_or_else(PoisonError::into_inner);
        let (node, source) = cache.map.get(&key)?;
        (doc.href(*node) == Some(href)).then(|| source.clone())
    }

    /// Keeps a decoded image for later builds: rasters while the cache
    /// stays within `max_bytes` (the build's image budget), nested
    /// documents always (their [`NestedAllowance`] already bounds them).
    fn insert_image(&self, node: NodeId, key: (usize, u64), source: &ImageSource, max_bytes: usize) {
        let mut cache = self.images.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.map.contains_key(&key) {
            return;
        }
        if let ImageSource::Raster(_) = source {
            let bytes = image_source_bytes(source);
            if cache.bytes.saturating_add(bytes) > max_bytes {
                return;
            }
            cache.bytes += bytes;
        }
        cache.map.insert(key, (node, source.clone()));
    }

    /// Takes a grant from the document's nested-parse allowance: half of
    /// what is left of each part (rounded up), at most `input_cap` bytes.
    fn reserve_nested(&self, doc: &SvgDocument, input_cap: usize) -> NestedGrant {
        let mut nested = self.nested.lock().unwrap_or_else(PoisonError::into_inner);
        let left = nested.get_or_insert(NestedAllowance {
            input: doc.options.max_input_bytes / NESTED_INPUT_SHARE,
            css_work: doc.options.max_css_work,
        });
        let grant = NestedGrant {
            input: (left.input - left.input / 2).min(input_cap),
            css_work: left.css_work - left.css_work / 2,
        };
        left.input -= grant.input;
        left.css_work -= grant.css_work;
        grant
    }

    /// Settles a grant of which `used` was spent: returns the rest, or
    /// takes the excess from what is left.
    fn settle_nested(&self, grant: NestedGrant, used: NestedGrant) {
        let settle = |left: usize, grant: usize, used: usize| {
            if used <= grant {
                left.saturating_add(grant - used)
            } else {
                left.saturating_sub(used - grant)
            }
        };
        let mut nested = self.nested.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(left) = nested.as_mut() {
            left.input = settle(left.input, grant.input, used.input);
            left.css_work = settle(left.css_work, grant.css_work, used.css_work);
        }
    }
}

/// Flattens `doc` into `scene`, reusing its command allocation.
pub(crate) fn build_scene_into(
    scene: &mut VectorScene,
    doc: &SvgDocument,
    width: u32,
    height: u32,
    current_color: Color,
    options: &RenderOptions<'_>,
) {
    scene.limits = options.limits;
    scene.clear();
    scene.width = width;
    scene.height = height;
    let commands = std::mem::take(&mut scene.commands);
    scene.commands = build_commands(doc, width, height, current_color, options, 0, usize::MAX, commands).0;
    scene.recount();
}

/// Builds a scene; `image_depth` counts enclosing SVG `<image>` documents.
/// Builds at most `budget` element visits; also returns the decoded image
/// bytes the scene holds and the visits spent.
fn build_scene_at(
    doc: &SvgDocument,
    width: u32,
    height: u32,
    current_color: Color,
    options: &RenderOptions<'_>,
    image_depth: usize,
    budget: usize,
) -> (VectorScene, usize, usize) {
    let (commands, image_bytes, spent) = build_commands(
        doc,
        width,
        height,
        current_color,
        options,
        image_depth,
        budget,
        Vec::new(),
    );
    (
        VectorScene::new(width, height, commands).with_limits(options.limits),
        image_bytes,
        spent,
    )
}

/// Builds the commands of a scene into `commands` (empty, possibly with
/// capacity to reuse), visiting at most `budget` elements (and never more
/// than the document's `max_expanded_nodes`). Also returns the decoded
/// image bytes they hold and the visits spent.
#[expect(clippy::too_many_arguments, reason = "internal entry point shared by every build")]
fn build_commands(
    doc: &SvgDocument,
    width: u32,
    height: u32,
    current_color: Color,
    options: &RenderOptions<'_>,
    image_depth: usize,
    budget: usize,
    commands: Vec<SceneCommand>,
) -> (Vec<SceneCommand>, usize, usize) {
    let budget = doc.max_expanded().min(budget);
    let mut b = Builder {
        options: *options,
        image_depth,
        fe_image_depth: 0,
        image_nodes: HashMap::new(),
        image_uris: HashMap::new(),
        image_bytes_left: options.limits.max_image_bytes,
        doc,
        outliner: options.glyph_outliner,
        commands,
        use_stack: Vec::new(),
        clip_stack: Vec::new(),
        clip_shapes: 0,
        mask_stack: Vec::new(),
        marker_stack: Vec::new(),
        pattern_stack: Vec::new(),
        cur_depth: 0,
        pattern_cache: HashMap::new(),
        current_color,
        root_size: doc.view_box().map_or(doc.size(), |v| (v.width, v.height)),
        languages: options.languages,
        budget: Cell::new(budget),
        ticks: Cell::new(0),
        cancelled: Cell::new(false),
        draw_budget: options.limits.max_scene_commands,
        max_depth: doc.max_depth() + 8,
    };
    // A zero root `width` or `height` disables rendering (SVG 2 §8.2).
    if width > 0 && height > 0 && !doc.is_empty_viewport() {
        b.render_root(width as f32, height as f32, current_color);
    }
    if b.cancelled.get()
        || options
            .cancel
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    {
        // Cancelled: return no commands rather than a misleading partial scene.
        b.commands.clear();
    }
    let image_bytes = options.limits.max_image_bytes.saturating_sub(b.image_bytes_left);
    let spent = budget.saturating_sub(b.budget.get());
    (b.commands, image_bytes, spent)
}

impl<'d> Builder<'d, '_> {
    fn render_root(&mut self, w: f32, h: f32, color: Color) {
        let doc = self.doc;
        let root = doc.root();
        let (dw, dh) = doc.size();
        let vb = doc.view_box().unwrap_or(ViewBox {
            x: 0.0,
            y: 0.0,
            width: dw,
            height: dh,
        });
        let vp = Viewport {
            w: vb.width,
            h: vb.height,
        };
        // Conditional attributes apply to the root as to any element.
        if doc.prop(root, "display") == Some("none") || !self.conditions_pass(root) {
            return;
        }
        let ar = doc.aspect_ratio();
        // The root `transform` applies in the canvas, after the viewBox
        // mapping; as for any CSS box its origin defaults to the center.
        let root_t = self.transform_with_origin(root, (dw, dh), Some("50% 50%"));
        let t = if root_t.is_identity() || !(dw > 0.0 && dh > 0.0) {
            view_box_transform(&vb, ar, w, h)
        } else {
            let canvas = ViewBox {
                x: 0.0,
                y: 0.0,
                width: dw,
                height: dh,
            };
            view_box_transform(&canvas, ar, w, h) * root_t * view_box_transform(&vb, ar, dw, dh)
        };
        let style = self.cascade(&Style::initial(color), root, vp);
        let Some((pushed, _)) = self.begin_effects(root, &t, vp, false, 0) else {
            return;
        };
        let mut stack = Vec::new();
        if pushed {
            stack.push(Task::PopLayer);
        }
        stack.push(Task::Children {
            parent: root,
            next: 0,
            style: Rc::new(style),
            t,
            vp,
            depth: 1,
        });
        self.run(stack);
    }

    /// Evaluates conditional processing attributes (`requiredExtensions`,
    /// `systemLanguage`; `requiredFeatures` is obsolete and always true).
    fn conditions_pass(&self, id: NodeId) -> bool {
        let doc = self.doc;
        // svg-flat implements no extensions: any listed (or an empty list) fails.
        if doc.attr(id, "requiredExtensions").is_some() {
            return false;
        }
        match doc.attr(id, "systemLanguage") {
            None => true,
            Some(list) => list.split(',').map(str::trim).filter(|l| !l.is_empty()).any(|lang| {
                self.languages.iter().any(|user| {
                    // "en" matches "en" and "en-US"; "en-US" matches only itself.
                    let (lang, user) = (lang.to_ascii_lowercase(), user.to_ascii_lowercase());
                    user == lang
                        || user.strip_prefix(lang.as_str()).is_some_and(|r| r.starts_with('-'))
                        || lang.strip_prefix(user.as_str()).is_some_and(|r| r.starts_with('-'))
                })
            }),
        }
    }

    /// Consumes one unit of the element-visit budget; `false` when exhausted.
    ///
    /// Also polls the cancellation flag every [`CANCEL_CHECK_VISITS`]
    /// visits; once it is set the budget is exhausted so building stops
    /// promptly and the partial scene is discarded by the caller.
    fn spend(&self) -> bool {
        let ticks = self.ticks.get().wrapping_add(1);
        self.ticks.set(ticks);
        if ticks.is_multiple_of(CANCEL_CHECK_VISITS)
            && self
                .options
                .cancel
                .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            self.budget.set(0);
            self.cancelled.set(true);
        }
        match self.budget.get().checked_sub(1) {
            Some(b) => {
                self.budget.set(b);
                true
            }
            None => false,
        }
    }

    /// The element's `transform` (attribute or CSS property), applied
    /// around `transform-origin` (lengths or keywords; percentages refer to
    /// the root viewport, the SVG `view-box` reference box).
    fn transform_attr(&self, id: NodeId) -> Transform {
        let (vw, vh) = self.root_size;
        self.transform_with_origin(id, (vw, vh), None)
    }

    /// The `transform` of `id` about its `transform-origin` (resolved
    /// against `reference`, defaulting to `default_origin` or `0 0`).
    fn transform_with_origin(&self, id: NodeId, reference: (f32, f32), default_origin: Option<&str>) -> Transform {
        let doc = self.doc;
        let Some(t) = doc
            .prop(id, "transform")
            .or_else(|| doc.attr(id, "transform"))
            .and_then(Transform::parse)
        else {
            return Transform::IDENTITY;
        };
        with_origin(
            t,
            doc.prop(id, "transform-origin").or(default_origin),
            reference,
            (0.0, 0.0),
        )
    }

    fn length_attr(&self, id: NodeId, name: &str, font_size: f32, reference: f32) -> Option<f32> {
        self.doc
            .attr(id, name)
            .and_then(Length::parse)
            .map(|l| l.resolve(font_size, reference))
            .filter(|v| v.is_finite())
    }

    // Kept out of line so its locals don't enlarge the
    // `enter_node` frame (nested walks for paint servers, markers and masks).
    #[inline(never)]
    /// Pushes a layer for opacity, clip, mask, filter or blending if needed.
    /// Returns `None` if the element is invisible (opacity 0), else whether a
    /// layer was pushed and whether opacity was folded into the paint (the
    /// caller then applies it per paint).
    fn begin_effects(
        &mut self,
        id: NodeId,
        t: &Transform,
        vp: Viewport,
        fold_opacity: bool,
        depth: usize,
    ) -> Option<(bool, bool)> {
        let opacity = self.doc.prop(id, "opacity").and_then(parse_opacity).unwrap_or(1.0);
        if opacity <= 0.0 {
            return None;
        }
        let clip = self
            .doc
            .prop(id, "clip-path")
            .and_then(parse_url)
            .and_then(|(target, _)| self.doc.resolve_fragment(target))
            .filter(|&c| self.doc.name(c) == "clipPath")
            .map(|c| self.build_clip(c, id, t, vp));
        let mask = self
            .doc
            .prop(id, "mask")
            .and_then(parse_url)
            .and_then(|(target, _)| self.doc.resolve_fragment(target))
            .filter(|&m| self.doc.name(m) == "mask")
            .map(|m| Box::new(self.build_mask(m, id, t, vp, depth)));
        let blend = self
            .doc
            .prop(id, "mix-blend-mode")
            .and_then(BlendMode::parse)
            .unwrap_or_default();
        let isolate = self.doc.prop(id, "isolation").map(str::trim) == Some("isolate");
        let filter = match self.doc.prop(id, "filter") {
            Some(v) => self.build_filter(id, v, t, vp, depth)?.map(Box::new),
            None => None,
        };
        // Blending needs the element composited as one group, and opacity
        // applies after a filter, so neither can fold it into the paint.
        let fold_opacity = fold_opacity && blend == BlendMode::Normal && filter.is_none();
        let layer_opacity = if fold_opacity { 1.0 } else { opacity };
        if clip.is_some()
            || mask.is_some()
            || filter.is_some()
            || layer_opacity < 1.0
            || blend != BlendMode::Normal
            || isolate
        {
            if !self.take_layer() {
                return None;
            }
            self.commands.push(SceneCommand::PushLayer(LayerCommand {
                opacity: layer_opacity,
                clip,
                mask,
                blend,
                filter,
            }));
            Some((true, fold_opacity))
        } else {
            Some((false, fold_opacity))
        }
    }

    // Kept out of line so its locals don't enlarge the
    // `enter_node` frame (nested walks for paint servers, markers and masks).
    #[inline(never)]
    fn cascade(&self, parent: &Style, id: NodeId, vp: Viewport) -> Style {
        let doc = self.doc;
        let mut s = parent.clone();
        let p = |name: &str| doc.prop(id, name).map(str::trim).filter(|v| *v != "inherit");

        if let Some(c) = p("color").and_then(parse_color) {
            s.color = c;
        }
        if let Some(fs) = p("font-size").and_then(|v| parse_font_size(v, parent.font_size)) {
            s.font_size = fs;
        }
        if let Some(v) = p("fill").and_then(SpecPaint::parse) {
            s.fill = s.resolve_context(v);
        }
        if let Some(v) = p("fill-opacity").and_then(parse_opacity) {
            s.fill_opacity = v;
        }
        if let Some(v) = p("fill-rule").and_then(FillRule::parse) {
            s.fill_rule = v;
        }
        if let Some(v) = p("stroke").and_then(SpecPaint::parse) {
            s.stroke = s.resolve_context(v);
        }
        if let Some(v) = p("stroke-opacity").and_then(parse_opacity) {
            s.stroke_opacity = v;
        }
        if let Some(l) = p("stroke-width").and_then(Length::parse) {
            let w = l.resolve(s.font_size, vp.diag());
            if w >= 0.0 && w.is_finite() {
                s.stroke_width = w;
            }
        }
        match p("stroke-linecap") {
            Some("butt") => s.cap = LineCap::Butt,
            Some("round") => s.cap = LineCap::Round,
            Some("square") => s.cap = LineCap::Square,
            _ => {}
        }
        match p("stroke-linejoin") {
            Some("miter" | "miter-clip" | "arcs") => s.join = LineJoin::Miter,
            Some("round") => s.join = LineJoin::Round,
            Some("bevel") => s.join = LineJoin::Bevel,
            _ => {}
        }
        if let Some(m) = p("stroke-miterlimit").and_then(parse_single_number)
            && m >= 1.0
        {
            s.miter_limit = m;
        }
        if let Some(v) = p("stroke-dasharray") {
            if v == "none" {
                s.dash = Arc::from([]);
            } else if let Some(list) = crate::style::parse_length_list(v) {
                let resolved: Vec<f32> = list.iter().map(|l| l.resolve(s.font_size, vp.diag())).collect();
                s.dash = if resolved.iter().all(|d| *d >= 0.0 && d.is_finite()) {
                    normalized_dash(&resolved)
                } else {
                    Arc::from([])
                };
            }
        }
        if let Some(l) = p("stroke-dashoffset").and_then(Length::parse) {
            let o = l.resolve(s.font_size, vp.diag());
            if o.is_finite() {
                s.dash_offset = o;
            }
        }
        match p("visibility") {
            Some("visible") => s.visible = true,
            Some("hidden" | "collapse") => s.visible = false,
            _ => {}
        }
        if let Some(v) = p("clip-rule").and_then(FillRule::parse) {
            s.clip_rule = v;
        }
        if let Some(v) = p("font-family") {
            s.font_family = Arc::from(v);
        }
        match p("font-weight") {
            Some("normal") => s.font_weight = 400,
            Some("bold") => s.font_weight = 700,
            Some("bolder") => s.font_weight = (parent.font_weight + 300).min(900),
            Some("lighter") => s.font_weight = parent.font_weight.saturating_sub(300).max(100),
            Some(v) => {
                if let Some(n) = parse_single_number(v)
                    && (1.0..=1000.0).contains(&n)
                {
                    s.font_weight = n as u16;
                }
            }
            None => {}
        }
        match p("font-style") {
            Some("italic" | "oblique") => s.italic = true,
            Some("normal") => s.italic = false,
            _ => {}
        }
        match p("text-anchor") {
            Some("start") => s.anchor = Anchor::Start,
            Some("middle") => s.anchor = Anchor::Middle,
            Some("end") => s.anchor = Anchor::End,
            _ => {}
        }
        match p("direction") {
            Some("ltr") => s.rtl = false,
            Some("rtl") => s.rtl = true,
            _ => {}
        }
        s.unicode_bidi = match doc.prop(id, "unicode-bidi").map(str::trim) {
            Some("embed") => UnicodeBidi::Embed,
            Some("isolate") => UnicodeBidi::Isolate,
            Some("bidi-override") => UnicodeBidi::Override,
            Some("isolate-override") => UnicodeBidi::IsolateOverride,
            Some("plaintext") => UnicodeBidi::Plaintext,
            Some("inherit") => parent.unicode_bidi,
            _ => UnicodeBidi::Normal,
        };
        match p("writing-mode") {
            Some("horizontal-tb" | "lr" | "lr-tb" | "rl" | "rl-tb") => s.vertical = false,
            Some("vertical-rl" | "vertical-lr" | "tb" | "tb-rl") => s.vertical = true,
            _ => {}
        }
        // The legacy property first, so `text-orientation` wins.
        match p("glyph-orientation-vertical") {
            Some("auto") => s.orientation = GlyphOrientation::Mixed,
            Some("0" | "0deg") => s.orientation = GlyphOrientation::Upright,
            Some("90" | "90deg") => s.orientation = GlyphOrientation::Sideways,
            _ => {}
        }
        match p("text-orientation") {
            Some("mixed") => s.orientation = GlyphOrientation::Mixed,
            Some("upright") => s.orientation = GlyphOrientation::Upright,
            Some("sideways" | "sideways-right") => s.orientation = GlyphOrientation::Sideways,
            _ => {}
        }
        // Not inherited, but nested text content elements add up.
        s.baseline_shift = if matches!(doc.name(id), "text" | "tspan" | "textPath") {
            let own = match p("baseline-shift") {
                Some("sub") => -0.2 * s.font_size,
                Some("super") => 0.4 * s.font_size,
                Some(v) => Length::parse(v).map_or(0.0, |l| l.resolve(s.font_size, s.font_size)),
                None => 0.0,
            };
            let total = parent.baseline_shift + own;
            if total.is_finite() { total } else { 0.0 }
        } else {
            0.0
        };
        let marker_value = |v: &str| -> Option<Arc<str>> { parse_url(v).map(|(target, _)| Arc::from(target)) };
        if let Some(v) = p("marker") {
            let m = marker_value(v);
            s.markers = [m.clone(), m.clone(), m];
        }
        for (i, name) in ["marker-start", "marker-mid", "marker-end"].into_iter().enumerate() {
            if let Some(v) = p(name) {
                s.markers[i] = marker_value(v);
            }
        }
        if let Some(order) = p("paint-order").and_then(parse_paint_order) {
            s.paint_order = order;
        }
        for (name, slot) in [
            ("letter-spacing", &mut s.letter_spacing),
            ("word-spacing", &mut s.word_spacing),
        ] {
            match p(name) {
                Some("normal") => *slot = 0.0,
                Some(v) => {
                    if let Some(l) = Length::parse(v) {
                        let v = l.resolve(s.font_size, vp.diag());
                        if v.is_finite() {
                            *slot = v;
                        }
                    }
                }
                None => {}
            }
        }
        match p("image-rendering") {
            Some("pixelated" | "crisp-edges" | "optimizeSpeed") => s.smooth_images = false,
            Some("auto" | "smooth" | "high-quality" | "optimizeQuality") => s.smooth_images = true,
            _ => {}
        }
        match p("shape-rendering") {
            Some("crispEdges" | "optimizeSpeed") => s.anti_alias = false,
            Some("auto" | "geometricPrecision") => s.anti_alias = true,
            _ => {}
        }
        // Last: a decoration snapshots the element's finished style.
        if matches!(doc.name(id), "text" | "tspan" | "textPath") {
            let lines = p("text-decoration").map_or(0, parse_text_decoration);
            if lines != 0 && s.decorations.len() < MAX_DECORATIONS {
                let mut declared = s.clone();
                declared.decorations = Arc::from(Vec::new());
                let mut all = s.decorations.to_vec();
                all.push(Decoration {
                    node: id,
                    lines,
                    style: declared,
                });
                s.decorations = all.into();
            }
        } else if !s.decorations.is_empty() {
            s.decorations = Arc::from(Vec::new());
        }
        s
    }

    /// Renders the element children of `parent` (see [`Builder::run`]).
    fn render_children(&mut self, parent: NodeId, style: Style, t: Transform, vp: Viewport, depth: usize) {
        self.run(vec![Task::Children {
            parent,
            next: 0,
            style: Rc::new(style),
            t,
            vp,
            depth,
        }]);
    }

    /// Walks the tree iteratively: `stack` is a heap-allocated work list,
    /// so document nesting never consumes thread stack. Only paint servers,
    /// markers, masks and `feImage` start a nested walk, and each of those
    /// is capped by a small constant (`MAX_*_NESTING`), independent of
    /// `max_depth`. The stack holds at most three tasks per nesting level.
    fn run(&mut self, mut stack: Vec<Task>) {
        while let Some(task) = stack.pop() {
            match task {
                Task::PopLayer => {
                    close_layer(&mut self.commands);
                }
                Task::PopUse => {
                    self.use_stack.pop();
                }
                // Budgets only decrease: once exhausted no element can render,
                // so pending work is dropped and only the pops run.
                Task::Children { .. } | Task::Node { .. } if self.budget.get() == 0 || self.draw_budget == 0 => {}
                Task::Node {
                    id,
                    parent,
                    t,
                    vp,
                    depth,
                } => self.enter_node(&mut stack, id, &parent, t, vp, depth),
                Task::Children {
                    parent,
                    next,
                    style,
                    t,
                    vp,
                    depth,
                } => {
                    let doc = self.doc;
                    let children = doc.children(parent);
                    let found = children
                        .iter()
                        .enumerate()
                        .skip(next)
                        .find(|&(_, &c)| doc.is_element(c))
                        .map(|(i, &c)| (i, c));
                    if let Some((i, child)) = found {
                        let style2 = Rc::clone(&style);
                        stack.push(Task::Children {
                            parent,
                            next: i + 1,
                            style,
                            t,
                            vp,
                            depth,
                        });
                        self.enter_node(&mut stack, child, &style2, t, vp, depth);
                    }
                }
            }
        }
    }

    /// Renders one element: leaf content is emitted at once; containers
    /// push their children and closing pops onto `stack` (LIFO, so the
    /// pops pushed first run after the children).
    fn enter_node(
        &mut self,
        stack: &mut Vec<Task>,
        id: NodeId,
        parent: &Style,
        t: Transform,
        vp: Viewport,
        depth: usize,
    ) {
        if depth > self.max_depth || self.draw_budget == 0 || !self.spend() {
            return;
        }
        self.cur_depth = depth;
        let doc = self.doc;
        let name = doc.name(id);
        if !is_renderable(name) || doc.prop(id, "display") == Some("none") || !self.conditions_pass(id) {
            return;
        }
        let style = self.cascade(parent, id, vp);
        // SVG 2 allows `transform` on nested `<svg>` elements too.
        let local = t * self.transform_attr(id);

        let is_shape = SHAPES.contains(&name);
        let has_fill = style.fill != SpecPaint::None;
        let has_stroke = style.stroke != SpecPaint::None && style.stroke_width > 0.0;
        let opacity = doc.prop(id, "opacity").and_then(parse_opacity).unwrap_or(1.0);
        // A shape with a single paint can fold its opacity into the paint.
        let fold = is_shape && !(has_fill && has_stroke);
        let Some((pushed, folded)) = self.begin_effects(id, &local, vp, fold, depth) else {
            return;
        };
        if pushed {
            stack.push(Task::PopLayer);
        }
        let paint_opacity = if folded { opacity } else { 1.0 };

        match name {
            "g" | "a" => stack.push(Task::Children {
                parent: id,
                next: 0,
                style: Rc::new(style),
                t: local,
                vp,
                depth: depth + 1,
            }),
            "switch" => {
                // The first direct child whose conditions pass is rendered;
                // `display: none` does not take part in the choice, so such
                // a child is chosen and renders nothing.
                if let Some(child) = doc
                    .element_children(id)
                    .find(|&c| is_renderable(doc.name(c)) && self.conditions_pass(c))
                {
                    stack.push(Task::Node {
                        id: child,
                        parent: Rc::new(style),
                        t: local,
                        vp,
                        depth: depth + 1,
                    });
                }
            }
            "svg" => {
                let x = self.length_attr(id, "x", style.font_size, vp.w).unwrap_or(0.0);
                let y = self.length_attr(id, "y", style.font_size, vp.h).unwrap_or(0.0);
                let w = self.length_attr(id, "width", style.font_size, vp.w).unwrap_or(vp.w);
                let h = self.length_attr(id, "height", style.font_size, vp.h).unwrap_or(vp.h);
                self.render_viewport(stack, id, style, local, Rect::from_xywh(x, y, w, h), depth);
            }
            "use" => self.render_use(stack, id, style, local, vp, depth),
            "text" => self.render_text(id, &style, local, vp, paint_opacity),
            "image" if style.visible => self.render_image(id, &style, local, vp),
            "image" => {}
            _ => {
                if let Some(path) = self.shape_path(id, vp, style.font_size) {
                    // SVG 2 draws markers on every basic shape.
                    let markers = is_shape;
                    let non_scaling = doc.prop(id, "vector-effect").map(str::trim) == Some("non-scaling-stroke");
                    for step in style.paint_order {
                        match step {
                            0 => self.emit_fill(&path, &style, local, vp, paint_opacity),
                            1 => self.emit_stroke(&path, &style, local, vp, paint_opacity, non_scaling),
                            _ if markers && style.visible => self.render_markers(&path, &style, local, vp, depth),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    /// Queues the children of a nested `<svg>` or a `<symbol>` in a new viewport.
    fn render_viewport(
        &mut self,
        stack: &mut Vec<Task>,
        id: NodeId,
        style: Style,
        t: Transform,
        rect: Rect,
        depth: usize,
    ) {
        let (w, h) = (rect.width(), rect.height());
        if !(w > 0.0 && h > 0.0) {
            return;
        }
        let doc = self.doc;
        let vb = doc.attr(id, "viewBox").and_then(ViewBox::parse);
        let ar = doc
            .attr(id, "preserveAspectRatio")
            .map(AspectRatio::parse)
            .unwrap_or_default();
        let overflow_visible = matches!(doc.attr(id, "overflow").map(str::trim), Some("visible" | "auto"));
        if !overflow_visible && !self.take_layer() {
            return;
        }
        if !overflow_visible {
            self.commands.push(SceneCommand::PushLayer(LayerCommand {
                opacity: 1.0,
                clip: Some(ClipPath {
                    shapes: vec![ClipShape {
                        path: Arc::new(Path::rect(rect.x0, rect.y0, w, h, 0.0, 0.0)),
                        transform: t,
                        rule: FillRule::NonZero,
                        clip: None,
                    }],
                    clip: None,
                }),
                mask: None,
                blend: BlendMode::Normal,
                filter: None,
            }));
            stack.push(Task::PopLayer);
        }
        let mut inner = t * Transform::translate(rect.x0, rect.y0);
        let new_vp = match vb {
            Some(vb) => {
                inner = inner * view_box_transform(&vb, ar, w, h);
                Viewport {
                    w: vb.width,
                    h: vb.height,
                }
            }
            None => Viewport { w, h },
        };
        stack.push(Task::Children {
            parent: id,
            next: 0,
            style: Rc::new(style),
            t: inner,
            vp: new_vp,
            depth: depth + 1,
        });
    }

    fn render_use(
        &mut self,
        stack: &mut Vec<Task>,
        id: NodeId,
        style: Style,
        t: Transform,
        vp: Viewport,
        depth: usize,
    ) {
        let doc = self.doc;
        let Some(target) = doc.href(id).and_then(|h| doc.resolve_fragment(h)) else {
            return;
        };
        if self.use_stack.contains(&target) || self.use_stack.len() > self.max_depth {
            return; // cycles are rejected at parse time; this is defence in depth
        }
        let x = self.length_attr(id, "x", style.font_size, vp.w).unwrap_or(0.0);
        let y = self.length_attr(id, "y", style.font_size, vp.h).unwrap_or(0.0);
        let t2 = t * Transform::translate(x, y);
        let mut style = style;
        style.set_context(t, vp, || self.node_bbox(id, vp, depth));
        self.use_stack.push(target);
        stack.push(Task::PopUse);
        match doc.name(target) {
            "symbol" | "svg" => {
                if doc.prop(target, "display") != Some("none") {
                    let tstyle = self.cascade(&style, target, vp);
                    let w = self
                        .length_attr(id, "width", style.font_size, vp.w)
                        .or_else(|| self.length_attr(target, "width", style.font_size, vp.w))
                        .unwrap_or(vp.w);
                    let h = self
                        .length_attr(id, "height", style.font_size, vp.h)
                        .or_else(|| self.length_attr(target, "height", style.font_size, vp.h))
                        .unwrap_or(vp.h);
                    // A referenced `<svg>` keeps its own position, and so does
                    // a `<symbol>` (SVG 2 `x` / `y`).
                    let (sx, sy) = (
                        self.length_attr(target, "x", style.font_size, vp.w).unwrap_or(0.0),
                        self.length_attr(target, "y", style.font_size, vp.h).unwrap_or(0.0),
                    );
                    let tt = t2 * self.transform_attr(target);
                    // The instantiated symbol is a group: its own opacity,
                    // clip-path, mask and filter apply.
                    if let Some((pushed, _)) = self.begin_effects(target, &tt, vp, false, depth + 1) {
                        if pushed {
                            stack.push(Task::PopLayer);
                        }
                        self.render_viewport(stack, target, tstyle, tt, Rect::from_xywh(sx, sy, w, h), depth + 1);
                    }
                }
            }
            _ => stack.push(Task::Node {
                id: target,
                parent: Rc::new(style),
                t: t2,
                vp,
                depth: depth + 1,
            }),
        }
    }

    fn shape_path(&self, id: NodeId, vp: Viewport, fs: f32) -> Option<Arc<Path>> {
        // Viewport-independent geometry is parsed once per element.
        let cacheable = matches!(self.doc.name(id), "path" | "polyline" | "polygon");
        if cacheable && let Some(slot) = self.doc.cache().path_slot(self.doc, id) {
            // Parsing is pure (no budget, no cancellation): the entry is
            // always complete.
            return slot
                .get_or_init(|| self.build_shape_path(id, vp, fs).map(Arc::new))
                .clone();
        }
        let path = self.build_shape_path(id, vp, fs)?;
        if matches!(self.doc.name(id), "rect" | "circle" | "ellipse" | "line") {
            return Some(self.doc.cache().shape(id, path));
        }
        Some(Arc::new(path))
    }

    fn build_shape_path(&self, id: NodeId, vp: Viewport, fs: f32) -> Option<Path> {
        let doc = self.doc;
        let len = |name: &str, r: f32| self.length_attr(id, name, fs, r);
        let path = match doc.name(id) {
            "path" => Path::parse_lenient(doc.attr(id, "d")?),
            "rect" => {
                let w = len("width", vp.w)?;
                let h = len("height", vp.h)?;
                if w <= 0.0 || h <= 0.0 {
                    return None;
                }
                let x = len("x", vp.w).unwrap_or(0.0);
                let y = len("y", vp.h).unwrap_or(0.0);
                let rx = len("rx", vp.w).filter(|v| *v >= 0.0);
                let ry = len("ry", vp.h).filter(|v| *v >= 0.0);
                let (rx, ry) = match (rx, ry) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) => (a, a),
                    (None, Some(b)) => (b, b),
                    (None, None) => (0.0, 0.0),
                };
                Path::rect(x, y, w, h, rx, ry)
            }
            "circle" => {
                let r = len("r", vp.diag())?;
                if r <= 0.0 {
                    return None;
                }
                Path::circle(len("cx", vp.w).unwrap_or(0.0), len("cy", vp.h).unwrap_or(0.0), r)
            }
            "ellipse" => {
                // SVG 2: a missing, negative or invalid radius is `auto` and
                // takes the other radius; an explicit zero disables rendering.
                let rx = len("rx", vp.w).filter(|v| *v >= 0.0);
                let ry = len("ry", vp.h).filter(|v| *v >= 0.0);
                let (rx, ry) = match (rx, ry) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) => (a, a),
                    (None, Some(b)) => (b, b),
                    (None, None) => return None,
                };
                if rx <= 0.0 || ry <= 0.0 {
                    return None;
                }
                Path::ellipse(len("cx", vp.w).unwrap_or(0.0), len("cy", vp.h).unwrap_or(0.0), rx, ry)
            }
            "line" => {
                let mut p = Path::new();
                p.move_to(Point::new(
                    len("x1", vp.w).unwrap_or(0.0),
                    len("y1", vp.h).unwrap_or(0.0),
                ));
                p.line_to(Point::new(
                    len("x2", vp.w).unwrap_or(0.0),
                    len("y2", vp.h).unwrap_or(0.0),
                ));
                p
            }
            "polyline" | "polygon" => {
                let nums = parse_number_list(doc.attr(id, "points")?);
                if nums.len() < 4 {
                    return None;
                }
                let mut p = Path::new();
                for (i, pair) in nums.as_chunks::<2>().0.iter().enumerate() {
                    let pt = Point::new(pair[0], pair[1]);
                    if i == 0 {
                        p.move_to(pt);
                    } else {
                        p.line_to(pt);
                    }
                }
                if doc.name(id) == "polygon" {
                    p.close();
                }
                p
            }
            _ => return None,
        };
        if path.is_empty() { None } else { Some(path) }
    }

    /// Emits fill then stroke (text and other non-shape geometry).
    fn emit_path(&mut self, path: &Arc<Path>, style: &Style, t: Transform, vp: Viewport, paint_opacity: f32) {
        self.emit_fill(path, style, t, vp, paint_opacity);
        self.emit_stroke(path, style, t, vp, paint_opacity, false);
    }

    // Kept out of line so its locals don't enlarge the
    // `enter_node` frame (nested walks for paint servers, markers and masks).
    #[inline(never)]
    fn emit_fill(&mut self, path: &Arc<Path>, style: &Style, t: Transform, vp: Viewport, paint_opacity: f32) {
        if !style.visible || path.is_empty() {
            return;
        }
        let bbox = path.bounds();
        if style.fill != SpecPaint::None
            && let Some(paint) = self.resolve_paint(&style.fill, style.fill_opacity * paint_opacity, style, bbox, vp, t)
        {
            if self.draw_budget == 0 {
                return;
            }
            self.draw_budget -= 1;
            self.commands.push(SceneCommand::Fill(FillCommand {
                path: Arc::clone(path),
                transform: t,
                paint,
                rule: style.fill_rule,
                anti_alias: style.anti_alias,
            }));
        }
    }

    // Kept out of line so its locals don't enlarge the
    // `enter_node` frame (nested walks for paint servers, markers and masks).
    #[inline(never)]
    /// Emits the stroke. With `non_scaling` (`vector-effect:
    /// non-scaling-stroke`) the geometry is pre-transformed to device space
    /// so stroke width and dashes are in device pixels.
    fn emit_stroke(
        &mut self,
        path: &Arc<Path>,
        style: &Style,
        t: Transform,
        vp: Viewport,
        paint_opacity: f32,
        non_scaling: bool,
    ) {
        if !style.visible || path.is_empty() {
            return;
        }
        let bbox = path.bounds();
        if style.stroke != SpecPaint::None
            && style.stroke_width > 0.0
            && let Some(paint) =
                self.resolve_paint(&style.stroke, style.stroke_opacity * paint_opacity, style, bbox, vp, t)
        {
            if self.draw_budget == 0 {
                return;
            }
            self.draw_budget -= 1;
            // A non-scaling stroke needs its own device-space copy of the
            // geometry: charge the copy so `<use>` fan-out stays bounded.
            if non_scaling {
                for _ in 0..path.segments().len() / 64 {
                    if !self.spend() {
                        return;
                    }
                }
            }
            let (path, transform, paint) = if non_scaling {
                let paint = match paint {
                    Paint::LinearGradient(mut g) => {
                        g.transform = t * g.transform;
                        Paint::LinearGradient(g)
                    }
                    Paint::RadialGradient(mut g) => {
                        g.transform = t * g.transform;
                        Paint::RadialGradient(g)
                    }
                    Paint::Pattern(mut p) => {
                        p.transform = t * p.transform;
                        Paint::Pattern(p)
                    }
                    other => other,
                };
                (Arc::new(path.transform(&t)), Transform::IDENTITY, paint)
            } else {
                (Arc::clone(path), t, paint)
            };
            self.commands.push(SceneCommand::Stroke(StrokeCommand {
                path,
                transform,
                paint,
                style: StrokeStyle {
                    width: style.stroke_width,
                    cap: style.cap,
                    join: style.join,
                    miter_limit: style.miter_limit,
                    dash_array: Arc::clone(&style.dash),
                    dash_offset: style.dash_offset,
                },
                anti_alias: style.anti_alias,
            }));
        }
    }

    fn resolve_paint(
        &mut self,
        spec: &SpecPaint,
        opacity: f32,
        style: &Style,
        bbox: Option<Rect>,
        vp: Viewport,
        t: Transform,
    ) -> Option<Paint> {
        match spec {
            SpecPaint::None => None,
            // Only paint servers are left as context paints by the cascade.
            SpecPaint::ContextFill | SpecPaint::ContextStroke => {
                let slot = usize::from(*spec == SpecPaint::ContextStroke);
                let entry = style.context.as_deref()?.get(slot)?.clone();
                if !matches!(entry.spec, SpecPaint::Url(..)) {
                    return None; // never context paints: no recursion
                }
                // Drawn in this element's space: map the context element's
                // paint space into it.
                let adjust = t.invert()? * entry.transform;
                let paint = self.resolve_paint(&entry.spec, opacity, style, entry.bbox, entry.vp, entry.transform)?;
                Some(match paint {
                    Paint::LinearGradient(mut g) => {
                        g.transform = adjust * g.transform;
                        Paint::LinearGradient(g)
                    }
                    Paint::RadialGradient(mut g) => {
                        g.transform = adjust * g.transform;
                        Paint::RadialGradient(g)
                    }
                    Paint::Pattern(mut p) => {
                        p.transform = adjust * p.transform;
                        Paint::Pattern(p)
                    }
                    other => other,
                })
            }
            SpecPaint::Color(c) => Some(Paint::Solid(c.with_opacity(opacity))),
            SpecPaint::CurrentColor => Some(Paint::Solid(style.color.with_opacity(opacity))),
            SpecPaint::Url(target, fallback) => {
                // A gradient that cannot be used (no stops, objectBoundingBox
                // units on a zero-size box) gives way to the fallback, as in
                // resvg; so does a pattern on a zero-size box. A pattern
                // with an empty tile disables painting (no fallback).
                match self.doc.resolve_fragment(target) {
                    Some(id) if matches!(self.doc.name(id), "linearGradient" | "radialGradient") => {
                        if let Some(paint) = self.gradient(id, opacity, style, bbox, vp) {
                            return Some(paint);
                        }
                    }
                    Some(id) if self.doc.name(id) == "pattern" => {
                        let paint = self.pattern(id, opacity, bbox, vp);
                        if paint.is_some() || bbox.is_some_and(|b| b.width() > 0.0 && b.height() > 0.0) {
                            return paint;
                        }
                    }
                    _ => {}
                }
                // A context paint as fallback is dropped: resolving it
                // could come back here (`url(#missing) context-fill` as the
                // context paint itself).
                match fallback.as_deref() {
                    Some(SpecPaint::Url(..) | SpecPaint::ContextFill | SpecPaint::ContextStroke) | None => None,
                    Some(f) => self.resolve_paint(f, opacity, style, bbox, vp, t),
                }
            }
        }
    }

    /// Resolves a `<pattern>` paint server.
    fn pattern(&mut self, id: NodeId, opacity: f32, bbox: Option<Rect>, vp: Viewport) -> Option<Paint> {
        if self.pattern_stack.contains(&id) || self.pattern_stack.len() >= MAX_PATTERN_NESTING || !self.spend() {
            return None;
        }
        let doc = self.doc;
        let chain = self.ref_chain(id, &["pattern"]);
        // As for gradients, a missing or invalid attribute is inherited
        // through `href`.
        let attr = |name: &str| {
            let ok = |v: &str| match name {
                "patternUnits" | "patternContentUnits" => matches!(v, "userSpaceOnUse" | "objectBoundingBox"),
                "patternTransform" => v != "none" && Transform::parse(v).is_some(),
                "viewBox" => ViewBox::parse(v).is_some(),
                "x" | "y" | "width" | "height" => Length::parse(v).is_some(),
                _ => true,
            };
            chain
                .iter()
                .find_map(|&g| doc.attr(g, name).map(str::trim).filter(|v| ok(v)))
        };
        let owner = chain
            .iter()
            .copied()
            .find(|&g| doc.element_children(g).next().is_some())?;

        let bbox_units = attr("patternUnits").map(str::trim) != Some("userSpaceOnUse");
        let content_bbox = attr("patternContentUnits").map(str::trim) == Some("objectBoundingBox");
        let view_box = attr("viewBox").and_then(ViewBox::parse);
        let len = |name: &str, reference: f32| -> f32 {
            let l = attr(name)
                .and_then(Length::parse)
                .unwrap_or(Length::new(0.0, crate::style::Unit::None));
            if bbox_units {
                l.resolve(16.0, 1.0)
            } else {
                l.resolve(16.0, reference)
            }
        };
        let (mut x, mut y, mut w, mut h) = (len("x", vp.w), len("y", vp.h), len("width", vp.w), len("height", vp.h));
        if bbox_units || (content_bbox && view_box.is_none()) {
            let b = bbox.filter(|b| b.width() > 0.0 && b.height() > 0.0)?;
            if bbox_units {
                x = b.x0 + x * b.width();
                y = b.y0 + y * b.height();
                w *= b.width();
                h *= b.height();
            }
        }
        if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
            return None;
        }
        // Tile-local content transform (origin at the tile's top-left).
        let content_t = match view_box {
            Some(vb) => {
                let ar = attr("preserveAspectRatio").map(AspectRatio::parse).unwrap_or_default();
                view_box_transform(&vb, ar, w, h)
            }
            None if content_bbox => {
                let b = bbox?;
                Transform::scale(b.width(), b.height())
            }
            None => Transform::IDENTITY,
        };
        let key = (
            owner,
            [
                content_t.a,
                content_t.b,
                content_t.c,
                content_t.d,
                content_t.e,
                content_t.f,
            ]
            .map(f64::to_bits),
        );
        let commands = match self.pattern_cache.get(&key) {
            Some(c) => Arc::clone(c),
            None => {
                self.pattern_stack.push(id);
                let saved = core::mem::take(&mut self.commands);
                let style = self.cascade(&Style::initial(self.current_color), owner, vp);
                let depth = self.cur_depth + 1;
                self.render_children(owner, style, content_t, vp, depth);
                let content: Arc<[SceneCommand]> = core::mem::replace(&mut self.commands, saved).into();
                self.pattern_stack.pop();
                if self.pattern_cache.len() < MAX_CACHED_GRADIENTS {
                    self.pattern_cache.insert(key, Arc::clone(&content));
                }
                content
            }
        };
        // A non-invertible transform is ignored (undefined in the spec).
        let transform = attr("patternTransform")
            .and_then(Transform::parse)
            .filter(|t| t.invert().is_some())
            .unwrap_or_default();
        // transform-origin: the bounding box for objectBoundingBox patterns
        // (the tile is already in user space), the viewport otherwise.
        let (reference, offset) = match (bbox_units, bbox) {
            (true, Some(b)) => ((b.width(), b.height()), (b.x0, b.y0)),
            _ => ((vp.w, vp.h), (0.0, 0.0)),
        };
        let transform = with_origin(transform, doc.prop(id, "transform-origin"), reference, offset);
        Some(Paint::from(PatternPaint {
            tile: Rect::from_xywh(x, y, w, h),
            transform,
            commands,
            opacity: if opacity.is_finite() {
                opacity.clamp_safe(0.0, 1.0)
            } else {
                1.0
            },
        }))
    }

    /// An element and the elements it inherits from via `href`, restricted
    /// to the given element names (at most 16 hops, no repeats).
    fn ref_chain(&self, id: NodeId, names: &[&str]) -> Vec<NodeId> {
        let mut chain = vec![id];
        let mut cur = id;
        while chain.len() < 16 {
            match self.doc.href(cur).and_then(|h| self.doc.resolve_fragment(h)) {
                Some(next) if !chain.contains(&next) && names.contains(&self.doc.name(next)) => {
                    chain.push(next);
                    cur = next;
                }
                _ => break,
            }
        }
        chain
    }

    /// The gradient and the gradients it inherits from via `href`.
    fn gradient_chain(&self, id: NodeId) -> Vec<NodeId> {
        let mut chain = vec![id];
        let mut cur = id;
        while chain.len() < 16 {
            match self.doc.href(cur).and_then(|h| self.doc.resolve_fragment(h)) {
                Some(next)
                    if !chain.contains(&next) && matches!(self.doc.name(next), "linearGradient" | "radialGradient") =>
                {
                    chain.push(next);
                    cur = next;
                }
                _ => break,
            }
        }
        chain
    }

    fn gradient(&self, id: NodeId, opacity: f32, style: &Style, bbox: Option<Rect>, vp: Viewport) -> Option<Paint> {
        let doc = self.doc;
        let chain = self.gradient_chain(id);
        // An attribute is inherited through `href` when it is missing or
        // invalid; geometry only from gradients of the same kind.
        let valid = |name: &str, kind: Option<&str>, ok: &dyn Fn(&str) -> bool| {
            chain
                .iter()
                .filter(|&&g| kind.is_none_or(|k| doc.name(g) == k))
                .find_map(|&g| doc.attr(g, name).map(str::trim).filter(|v| ok(v)))
        };
        let attr = |name: &str| match name {
            "gradientUnits" => valid(name, None, &|v| matches!(v, "userSpaceOnUse" | "objectBoundingBox")),
            "spreadMethod" => valid(name, None, &|v| matches!(v, "pad" | "reflect" | "repeat")),
            "gradientTransform" => valid(name, None, &|v| v != "none" && Transform::parse(v).is_some()),
            "x1" | "y1" | "x2" | "y2" => valid(name, Some("linearGradient"), &|v| Length::parse(v).is_some()),
            _ => valid(name, Some("radialGradient"), &|v| Length::parse(v).is_some()),
        };

        let stops_owner = chain
            .iter()
            .copied()
            .find(|&g| doc.element_children(g).any(|c| doc.name(c) == "stop"))?;
        // Stops depend on the document tree only.
        let key = (stops_owner, self.current_color);
        let cached = self.doc.cache().stops(key);
        let stops = match cached {
            Some(hit) => hit,
            None => {
                let built = self.build_stops(stops_owner);
                // Charge the work and bound the cache: varying `color` per
                // element must not grow memory or time without limit.
                for _ in 0..built.as_ref().map_or(0, |s| s.len() / 16) {
                    if !self.spend() {
                        return None;
                    }
                }
                self.doc.cache().insert_stops(key, built.clone());
                built
            }
        }?;
        let opacity = if opacity.is_finite() {
            opacity.clamp_safe(0.0, 1.0)
        } else {
            1.0
        };

        let bbox_units = attr("gradientUnits").map(str::trim) != Some("userSpaceOnUse");
        // A non-invertible transform is ignored (undefined in the spec).
        let gt = attr("gradientTransform")
            .and_then(Transform::parse)
            .filter(|t| t.invert().is_some())
            .unwrap_or_default();
        // transform-origin is resolved in gradient space: the unit square for
        // objectBoundingBox gradients, the viewport otherwise.
        let reference = if bbox_units { (1.0, 1.0) } else { (vp.w, vp.h) };
        let gt = with_origin(gt, doc.prop(id, "transform-origin"), reference, (0.0, 0.0));
        let linear_rgb = self.inherited_prop(id, "color-interpolation") == Some("linearRGB");
        let spread = match attr("spreadMethod").map(str::trim) {
            Some("reflect") => SpreadMethod::Reflect,
            Some("repeat") => SpreadMethod::Repeat,
            _ => SpreadMethod::Pad,
        };
        let transform = if bbox_units {
            let b = bbox?;
            if b.width() <= 0.0 || b.height() <= 0.0 {
                return None;
            }
            Transform::from_bbox(b) * gt
        } else {
            gt
        };
        let coord = |name: &str, default: Length, reference: f32| -> f32 {
            let l = attr(name).and_then(Length::parse).unwrap_or(default);
            if bbox_units {
                l.resolve(style.font_size, 1.0)
            } else {
                l.resolve(style.font_size, reference)
            }
        };
        use crate::style::Unit::Percent;
        let pct = |v: f32| Length::new(v, Percent);
        if doc.name(id) == "linearGradient" {
            Some(Paint::from(LinearGradient {
                x1: coord("x1", pct(0.0), vp.w),
                y1: coord("y1", pct(0.0), vp.h),
                x2: coord("x2", pct(100.0), vp.w),
                y2: coord("y2", pct(0.0), vp.h),
                stops,
                spread,
                transform,
                opacity,
                linear_rgb,
            }))
        } else {
            let cx = coord("cx", pct(50.0), vp.w);
            let cy = coord("cy", pct(50.0), vp.h);
            let r = coord("r", pct(50.0), vp.diag());
            let fx = if attr("fx").is_some() {
                coord("fx", pct(50.0), vp.w)
            } else {
                cx
            };
            let fy = if attr("fy").is_some() {
                coord("fy", pct(50.0), vp.h)
            } else {
                cy
            };
            // Negative radii are errors: like resvg, `r` < 0 draws as
            // `r` = 0 (the last stop) and `fr` < 0 as 0.
            let r = r.max(0.0);
            let fr = coord("fr", pct(0.0), vp.diag()).max(0.0);
            Some(Paint::from(RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                fr,
                stops,
                spread,
                transform,
                opacity,
                linear_rgb,
            }))
        }
    }

    /// An inherited property of `id` as given on it or its nearest ancestor
    /// (for elements outside the rendering tree, such as paint servers).
    fn inherited_prop(&self, id: NodeId, name: &str) -> Option<&'d str> {
        let doc = self.doc;
        self.ancestors(id)
            .find_map(|a| doc.prop(a, name).map(str::trim).filter(|v| *v != "inherit"))
    }

    /// A non-inherited property of `id`, with `inherit` taken from the
    /// parent (repeatedly).
    fn specified_prop(&self, id: NodeId, name: &str) -> Option<&'d str> {
        let doc = self.doc;
        self.ancestors(id)
            .map(|a| doc.prop(a, name).map(str::trim))
            .find(|v| *v != Some("inherit"))
            .flatten()
    }

    /// Computed `font-size` of `id` from the declarations on it and its
    /// ancestors (for property values resolved outside the cascade).
    fn font_size_of(&self, id: NodeId) -> f32 {
        let doc = self.doc;
        let specified: Vec<&str> = self
            .ancestors(id)
            .filter_map(|a| doc.prop(a, "font-size").map(str::trim))
            .collect();
        specified
            .iter()
            .rev()
            .fold(16.0, |parent, v| parse_font_size(v, parent).unwrap_or(parent))
    }

    /// `id` and its ancestors, nearest first (at most `max_depth + 1`).
    fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        core::iter::successors(Some(id), |&n| self.doc.parent(n)).take(self.max_depth.saturating_add(1))
    }

    /// Resolves up to [`MAX_GRADIENT_STOPS`] stops of a gradient element.
    ///
    /// `stop-color: inherit` and `currentColor` take values from the stop's
    /// own ancestors (the gradient's place in the
    /// tree, not the referencing element). Those walks run at most once per
    /// call.
    fn build_stops(&self, owner: NodeId) -> Option<Arc<[GradientStop]>> {
        let doc = self.doc;
        let is_inherit_color = |v: &str| v == "inherit" || v.eq_ignore_ascii_case("currentcolor");
        let inherited_color = |from: NodeId| {
            self.ancestors(from)
                .find_map(|a| doc.prop(a, "color").map(str::trim).filter(|v| !is_inherit_color(v)))
        };
        let mut owner_color: Option<Option<Color>> = None;
        let mut owner_stop_color: Option<Option<&str>> = None;
        let mut stops = Vec::new();
        let mut prev = 0.0f32;
        for s in doc
            .element_children(owner)
            .filter(|&c| doc.name(c) == "stop")
            .take(MAX_GRADIENT_STOPS)
        {
            let offset = doc.attr(s, "offset").and_then(parse_opacity).unwrap_or(0.0).max(prev);
            prev = offset;
            let spec = match doc.prop(s, "stop-color").map(str::trim) {
                // Not inherited: `inherit` takes the parent's computed
                // value, which is only explicit through more `inherit`s.
                Some("inherit") => *owner_stop_color.get_or_insert_with(|| {
                    self.ancestors(owner)
                        .map(|a| doc.prop(a, "stop-color").map(str::trim))
                        .find(|v| *v != Some("inherit"))
                        .flatten()
                }),
                v => v,
            };
            let base = match spec {
                Some(v) if v.eq_ignore_ascii_case("currentcolor") => {
                    match doc.prop(s, "color").map(str::trim).filter(|v| !is_inherit_color(v)) {
                        Some(v) => parse_color(v),
                        None => *owner_color.get_or_insert_with(|| inherited_color(owner).and_then(parse_color)),
                    }
                    .unwrap_or(self.current_color)
                }
                Some(v) => parse_color(v).unwrap_or(Color::BLACK),
                None => Color::BLACK,
            };
            let so = doc.prop(s, "stop-opacity").and_then(parse_opacity).unwrap_or(1.0);
            let a = base.a as f32 / 255.0 * so;
            stops.push(GradientStop {
                offset,
                color: set_alpha(base, a),
            });
        }
        (!stops.is_empty()).then(|| Arc::from(stops))
    }

    /// Geometric bounding box of an element in its own user space.
    ///
    /// A post-order walk over an explicit stack (no recursion); each child
    /// box is mapped into its parent's space before the union, as a
    /// recursive definition would.
    fn node_bbox(&self, id: NodeId, vp: Viewport, depth: usize) -> Option<Rect> {
        let mut stack: Vec<BboxFrame> = Vec::new();
        // Elements on the current path: reaching one again means a reference
        // cycle (kept in lenient mode), which contributes nothing. Without
        // this, branching cycles would spend the whole budget.
        let mut active: HashSet<NodeId> = HashSet::new();
        let mut result: Option<Rect> = match self.bbox_enter(id, vp, depth) {
            Ok(r) => return r,
            Err(frame) => {
                active.insert(frame.id);
                stack.push(frame);
                None
            }
        };
        let mut delivered = false;
        while let Some(top) = stack.last_mut() {
            if delivered {
                delivered = false;
                match &mut top.kind {
                    BboxKind::Group { pending, acc, .. } => {
                        if let (Some(c), Some(cb)) = (pending.take(), result) {
                            let cb = if self.doc.name(c) == "svg" {
                                cb
                            } else {
                                cb.transform(&self.transform_attr(c))
                            };
                            *acc = Some(acc.map_or(cb, |r| r.union(&cb)));
                        }
                    }
                    BboxKind::Use { xform, result: r, .. } => *r = result.map(|tb| tb.transform(xform)),
                }
            }
            let child_depth = top.depth + 1;
            let next = match &mut top.kind {
                BboxKind::Group { next, pending, .. } => {
                    let doc = self.doc;
                    let found = doc.children(top.id).iter().enumerate().skip(*next).find(|&(_, &c)| {
                        doc.is_element(c) && doc.prop(c, "display") != Some("none") && is_renderable(doc.name(c))
                    });
                    found.map(|(i, &c)| {
                        *next = i + 1;
                        *pending = Some(c);
                        c
                    })
                }
                BboxKind::Use { target, entered, .. } => (!core::mem::replace(entered, true)).then_some(*target),
            };
            match next {
                Some(c) if active.contains(&c) => {
                    result = None;
                    delivered = true;
                }
                Some(c) => match self.bbox_enter(c, vp, child_depth) {
                    Ok(r) => {
                        result = r;
                        delivered = true;
                    }
                    Err(frame) => {
                        active.insert(frame.id);
                        stack.push(frame);
                    }
                },
                None => {
                    let frame = stack.pop();
                    if let Some(f) = &frame {
                        active.remove(&f.id);
                    }
                    result = match frame.map(|f| f.kind) {
                        Some(BboxKind::Group { acc, .. }) => acc,
                        Some(BboxKind::Use { result, .. }) => result,
                        None => None,
                    };
                    delivered = true;
                }
            }
        }
        result
    }

    /// Visits one element for [`Builder::node_bbox`]: `Ok` with its box
    /// when it has no children to measure, `Err` with a frame otherwise.
    fn bbox_enter(&self, id: NodeId, vp: Viewport, depth: usize) -> Result<Option<Rect>, BboxFrame> {
        if depth > self.max_depth || !self.spend() {
            return Ok(None);
        }
        let doc = self.doc;
        let name = doc.name(id);
        if SHAPES.contains(&name) {
            return Ok(self.shape_path(id, vp, 16.0).and_then(|p| p.bounds()));
        }
        match name {
            "g" | "a" | "switch" | "svg" => Err(BboxFrame {
                id,
                depth,
                kind: BboxKind::Group {
                    next: 0,
                    pending: None,
                    acc: None,
                },
            }),
            "use" => {
                let Some(target) = doc.href(id).and_then(|h| doc.resolve_fragment(h)) else {
                    return Ok(None);
                };
                if target == id {
                    return Ok(None);
                }
                let x = self.length_attr(id, "x", 16.0, vp.w).unwrap_or(0.0);
                let y = self.length_attr(id, "y", 16.0, vp.h).unwrap_or(0.0);
                Err(BboxFrame {
                    id,
                    depth,
                    kind: BboxKind::Use {
                        target,
                        xform: Transform::translate(x, y) * self.transform_attr(target),
                        entered: false,
                        result: None,
                    },
                })
            }
            // An image's box is its viewport. Sizes that follow the
            // intrinsic size would need a decode here, so those have none.
            "image" => {
                let len = |n: &str, r: f32| self.length_attr(id, n, 16.0, r);
                Ok(match (len("width", vp.w), len("height", vp.h)) {
                    (Some(w), Some(h)) if w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite() => Some(
                        Rect::from_xywh(len("x", vp.w).unwrap_or(0.0), len("y", vp.h).unwrap_or(0.0), w, h),
                    ),
                    _ => None,
                })
            }
            "text" => {
                let style = Style::initial(Color::BLACK);
                let mut r: Option<Rect> = None;
                for (path, _) in self.text_paths(id, &style, vp) {
                    if let Some(b) = path.bounds() {
                        r = Some(r.map_or(b, |r| r.union(&b)));
                    }
                }
                Ok(r)
            }
            _ => Ok(None),
        }
    }

    fn build_clip(&mut self, clip_id: NodeId, referencing: NodeId, t: &Transform, vp: Viewport) -> ClipPath {
        if self.clip_stack.contains(&clip_id) || self.clip_stack.len() > 32 {
            return ClipPath::default(); // cyclic: clip everything
        }
        let top = self.clip_stack.is_empty();
        if top {
            self.clip_shapes = 0;
        }
        self.clip_stack.push(clip_id);
        let doc = self.doc;
        let mut base = *t * self.transform_attr(clip_id);
        let bbox_units = doc.attr(clip_id, "clipPathUnits").map(str::trim) == Some("objectBoundingBox");
        let mut valid = true;
        if bbox_units {
            match self.node_bbox(referencing, vp, 0) {
                Some(b) if b.width() > 0.0 && b.height() > 0.0 => base = base * Transform::from_bbox(b),
                _ => valid = false,
            }
        }
        let mut shapes = Vec::new();
        if valid {
            // clip-rule is inherited: the clipPath's ancestors count, not
            // the referencing element's.
            let mut initial = Style::initial(Color::BLACK);
            if let Some(rule) = self
                .doc
                .parent(clip_id)
                .and_then(|p| self.inherited_prop(p, "clip-rule"))
                .and_then(FillRule::parse)
            {
                initial.clip_rule = rule;
            }
            let clip_style = self.cascade(&initial, clip_id, vp);
            for child in doc.element_children(clip_id) {
                if doc.prop(child, "display") == Some("none") {
                    continue;
                }
                let cstyle = self.cascade(&clip_style, child, vp);
                if !cstyle.visible {
                    continue;
                }
                let ct = base * self.transform_attr(child);
                let start = shapes.len();
                match doc.name(child) {
                    "use" => {
                        let Some(target) = doc.href(child).and_then(|h| doc.resolve_fragment(h)) else {
                            continue;
                        };
                        if !SHAPES.contains(&doc.name(target)) && doc.name(target) != "text" {
                            continue;
                        }
                        let tstyle = self.cascade(&cstyle, target, vp);
                        let x = self.length_attr(child, "x", 16.0, vp.w).unwrap_or(0.0);
                        let y = self.length_attr(child, "y", 16.0, vp.h).unwrap_or(0.0);
                        let tt = ct * Transform::translate(x, y) * self.transform_attr(target);
                        self.push_clip_geometry(target, &tstyle, tt, vp, &mut shapes);
                    }
                    _ => self.push_clip_geometry(child, &cstyle, ct, vp, &mut shapes),
                }
                let added = shapes.len() - start;
                self.clip_shapes = self.clip_shapes.saturating_add(added);
                // A child's own clip-path, in the child's user space.
                if added > 0
                    && let Some(own) = doc
                        .prop(child, "clip-path")
                        .and_then(parse_url)
                        .and_then(|(target, _)| doc.resolve_fragment(target))
                        .filter(|&c| doc.name(c) == "clipPath")
                {
                    let own = Arc::new(self.build_clip(own, child, &ct, vp));
                    let copies = clip_size(&own).saturating_mul(added);
                    self.clip_shapes = self.clip_shapes.saturating_add(copies);
                    if self.clip_shapes <= MAX_CLIP_SHAPES {
                        for s in &mut shapes[start..] {
                            s.clip = Some(Arc::clone(&own));
                        }
                    }
                }
                if self.clip_shapes > MAX_CLIP_SHAPES || !self.spend() {
                    break;
                }
            }
        }
        let nested = doc
            .prop(clip_id, "clip-path")
            .and_then(parse_url)
            .and_then(|(target, _)| doc.resolve_fragment(target))
            .filter(|&c| doc.name(c) == "clipPath")
            .map(|c| Box::new(self.build_clip(c, referencing, t, vp)));
        self.clip_stack.pop();
        if self.clip_shapes > MAX_CLIP_SHAPES {
            // Over budget: clip everything rather than reveal.
            return ClipPath::default();
        }
        ClipPath { shapes, clip: nested }
    }

    /// Charges a layer to the command budget (`max_scene_commands` counts
    /// draws and layers): empty filtered groups once multiplied filter work
    /// without spending it. `false` when the budget is gone.
    fn take_layer(&mut self) -> bool {
        if self.draw_budget == 0 {
            return false;
        }
        self.draw_budget -= 1;
        true
    }

    /// Decodes the `data:` URI of an `<image>` (once per distinct URI),
    /// within the decoded-image budget. A node is resolved once per build,
    /// and its `href` hashed and compared at most once per build.
    fn image_source(&mut self, id: NodeId) -> Option<ImageSource> {
        if let Some(hit) = self.image_nodes.get(&id) {
            return hit.clone();
        }
        let doc = self.doc;
        let resolved = doc.href(id).and_then(|href| self.image_source_uncached(id, href));
        self.image_nodes.insert(id, resolved.clone());
        resolved
    }

    /// Resolves `href` (the `href` of node `id`) for the first time in this
    /// build: from this build's other nodes, an earlier build, or decoding.
    fn image_source_uncached(&mut self, id: NodeId, href: &str) -> Option<ImageSource> {
        let doc = self.doc;
        let key = uri_key(href);
        if let Some((node, hit)) = self.image_uris.get(&key)
            && doc.href(*node) == Some(href)
        {
            return hit.clone();
        }
        // Decoded by an earlier build of this document: charge its bytes to
        // this build (the scene holds the pixels, the build the nested
        // document) without decoding again. Nested documents are charged
        // for their own images when built (`place_image`).
        let decoded = match doc.cache().image(doc, key, href) {
            Some(source) => self.charge_image(image_source_bytes(&source) as u64).then_some(source),
            None => {
                let decoded = self.decode_image(href);
                if let Some(source) = &decoded {
                    doc.cache()
                        .insert_image(id, key, source, self.options.limits.max_image_bytes);
                }
                match decoded {
                    // Rasters are charged by `decode_image`; a nested document
                    // is cached first, so a build without room for it does not
                    // make the next one parse it again.
                    Some(svg @ ImageSource::Svg(..)) => {
                        self.charge_image(image_source_bytes(&svg) as u64).then_some(svg)
                    }
                    other => other,
                }
            }
        };
        // A colliding key keeps its first entry (the other URI just isn't shared).
        self.image_uris.entry(key).or_insert_with(|| (id, decoded.clone()));
        decoded
    }

    /// Charges `bytes` of decoded pixels; `false` (nothing charged) if they
    /// do not fit the remaining budget.
    fn charge_image(&mut self, bytes: u64) -> bool {
        match usize::try_from(bytes) {
            Ok(b) if b <= self.image_bytes_left => {
                self.image_bytes_left -= b;
                true
            }
            _ => false,
        }
    }

    fn decode_image(&mut self, href: &str) -> Option<ImageSource> {
        let doc = self.doc;
        if self.image_depth > 0 && declares_svg(href) {
            return None; // SVG images inside SVG images: not even decoded
        }
        let uri = crate::image::parse_data_uri(href, doc.options.max_input_bytes)?;
        // Charge decoding work to the budget.
        for _ in 0..uri.data.len() / 4096 {
            if !self.spend() {
                return None;
            }
        }
        let png = uri.data.starts_with(b"\x89PNG");
        if png || uri.mime == "image/png" {
            // The decode's peak (output plus inflated scanlines) must fit
            // the remaining budget, decided from the header before inflating;
            // the decoded pixels then stay charged while the scene holds them.
            let p = crate::image::decode_png_within(&uri.data, self.image_bytes_left).ok()?;
            let bytes = p.width() as u64 * p.height() as u64 * 4;
            self.charge_image(bytes).then(|| ImageSource::Raster(Arc::new(p)))
        } else if uri.mime == "image/svg+xml" || (uri.mime == "text/plain" && looks_like_svg(&uri.data)) {
            if self.image_depth > 0 {
                return None; // SVG images inside SVG images are not rendered
            }
            self.parse_nested(&uri.data)
        } else {
            let p = self.options.image_decoder?.decode(&uri.mime, &uri.data)?;
            let pixels = p.width() as u64 * p.height() as u64;
            (pixels > 0 && pixels <= crate::image::MAX_IMAGE_PIXELS && self.charge_image(pixels * 4))
                .then(|| ImageSource::Raster(Arc::new(p)))
        }
    }

    /// Parses an SVG document nested as an image. Its decoded size and
    /// stylesheet matching come out of the document's [`NestedAllowance`]
    /// and its decoded size also out of a quarter of this build's
    /// remaining image bytes (the parse holds the text and its tree at
    /// once), its nodes and reference expansion out of this build's
    /// visits, rather than from a fresh set of limits. The parsed size it
    /// returns is charged by the caller.
    fn parse_nested(&mut self, data: &[u8]) -> Option<ImageSource> {
        let doc = self.doc;
        let cache = doc.cache();
        let grant = cache.reserve_nested(doc, self.image_bytes_left / 4);
        let left = self.budget.get();
        let opts = crate::ParseOptions {
            max_input_bytes: grant.input,
            max_nodes: doc.options.max_nodes.min(left).min(grant.input / NESTED_NODE_BYTES),
            max_expanded_nodes: doc.options.max_expanded_nodes.min(left),
            max_css_work: grant.css_work,
            ..doc.options.clone()
        };
        // The cascade matches only `<style>` rules, so a document without
        // one spends no CSS work; any other may have spent its whole grant
        // (also when a later check failed).
        let css = |styled: bool| if styled { grant.css_work } else { 0 };
        let (used, parsed) = match crate::encoding::decode(data, &opts) {
            // Inflating may have produced up to the whole grant first.
            Err(_) if crate::inflate::is_gzip(data) => (NestedGrant { css_work: 0, ..grant }, None),
            Err(_) => (
                NestedGrant {
                    input: data.len().min(grant.input),
                    css_work: 0,
                },
                None,
            ),
            Ok(text) => match SvgDocument::parse_with_options(&text, &opts) {
                Ok(d) => {
                    let bytes = document_bytes(&d).max(text.len());
                    let styled = (0..d.node_count()).any(|id| d.name(id) == "style");
                    let used = NestedGrant {
                        input: bytes,
                        css_work: css(styled),
                    };
                    (used, Some((d, bytes)))
                }
                Err(_) => (
                    NestedGrant {
                        input: text.len(),
                        css_work: css(text.contains("style")),
                    },
                    None,
                ),
            },
        };
        cache.settle_nested(grant, used);
        let (nested, bytes) = parsed?;
        for _ in 0..nested.node_count() {
            if !self.spend() {
                return None;
            }
        }
        Some(ImageSource::Svg(Arc::new(nested), bytes))
    }

    // Kept out of line so its locals don't enlarge the
    // `enter_node` frame (nested walks for paint servers, markers and masks).
    #[inline(never)]
    fn render_image(&mut self, id: NodeId, style: &Style, t: Transform, vp: Viewport) {
        let Some(source) = self.image_source(id) else { return };
        let (iw, ih) = match &source {
            ImageSource::Raster(p) => (p.width() as f32, p.height() as f32),
            ImageSource::Svg(d, _) => d.size(),
        };
        if !(iw > 0.0 && ih > 0.0) {
            return;
        }
        let fs = style.font_size;
        let x = self.length_attr(id, "x", fs, vp.w).unwrap_or(0.0);
        let y = self.length_attr(id, "y", fs, vp.h).unwrap_or(0.0);
        let w = self.length_attr(id, "width", fs, vp.w);
        let h = self.length_attr(id, "height", fs, vp.h);
        // Missing / auto sizes follow the intrinsic size and aspect ratio.
        let (w, h) = match (w, h) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w * ih / iw),
            (None, Some(h)) => (h * iw / ih, h),
            (None, None) => (iw, ih),
        };
        if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
            return;
        }
        let ar = self
            .doc
            .attr(id, "preserveAspectRatio")
            .map(AspectRatio::parse)
            .unwrap_or_default();
        self.place_image(source, Rect::from_xywh(x, y, w, h), ar, t, style.smooth_images);
    }

    /// Emits an image fitted into `rect` (user space) by `ar`.
    fn place_image(&mut self, source: ImageSource, rect: Rect, ar: AspectRatio, t: Transform, smooth: bool) {
        let (iw, ih) = match &source {
            ImageSource::Raster(p) => (p.width() as f32, p.height() as f32),
            ImageSource::Svg(d, _) => d.size(),
        };
        let (x, y, w, h) = (rect.x0, rect.y0, rect.width(), rect.height());
        if !(iw > 0.0 && ih > 0.0 && w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
            return;
        }
        let vb = ViewBox {
            x: 0.0,
            y: 0.0,
            width: iw,
            height: ih,
        };
        let placement = t * Transform::translate(x, y) * view_box_transform(&vb, ar, w, h);
        let clip = ar.slice;
        if clip && !self.take_layer() {
            return;
        }
        if clip {
            self.commands.push(SceneCommand::PushLayer(LayerCommand {
                opacity: 1.0,
                clip: Some(ClipPath {
                    shapes: vec![ClipShape {
                        path: Arc::new(Path::rect(x, y, w, h, 0.0, 0.0)),
                        transform: t,
                        rule: FillRule::NonZero,
                        clip: None,
                    }],
                    clip: None,
                }),
                mask: None,
                blend: BlendMode::Normal,
                filter: None,
            }));
        }
        match source {
            ImageSource::Raster(image) => {
                if self.draw_budget > 0 {
                    self.draw_budget -= 1;
                    self.commands.push(SceneCommand::Image(ImageCommand {
                        image,
                        transform: placement,
                        smooth,
                    }));
                }
            }
            ImageSource::Svg(nested, _) => {
                let opts = RenderOptions {
                    limits: RenderLimits {
                        max_scene_commands: self.draw_budget,
                        max_image_bytes: self.image_bytes_left,
                        ..self.options.limits
                    },
                    ..self.options
                };
                let (pw, ph) = (iw.ceil().max(1.0) as u32, ih.ceil().max(1.0) as u32);
                // Nested documents share this build's image bytes and visits.
                let (scene, image_bytes, spent) = build_scene_at(
                    &nested,
                    pw,
                    ph,
                    self.current_color,
                    &opts,
                    self.image_depth + 1,
                    self.budget.get(),
                );
                self.image_bytes_left = self.image_bytes_left.saturating_sub(image_bytes);
                self.budget.set(self.budget.get().saturating_sub(spent));
                let scale = Transform::scale(iw / pw as f32, ih / ph as f32);
                for cmd in crate::raster::prefix_transform(&scene.commands, &(placement * scale)) {
                    if matches!(
                        cmd,
                        SceneCommand::Fill(_) | SceneCommand::Stroke(_) | SceneCommand::Image(_)
                    ) {
                        if self.draw_budget == 0 || !self.spend() {
                            continue;
                        }
                        self.draw_budget -= 1;
                    }
                    self.commands.push(cmd);
                }
            }
        }
        if clip {
            self.commands.push(SceneCommand::PopLayer);
        }
    }

    // Kept out of line so its locals don't enlarge the
    // `enter_node` frame (nested walks for paint servers, markers and masks).
    #[inline(never)]
    /// Draws `marker-start` / `marker-mid` / `marker-end` on a path's vertices.
    fn render_markers(&mut self, path: &Path, style: &Style, t: Transform, vp: Viewport, depth: usize) {
        if style.markers.iter().all(Option::is_none) {
            return;
        }
        let vertices = marker_vertices(path);
        let n = vertices.len();
        // The shape is the context element of its markers.
        let mut shape = style.clone();
        shape.set_context(t, vp, || path.bounds());
        let context = shape.context;
        for (i, v) in vertices.iter().enumerate() {
            let slot = if i == 0 {
                0
            } else if i + 1 == n {
                2
            } else {
                1
            };
            let Some(target) = style.markers[slot].as_deref() else {
                continue;
            };
            let Some(marker) = self
                .doc
                .resolve_fragment(target)
                .filter(|&m| self.doc.name(m) == "marker")
            else {
                continue;
            };
            if !self.draw_marker(marker, v, slot == 0, style.stroke_width, context.clone(), t, vp, depth) {
                return; // budget exhausted or recursion
            }
        }
    }

    /// Draws one marker instance. Returns `false` when drawing must stop.
    #[expect(clippy::too_many_arguments, reason = "plain geometric inputs")]
    fn draw_marker(
        &mut self,
        marker: NodeId,
        v: &MarkerVertex,
        is_start: bool,
        stroke_width: f32,
        context: Option<Rc<[ContextPaint; 2]>>,
        t: Transform,
        vp: Viewport,
        depth: usize,
    ) -> bool {
        if self.marker_stack.contains(&marker) || self.marker_stack.len() >= MAX_MARKER_NESTING || !self.spend() {
            return false;
        }
        let doc = self.doc;
        if doc.prop(marker, "display") == Some("none") {
            return true;
        }
        // Percentages refer to the viewport of the referencing element.
        let num = |name: &str, default: f32, reference: f32| {
            doc.attr(marker, name)
                .and_then(Length::parse)
                .map_or(default, |l| l.resolve(16.0, reference))
        };
        let (mw, mh) = (num("markerWidth", 3.0, vp.w), num("markerHeight", 3.0, vp.h));
        if !(mw > 0.0 && mh > 0.0) {
            return true;
        }
        let scale = if doc.attr(marker, "markerUnits").map(str::trim) == Some("userSpaceOnUse") {
            1.0
        } else {
            stroke_width
        };
        let angle = match doc.attr(marker, "orient").map(str::trim) {
            Some("auto") => v.angle,
            Some("auto-start-reverse") if is_start => v.angle + 180.0,
            Some("auto-start-reverse") => v.angle,
            Some(a) => parse_angle(a).unwrap_or(0.0),
            None => 0.0,
        };
        let vb = doc.attr(marker, "viewBox").and_then(ViewBox::parse);
        let content = match vb {
            Some(vb) => {
                let ar = doc
                    .attr(marker, "preserveAspectRatio")
                    .map(AspectRatio::parse)
                    .unwrap_or_default();
                view_box_transform(&vb, ar, mw, mh)
            }
            None => Transform::IDENTITY,
        };
        let r = content.apply(Point::new(num("refX", 0.0, vp.w), num("refY", 0.0, vp.h)));
        let viewport = t
            * Transform::translate(v.point.x, v.point.y)
            * Transform::rotate(angle)
            * Transform::scale(scale, scale)
            * Transform::translate(-r.x, -r.y);
        // Markers clip by default (UA style sheet); `inherit` takes the
        // parent's computed value, which is `visible` unless given.
        let overflow = |id: NodeId| {
            doc.prop(id, "overflow")
                .or_else(|| doc.attr(id, "overflow"))
                .map(str::trim)
        };
        let clip = match overflow(marker) {
            Some("inherit") => doc
                .parent(marker)
                .and_then(|p| {
                    self.ancestors(p)
                        .map(overflow)
                        .find(|v| *v != Some("inherit"))
                        .flatten()
                })
                .is_some_and(|v| !matches!(v, "visible" | "auto")),
            v => !matches!(v, Some("visible" | "auto")),
        };
        if clip && !self.take_layer() {
            return false;
        }
        if clip {
            self.commands.push(SceneCommand::PushLayer(LayerCommand {
                opacity: 1.0,
                clip: Some(ClipPath {
                    shapes: vec![ClipShape {
                        path: Arc::new(Path::rect(0.0, 0.0, mw, mh, 0.0, 0.0)),
                        transform: viewport,
                        rule: FillRule::NonZero,
                        clip: None,
                    }],
                    clip: None,
                }),
                mask: None,
                blend: BlendMode::Normal,
                filter: None,
            }));
        }
        self.marker_stack.push(marker);
        let mut initial = Style::initial(self.current_color);
        initial.context = context;
        let mstyle = self.cascade(&initial, marker, vp);
        let inner = viewport * content;
        let mvp = vb.map_or(Viewport { w: mw, h: mh }, |vb| Viewport {
            w: vb.width,
            h: vb.height,
        });
        self.render_children(marker, mstyle, inner, mvp, depth + 1);
        self.marker_stack.pop();
        if clip {
            self.commands.push(SceneCommand::PopLayer);
        }
        true
    }

    /// Resolves the `filter` property. `None`: the element must not be
    /// rendered (invalid reference). `Some(None)`: no filter.
    fn build_filter(
        &mut self,
        id: NodeId,
        value: &str,
        t: &Transform,
        vp: Viewport,
        depth: usize,
    ) -> Option<Option<Filter>> {
        let value = value.trim();
        if value == "none" {
            return Some(None);
        }
        let bbox = self
            .node_bbox(id, vp, depth)
            .filter(|b| b.width() >= 0.0 && b.height() >= 0.0);
        let mut chain = FilterChain::default();
        let funcs = split_functions(value)?;
        // CSS: one malformed filter function makes the whole property
        // invalid, so no filter applies.
        if !funcs.iter().all(|&(name, args)| css_filter_syntax_ok(name, args)) {
            return Some(None);
        }
        let list = funcs.len() > 1;
        for (name, args) in funcs {
            if chain.prims.len() > crate::filter::MAX_PRIMITIVES {
                return None;
            }
            if name == "url" {
                let target = args.trim().trim_matches(|c| c == '"' || c == '\'');
                let fid = self
                    .doc
                    .resolve_fragment(target)
                    .filter(|&f| self.doc.name(f) == "filter");
                // A lone invalid reference disables rendering; inside a
                // list it is skipped (as resvg and Chrome do).
                let Some(fid) = fid else {
                    if list {
                        continue;
                    }
                    return None;
                };
                self.filter_element(fid, bbox, t, vp, &mut chain)?;
            } else {
                self.css_filter_function(name, args, id, bbox, &mut chain)?;
            }
        }
        if chain.prims.is_empty() {
            return Some(None);
        }
        Some(Some(Filter {
            region: chain.region?,
            transform: *t,
            primitives: chain.prims,
        }))
    }

    /// Appends the primitives of a `<filter>` element to the chain.
    fn filter_element(
        &mut self,
        fid: NodeId,
        bbox: Option<Rect>,
        t: &Transform,
        vp: Viewport,
        chain: &mut FilterChain,
    ) -> Option<()> {
        if !self.spend() {
            return None;
        }
        let doc = self.doc;
        let refs = self.ref_chain(fid, &["filter"]);
        let attr = |name: &str| refs.iter().find_map(|&g| doc.attr(g, name));
        let owner = refs.iter().copied().find(|&g| doc.element_children(g).next().is_some());
        let bbox_units = attr("filterUnits").map(str::trim) != Some("userSpaceOnUse");
        let prim_bbox = attr("primitiveUnits").map(str::trim) == Some("objectBoundingBox");
        if (bbox_units || prim_bbox) && bbox.is_none_or(|b| b.width() <= 0.0 || b.height() <= 0.0) {
            return None; // no bounding box: element not rendered
        }
        let b = bbox.unwrap_or(Rect::from_xywh(0.0, 0.0, 0.0, 0.0));
        let len = |v: Option<&str>, default: f32, reference: f32, bbox_mode: bool, origin: f32, size: f32| -> f32 {
            let l = v
                .and_then(Length::parse)
                .unwrap_or(Length::new(default, crate::style::Unit::Percent));
            if bbox_mode {
                origin + l.resolve(16.0, 1.0) * size
            } else {
                l.resolve(16.0, reference)
            }
        };
        let rx = len(attr("x"), -10.0, vp.w, bbox_units, b.x0, b.width());
        let ry = len(attr("y"), -10.0, vp.h, bbox_units, b.y0, b.height());
        let rw = len(attr("width"), 120.0, vp.w, bbox_units, 0.0, b.width());
        let rh = len(attr("height"), 120.0, vp.h, bbox_units, 0.0, b.height());
        if !(rw > 0.0 && rh > 0.0) {
            return None;
        }
        let region = Rect::from_xywh(rx, ry, rw, rh);
        chain.region = Some(chain.region.map_or(region, |r| r.union(&region)));
        let owner = owner?;
        // Values in primitive units: user space, or fractions of the bbox.
        let scale_x = if prim_bbox { b.width() } else { 1.0 };
        let scale_y = if prim_bbox { b.height() } else { 1.0 };
        let filter_linear = doc.prop(fid, "color-interpolation-filters").map(str::trim) != Some("sRGB");
        let base = chain.prims.len();
        let start_source = chain.last_output();
        let mut names: HashMap<&str, usize> = HashMap::new();
        for fe in doc.element_children(owner) {
            if chain.prims.len() > crate::filter::MAX_PRIMITIVES || !self.spend() {
                return None;
            }
            let fa = |n: &str| doc.attr(fe, n);
            let num = |n: &str, d: f32| fa(n).and_then(parse_single_number).unwrap_or(d);
            let pair = |n: &str, d: f32| -> (f32, f32) {
                let v = fa(n).map(parse_number_list).unwrap_or_default();
                // More than two numbers make the attribute invalid.
                match v.as_slice() {
                    [a] => (*a, *a),
                    [a, b] => (*a, *b),
                    _ => (d, d),
                }
            };
            let prev = if chain.prims.len() > base {
                Some(chain.prims.len() - 1)
            } else {
                start_source
            };
            let input = |n: &str, chain: &mut FilterChain| -> FilterInput {
                match fa(n).map(str::trim) {
                    None | Some("") => prev.map_or(chain.source(start_source), FilterInput::Result),
                    Some("SourceGraphic") => chain.source(start_source),
                    Some("SourceAlpha") => chain.source_alpha(start_source),
                    // An unknown result name falls back to the default input,
                    // as resvg and browsers do.
                    Some(name) => names
                        .get(name)
                        .map(|&i| FilterInput::Result(i))
                        .unwrap_or_else(|| prev.map_or(chain.source(start_source), FilterInput::Result)),
                }
            };
            // `currentColor` in a primitive: the `color` the primitive
            // inherits within the filter (the document has no parent links,
            // so the primitive and the filter element are consulted).
            let primitive_color = [fe, owner, fid]
                .into_iter()
                .find_map(|n| doc.prop(n, "color").and_then(parse_color))
                .unwrap_or(self.current_color);
            let flood = |chain: &FilterChain| -> Color {
                let _ = chain;
                // Not inherited: `inherit` takes the <filter>'s value.
                let c = match self.specified_prop(fe, "flood-color") {
                    Some(v) if v.eq_ignore_ascii_case("currentcolor") => primitive_color,
                    Some(v) => parse_color(v).unwrap_or(Color::BLACK),
                    None => Color::BLACK,
                };
                c.with_opacity(
                    self.specified_prop(fe, "flood-opacity")
                        .and_then(parse_opacity)
                        .unwrap_or(1.0),
                )
            };
            let kind = match doc.name(fe) {
                "feGaussianBlur" => {
                    let (sx, sy) = pair("stdDeviation", 0.0);
                    FilterKind::GaussianBlur {
                        input: input("in", chain),
                        std_dev_x: sx.max(0.0) * scale_x,
                        std_dev_y: sy.max(0.0) * scale_y,
                    }
                }
                "feOffset" => FilterKind::Offset {
                    input: input("in", chain),
                    dx: num("dx", 0.0) * scale_x,
                    dy: num("dy", 0.0) * scale_y,
                },
                "feFlood" => FilterKind::Flood { color: flood(chain) },
                "feDiffuseLighting" | "feSpecularLighting" => {
                    let color = match doc.prop(fe, "lighting-color").map(str::trim) {
                        Some(v) if v.eq_ignore_ascii_case("currentcolor") => primitive_color,
                        Some(v) => parse_color(v).unwrap_or(Color::WHITE),
                        None => Color::WHITE,
                    };
                    // Light positions in primitive units → user space.
                    let diag = ((b.width().powi(2) + b.height().powi(2)) / 2.0).sqrt();
                    let px = |v: f32| if prim_bbox { b.x0 + v * b.width() } else { v };
                    let py = |v: f32| if prim_bbox { b.y0 + v * b.height() } else { v };
                    let pz = |v: f32| if prim_bbox { v * diag } else { v };
                    let light = doc.element_children(fe).find_map(|l| {
                        let ln = |n: &str, d: f32| doc.attr(l, n).and_then(parse_single_number).unwrap_or(d);
                        match doc.name(l) {
                            "feDistantLight" => Some(LightSource::Distant {
                                azimuth: ln("azimuth", 0.0),
                                elevation: ln("elevation", 0.0),
                            }),
                            "fePointLight" => Some(LightSource::Point {
                                x: px(ln("x", 0.0)),
                                y: py(ln("y", 0.0)),
                                z: pz(ln("z", 0.0)),
                            }),
                            "feSpotLight" => Some(LightSource::Spot {
                                x: px(ln("x", 0.0)),
                                y: py(ln("y", 0.0)),
                                z: pz(ln("z", 0.0)),
                                points_at_x: px(ln("pointsAtX", 0.0)),
                                points_at_y: py(ln("pointsAtY", 0.0)),
                                points_at_z: pz(ln("pointsAtZ", 0.0)),
                                specular_exponent: ln("specularExponent", 1.0),
                                limiting_cone_angle: doc.attr(l, "limitingConeAngle").and_then(parse_single_number),
                            }),
                            _ => None,
                        }
                    });
                    let input = input("in", chain);
                    let surface_scale = num("surfaceScale", 1.0);
                    match (doc.name(fe), light) {
                        (_, None) => FilterKind::Unsupported, // no light: transparent
                        ("feDiffuseLighting", Some(light)) => {
                            // A negative constant lights nothing: opaque black.
                            FilterKind::DiffuseLighting {
                                input,
                                surface_scale,
                                diffuse_constant: num("diffuseConstant", 1.0),
                                light,
                                color,
                            }
                        }
                        (_, Some(light)) => {
                            let ks = num("specularConstant", 1.0);
                            let exponent = num("specularExponent", 1.0);
                            if ks < 0.0 || !(1.0..=128.0).contains(&exponent) {
                                FilterKind::Unsupported
                            } else {
                                FilterKind::SpecularLighting {
                                    input,
                                    surface_scale,
                                    specular_constant: ks,
                                    specular_exponent: exponent,
                                    light,
                                    color,
                                }
                            }
                        }
                    }
                }
                "feColorMatrix" => {
                    let values = fa("values").map(parse_number_list).unwrap_or_default();
                    let matrix = match fa("type").map(str::trim).unwrap_or("matrix") {
                        // The SVG range is 0 to 1 (as resvg and browsers clamp).
                        "saturate" => saturate_matrix(values.first().copied().unwrap_or(1.0).clamp_safe(0.0, 1.0)),
                        "hueRotate" => hue_rotate_matrix(values.first().copied().unwrap_or(0.0)),
                        "luminanceToAlpha" => {
                            let mut m = [0.0; 20];
                            m[15] = 0.2125;
                            m[16] = 0.7154;
                            m[17] = 0.0721;
                            m
                        }
                        _ if values.len() == 20 => values.try_into().unwrap_or(IDENTITY_MATRIX),
                        _ => IDENTITY_MATRIX,
                    };
                    FilterKind::ColorMatrix {
                        input: input("in", chain),
                        matrix,
                    }
                }
                "feComponentTransfer" => {
                    let mut funcs = [const { TransferFn::Identity }; 4];
                    for f in doc.element_children(fe) {
                        let k = match doc.name(f) {
                            "feFuncR" => 0,
                            "feFuncG" => 1,
                            "feFuncB" => 2,
                            "feFuncA" => 3,
                            _ => continue,
                        };
                        let g = |n: &str, d: f32| doc.attr(f, n).and_then(parse_single_number).unwrap_or(d);
                        // An invalid list (e.g. "1px") is empty: identity.
                        let table = || {
                            doc.attr(f, "tableValues")
                                .and_then(parse_number_list_strict)
                                .unwrap_or_default()
                                .into_iter()
                                .take(1024)
                                .collect::<Vec<f32>>()
                        };
                        funcs[k] = match doc.attr(f, "type").map(str::trim) {
                            Some("table") => TransferFn::Table(table()),
                            Some("discrete") => TransferFn::Discrete(table()),
                            Some("linear") => TransferFn::Linear {
                                slope: g("slope", 1.0),
                                intercept: g("intercept", 0.0),
                            },
                            Some("gamma") => TransferFn::Gamma {
                                amplitude: g("amplitude", 1.0),
                                exponent: g("exponent", 1.0),
                                offset: g("offset", 0.0),
                            },
                            _ => TransferFn::Identity,
                        };
                    }
                    FilterKind::ComponentTransfer {
                        input: input("in", chain),
                        funcs,
                    }
                }
                "feComposite" => {
                    let op = match fa("operator").map(str::trim) {
                        Some("in") => CompositeOp::In,
                        Some("out") => CompositeOp::Out,
                        Some("atop") => CompositeOp::Atop,
                        Some("xor") => CompositeOp::Xor,
                        Some("arithmetic") => CompositeOp::Arithmetic {
                            k1: num("k1", 0.0),
                            k2: num("k2", 0.0),
                            k3: num("k3", 0.0),
                            k4: num("k4", 0.0),
                        },
                        // Filter Effects 2: `lighter` adds the inputs.
                        Some("lighter") => CompositeOp::Arithmetic {
                            k1: 0.0,
                            k2: 1.0,
                            k3: 1.0,
                            k4: 0.0,
                        },
                        _ => CompositeOp::Over,
                    };
                    FilterKind::Composite {
                        input: input("in", chain),
                        input2: input("in2", chain),
                        op,
                    }
                }
                "feMerge" => {
                    let mut inputs = Vec::new();
                    for node in doc
                        .element_children(fe)
                        .filter(|&n| doc.name(n) == "feMergeNode")
                        .take(256)
                    {
                        inputs.push(match doc.attr(node, "in").map(str::trim) {
                            None | Some("") => prev.map_or(chain.source(start_source), FilterInput::Result),
                            Some("SourceGraphic") => chain.source(start_source),
                            Some("SourceAlpha") => chain.source_alpha(start_source),
                            Some(n) => names
                                .get(n)
                                .map_or(FilterInput::Result(usize::MAX), |&i| FilterInput::Result(i)),
                        });
                    }
                    FilterKind::Merge { inputs }
                }
                "feBlend" => FilterKind::Blend {
                    input: input("in", chain),
                    input2: input("in2", chain),
                    // `feBlend` takes the blend modes only: `plus-lighter`
                    // is a compositing operator and falls back to normal.
                    mode: fa("mode")
                        .and_then(BlendMode::parse)
                        .filter(|m| *m != BlendMode::PlusLighter)
                        .unwrap_or_default(),
                },
                "feMorphology" => {
                    let (rx, ry) = pair("radius", 0.0);
                    FilterKind::Morphology {
                        input: input("in", chain),
                        dilate: fa("operator").map(str::trim) == Some("dilate"),
                        rx: rx * scale_x,
                        ry: ry * scale_y,
                    }
                }
                "feTile" => {
                    let inp = input("in", chain);
                    let tile = match inp {
                        FilterInput::Result(i) => chain.prims.get(i).map_or(region, |p| p.subregion),
                        _ => region,
                    };
                    FilterKind::Tile { input: inp, tile }
                }
                "feDropShadow" => {
                    let (sx, sy) = pair("stdDeviation", 2.0);
                    FilterKind::DropShadow {
                        input: input("in", chain),
                        dx: num("dx", 2.0) * scale_x,
                        dy: num("dy", 2.0) * scale_y,
                        std_dev_x: sx.max(0.0) * scale_x,
                        std_dev_y: sy.max(0.0) * scale_y,
                        color: flood(chain),
                    }
                }
                "feTurbulence" => {
                    let (fx, fy) = pair("baseFrequency", 0.0);
                    FilterKind::Turbulence {
                        base_freq_x: fx,
                        base_freq_y: fy,
                        octaves: num("numOctaves", 1.0).clamp_safe(0.0, 10.0) as u32,
                        seed: num("seed", 0.0),
                        stitch: fa("stitchTiles").map(str::trim) == Some("stitch"),
                        fractal_noise: fa("type").map(str::trim) == Some("fractalNoise"),
                    }
                }
                "feConvolveMatrix" => {
                    let order = fa("order").map(parse_number_list).unwrap_or_default();
                    let (ox, oy) = match order.as_slice() {
                        [a] => (*a, *a),
                        [a, b, ..] => (*a, *b),
                        _ => (3.0, 3.0),
                    };
                    let (ox, oy) = (ox.clamp_safe(0.0, 1000.0) as usize, oy.clamp_safe(0.0, 1000.0) as usize);
                    let kernel: Vec<f32> = fa("kernelMatrix")
                        .map(parse_number_list)
                        .unwrap_or_default()
                        .into_iter()
                        .take(crate::filter::MAX_KERNEL * crate::filter::MAX_KERNEL + 1)
                        .collect();
                    // An explicit zero divisor or a target outside the kernel
                    // is an error: transparent output.
                    let target_ok = |n: &str, order: usize| {
                        fa(n)
                            .and_then(parse_single_number)
                            .is_none_or(|v| v >= 0.0 && v < order as f32 && v.fract() == 0.0)
                    };
                    if fa("divisor").and_then(parse_single_number) == Some(0.0)
                        || !target_ok("targetX", ox)
                        || !target_ok("targetY", oy)
                    {
                        FilterKind::Unsupported
                    } else {
                        FilterKind::ConvolveMatrix {
                            input: input("in", chain),
                            order_x: ox,
                            order_y: oy,
                            kernel,
                            divisor: num("divisor", 0.0),
                            bias: num("bias", 0.0),
                            target_x: num("targetX", (ox / 2) as f32).clamp_safe(0.0, 1000.0) as usize,
                            target_y: num("targetY", (oy / 2) as f32).clamp_safe(0.0, 1000.0) as usize,
                            edge: match fa("edgeMode").map(str::trim) {
                                Some("wrap") => EdgeMode::Wrap,
                                Some("none") => EdgeMode::None,
                                _ => EdgeMode::Duplicate,
                            },
                            preserve_alpha: fa("preserveAlpha").map(str::trim) == Some("true"),
                        }
                    }
                }
                "feDisplacementMap" => {
                    let channel = |n: &str| match fa(n).map(str::trim) {
                        Some("R") => 0,
                        Some("G") => 1,
                        Some("B") => 2,
                        _ => 3,
                    };
                    FilterKind::DisplacementMap {
                        input: input("in", chain),
                        input2: input("in2", chain),
                        scale: num("scale", 0.0) * scale_x.max(scale_y),
                        x_channel: channel("xChannelSelector"),
                        y_channel: channel("yChannelSelector"),
                    }
                }
                // Built below, once the subregion is known.
                "feImage" => FilterKind::Unsupported,
                n if n.starts_with("fe") => FilterKind::Unsupported,
                _ => continue,
            };
            // Primitive subregion. Missing values default to the union of
            // the subregions of the referenced results (SVG 1.1, as resvg
            // and browsers do), or to the filter region when an input is a
            // standard one or there is none. feTile always covers the
            // filter region: it exists to repeat its input there.
            let inputs = kind.inputs();
            let region = if doc.name(fe) == "feTile" || inputs.is_empty() {
                region
            } else {
                inputs
                    .iter()
                    .try_fold(None::<Rect>, |acc, inp| match inp {
                        FilterInput::Result(i) => {
                            let r = chain.prims.get(*i)?.subregion;
                            Some(Some(acc.map_or(r, |a| a.union(&r))))
                        }
                        _ => None,
                    })
                    .flatten()
                    .unwrap_or(region)
            };
            let sub = |n: &str, d: f32, reference: f32, origin: f32, size: f32| -> f32 {
                match fa(n).and_then(Length::parse) {
                    Some(l) if prim_bbox => origin + l.resolve(16.0, 1.0) * size,
                    Some(l) => l.resolve(16.0, reference),
                    None => d,
                }
            };
            let subregion = Rect::from_xywh(
                sub("x", region.x0, vp.w, b.x0, b.width()),
                sub("y", region.y0, vp.h, b.y0, b.height()),
                sub("width", region.width(), vp.w, 0.0, b.width()),
                sub("height", region.height(), vp.h, 0.0, b.height()),
            );
            let kind = if doc.name(fe) == "feImage" {
                self.fe_image(fe, subregion, t, vp)
            } else {
                kind
            };
            let linear = match doc.prop(fe, "color-interpolation-filters").map(str::trim) {
                Some("sRGB") => false,
                Some("linearRGB") => true,
                _ => filter_linear,
            };
            chain.prims.push(FilterPrimitive {
                kind,
                subregion,
                linear_rgb: linear,
            });
            if let Some(r) = fa("result").map(str::trim).filter(|r| !r.is_empty()) {
                names.insert(r, chain.prims.len() - 1);
            }
        }
        Some(())
    }

    /// The content of an `feImage`: a referenced element, rendered like
    /// `<use>` in the filtered element's user space, or an embedded image
    /// fitted into the subregion. Nesting is capped at
    /// `MAX_FE_IMAGE_NESTING` (deeper `feImage`s are transparent).
    fn fe_image(&mut self, fe: NodeId, sub: Rect, t: &Transform, vp: Viewport) -> FilterKind {
        if self.fe_image_depth >= MAX_FE_IMAGE_NESTING || !self.spend() {
            return FilterKind::Unsupported;
        }
        let doc = self.doc;
        let saved = core::mem::take(&mut self.commands);
        self.fe_image_depth += 1;
        match doc.href(fe).map(str::trim) {
            Some(h) if h.starts_with('#') => {
                if let Some(target) = doc.resolve_fragment(h) {
                    // Placed at the subregion origin (as resvg and browsers do).
                    let style = Style::initial(self.current_color);
                    let depth = self.cur_depth + 1;
                    self.run(vec![Task::Node {
                        id: target,
                        parent: Rc::new(style),
                        t: *t * Transform::translate(sub.x0, sub.y0),
                        vp,
                        depth,
                    }]);
                }
            }
            Some(_) => {
                if let Some(source) = self.image_source(fe) {
                    let ar = doc
                        .attr(fe, "preserveAspectRatio")
                        .map(AspectRatio::parse)
                        .unwrap_or_default();
                    let smooth = doc.prop(fe, "image-rendering").map(str::trim) != Some("optimizeSpeed");
                    self.place_image(source, sub, ar, *t, smooth);
                }
            }
            None => {}
        }
        self.fe_image_depth -= 1;
        let commands = core::mem::replace(&mut self.commands, saved);
        FilterKind::Image { commands }
    }

    /// Appends a CSS filter function (`blur()`, `drop-shadow()`, …).
    fn css_filter_function(
        &mut self,
        name: &str,
        args: &str,
        id: NodeId,
        bbox: Option<Rect>,
        chain: &mut FilterChain,
    ) -> Option<()> {
        let b = bbox?;
        let font_size = self.font_size_of(id);
        let source = chain.last_output();
        let input = chain.source(source);
        let amount = |default: f32| -> f32 {
            let a = args.trim();
            if a.is_empty() {
                return default;
            }
            if let Some(p) = a.strip_suffix('%') {
                parse_single_number(p).map_or(default, |v| v / 100.0)
            } else {
                parse_single_number(a).unwrap_or(default)
            }
        };
        let matrix = |m: [f32; 20]| FilterKind::ColorMatrix { input, matrix: m };
        let linear = |slope: f32, intercept: f32| TransferFn::Linear { slope, intercept };
        let (kind, margin) = match name {
            "blur" => {
                let s = Length::parse(args.trim())
                    .map_or(0.0, |l| l.resolve(font_size, 1.0))
                    .max(0.0);
                (
                    FilterKind::GaussianBlur {
                        input,
                        std_dev_x: s,
                        std_dev_y: s,
                    },
                    3.0 * s,
                )
            }
            "brightness" => {
                let a = amount(1.0);
                (
                    FilterKind::ComponentTransfer {
                        input,
                        funcs: [linear(a, 0.0), linear(a, 0.0), linear(a, 0.0), TransferFn::Identity],
                    },
                    0.0,
                )
            }
            "contrast" => {
                let a = amount(1.0);
                let c = linear(a, 0.5 - 0.5 * a);
                (
                    FilterKind::ComponentTransfer {
                        input,
                        funcs: [c.clone(), c.clone(), c, TransferFn::Identity],
                    },
                    0.0,
                )
            }
            "grayscale" => (matrix(saturate_matrix(1.0 - amount(1.0).clamp_safe(0.0, 1.0))), 0.0),
            "saturate" => (matrix(saturate_matrix(amount(1.0))), 0.0),
            "hue-rotate" => (matrix(hue_rotate_matrix(parse_angle(args).unwrap_or(0.0))), 0.0),
            "sepia" => {
                let a = amount(1.0).clamp_safe(0.0, 1.0);
                let k = 1.0 - a;
                (
                    matrix([
                        0.393 + 0.607 * k,
                        0.769 - 0.769 * k,
                        0.189 - 0.189 * k,
                        0.0,
                        0.0,
                        0.349 - 0.349 * k,
                        0.686 + 0.314 * k,
                        0.168 - 0.168 * k,
                        0.0,
                        0.0,
                        0.272 - 0.272 * k,
                        0.534 - 0.534 * k,
                        0.131 + 0.869 * k,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        1.0,
                        0.0,
                    ]),
                    0.0,
                )
            }
            "invert" => {
                let a = amount(1.0).clamp_safe(0.0, 1.0);
                let f = TransferFn::Table(vec![a, 1.0 - a]);
                (
                    FilterKind::ComponentTransfer {
                        input,
                        funcs: [f.clone(), f.clone(), f, TransferFn::Identity],
                    },
                    0.0,
                )
            }
            "opacity" => {
                let a = amount(1.0).clamp_safe(0.0, 1.0);
                (
                    FilterKind::ComponentTransfer {
                        input,
                        funcs: [
                            TransferFn::Identity,
                            TransferFn::Identity,
                            TransferFn::Identity,
                            TransferFn::Table(vec![0.0, a]),
                        ],
                    },
                    0.0,
                )
            }
            "drop-shadow" => {
                // <offset-x> <offset-y> [<std-deviation>] [<color>], the color
                // first or last; it defaults to the element's `color`.
                let current = self
                    .inherited_prop(id, "color")
                    .filter(|v| !v.eq_ignore_ascii_case("currentcolor"))
                    .and_then(parse_color)
                    .unwrap_or(self.current_color);
                let mut lengths = Vec::new();
                let mut color = current;
                for tok in split_css_tokens(args) {
                    match Length::parse(tok) {
                        Some(l) if lengths.len() < 3 => lengths.push(l.resolve(font_size, 1.0)),
                        _ if tok.eq_ignore_ascii_case("currentcolor") => color = current,
                        _ => color = parse_color(tok).unwrap_or(color),
                    }
                }
                let (dx, dy) = (lengths.first().copied()?, lengths.get(1).copied()?);
                // The third length is the standard deviation itself (the
                // SVG equivalent is feGaussianBlur stdDeviation="[radius]").
                let blur = lengths.get(2).copied().unwrap_or(0.0).max(0.0);
                (
                    FilterKind::DropShadow {
                        input,
                        dx,
                        dy,
                        std_dev_x: blur,
                        std_dev_y: blur,
                        color,
                    },
                    dx.abs().max(dy.abs()) + 3.0 * blur,
                )
            }
            _ => return None,
        };
        let region =
            Rect::from_xywh(b.x0, b.y0, b.width(), b.height()).outset(margin + 0.1 * b.width().max(b.height()));
        chain.region = Some(chain.region.map_or(region, |r| r.union(&region)));
        chain.prims.push(FilterPrimitive {
            kind,
            subregion: region,
            linear_rgb: false,
        });
        Some(())
    }

    /// Resolves a `<mask>` for the element `referencing` (whose user space
    /// maps to device space by `t`). Invalid or cyclic masks yield an empty
    /// mask, which hides the element, as browsers do.
    fn build_mask(&mut self, mask_id: NodeId, referencing: NodeId, t: &Transform, vp: Viewport, depth: usize) -> Mask {
        if self.mask_stack.contains(&mask_id) || self.mask_stack.len() >= MAX_MASK_NESTING || !self.spend() {
            return Mask::default();
        }
        let doc = self.doc;
        let bbox_units = doc.attr(mask_id, "maskUnits").map(str::trim) != Some("userSpaceOnUse");
        let content_bbox = doc.attr(mask_id, "maskContentUnits").map(str::trim) == Some("objectBoundingBox");
        let bbox = if bbox_units || content_bbox {
            match self.node_bbox(referencing, vp, depth) {
                Some(b) if b.width() > 0.0 && b.height() > 0.0 => Some(b),
                _ => return Mask::default(),
            }
        } else {
            None
        };
        // Mask region (default -10% -10% 120% 120% of the bounding box).
        let coord = |name: &str, default: f32, reference: f32| -> f32 {
            let l = doc
                .attr(mask_id, name)
                .and_then(Length::parse)
                .unwrap_or(Length::new(default, crate::style::Unit::Percent));
            if bbox_units {
                l.resolve(16.0, 1.0)
            } else {
                l.resolve(16.0, reference)
            }
        };
        let (mut x, mut y) = (coord("x", -10.0, vp.w), coord("y", -10.0, vp.h));
        let (mut w, mut h) = (coord("width", 120.0, vp.w), coord("height", 120.0, vp.h));
        if bbox_units && let Some(b) = bbox {
            x = b.x0 + x * b.width();
            y = b.y0 + y * b.height();
            w *= b.width();
            h *= b.height();
        }
        if !(w > 0.0 && h > 0.0) {
            return Mask::default();
        }
        let region = ClipShape {
            path: Arc::new(Path::rect(x, y, w, h, 0.0, 0.0)),
            transform: *t,
            rule: FillRule::NonZero,
            clip: None,
        };
        let kind = match doc.prop(mask_id, "mask-type").map(str::trim) {
            Some("alpha") => MaskKind::Alpha,
            _ => MaskKind::Luminance,
        };
        let content_t = match (content_bbox, bbox) {
            (true, Some(b)) => *t * Transform::from_bbox(b),
            _ => *t,
        };

        self.mask_stack.push(mask_id);
        let saved = core::mem::take(&mut self.commands);
        let style = self.cascade(&Style::initial(self.current_color), mask_id, vp);
        self.render_children(mask_id, style, content_t, vp, depth + 1);
        let commands = core::mem::replace(&mut self.commands, saved);
        let nested = doc
            .prop(mask_id, "mask")
            .and_then(parse_url)
            .and_then(|(target, _)| doc.resolve_fragment(target))
            .filter(|&m| doc.name(m) == "mask")
            .map(|m| Box::new(self.build_mask(m, referencing, t, vp, depth)));
        self.mask_stack.pop();
        Mask {
            kind,
            region: Some(region),
            commands,
            mask: nested,
            linear_rgb: doc.prop(mask_id, "color-interpolation").map(str::trim) == Some("linearRGB"),
        }
    }

    fn push_clip_geometry(&self, id: NodeId, style: &Style, t: Transform, vp: Viewport, out: &mut Vec<ClipShape>) {
        let name = self.doc.name(id);
        if SHAPES.contains(&name) {
            if let Some(path) = self.shape_path(id, vp, style.font_size) {
                out.push(ClipShape {
                    path,
                    transform: t,
                    rule: style.clip_rule,
                    clip: None,
                });
            }
        } else if name == "text" {
            for (path, _) in self.text_paths(id, style, vp) {
                out.push(ClipShape {
                    path: Arc::new(path),
                    transform: t,
                    rule: FillRule::NonZero,
                    clip: None,
                });
            }
        }
    }
}

/// Repeats odd-length dash arrays and drops all-zero arrays.
/// Maximum `stroke-dasharray` entries; longer lists are treated as invalid.
const MAX_DASH_ENTRIES: usize = 1024;

/// Repeats odd-length dash arrays and drops all-zero arrays.
fn normalized_dash(d: &[f32]) -> Arc<[f32]> {
    if d.is_empty()
        || d.len() > MAX_DASH_ENTRIES
        || d.iter().sum::<f32>().partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater)
    {
        return Arc::from([]);
    }
    let mut v = d.to_vec();
    if v.len() % 2 == 1 {
        v.extend_from_slice(d);
    }
    v.into()
}

/// Replaces a color's alpha with a 0..=1 float.
fn set_alpha(c: Color, a: f32) -> Color {
    let a = if a.is_finite() { a.clamp_safe(0.0, 1.0) } else { 0.0 };
    Color {
        a: (a * 255.0).round() as u8,
        ..c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declares_svg_reads_only_the_media_type() {
        assert!(declares_svg("data:image/svg+xml;base64,AAAA"));
        assert!(declares_svg(" data: Image/SVG+XML ,<svg/>"));
        assert!(!declares_svg("data:image/png;base64,AAAA"));
        assert!(!declares_svg("data:,<svg/>"));
        assert!(!declares_svg("#frag"));
    }

    #[test]
    fn nested_grants_halve_and_settle() {
        let doc = SvgDocument::parse(r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#).unwrap();
        let cache = DocCache::default();
        let input = doc.options.max_input_bytes / NESTED_INPUT_SHARE;
        let css = doc.options.max_css_work;
        let a = cache.reserve_nested(&doc, usize::MAX);
        assert_eq!((a.input, a.css_work), (input - input / 2, css - css / 2));
        // Unused parts come back; an overrun is taken from what is left.
        cache.settle_nested(a, NestedGrant { input: 10, css_work: 0 });
        let b = cache.reserve_nested(&doc, 100);
        assert_eq!(b.input, 100);
        cache.settle_nested(
            b,
            NestedGrant {
                input: usize::MAX,
                css_work: b.css_work,
            },
        );
        let c = cache.reserve_nested(&doc, usize::MAX);
        assert_eq!(c.input, 0);
        assert!(c.css_work <= css / 4 + 1);
    }
}
