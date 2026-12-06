// The README is the crate documentation (its Rust examples run as doctests).
#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
#![deny(missing_docs)]
// Kani 0.68 bundles a nightly from before `Vec::from_fn` was stabilized.
#![cfg_attr(kani, feature(vec_from_fn))]

mod color4;
mod css;
mod encoding;
/// Generates builder-style setters (`options.field(value)`) for structs
/// that are `#[non_exhaustive]` and therefore cannot be built with struct
/// literals outside this crate.
macro_rules! setters {
    ($ty:ident $(<$lt:lifetime>)? { $($field:ident : $fty:ty),* $(,)? }) => {
        impl $(<$lt>)? $ty $(<$lt>)? {
            $(
                #[doc = concat!("Sets the `", stringify!($field), "` field (builder style).")]
                #[must_use]
                pub fn $field(mut self, value: $fty) -> Self {
                    self.$field = value;
                    self
                }
            )*
        }
    };
}

pub mod filter;
pub mod geometry;
pub mod image;
mod inflate;
pub mod integration;
mod lexer;
mod num;
pub mod path;
pub mod raster;
pub mod scene;
pub mod stroke;
pub mod style;
pub mod transform;
mod xml;

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub use geometry::{Point, Polyline, Rect};
pub use path::{Path, PathError, PathSegment};
pub use raster::{Pixmap, RasterOptions, Rasterizer, RenderLimits, render_scene, render_scene_with_options};
pub use scene::{
    BlendMode, ClipPath, ClipShape, FillCommand, GlyphOutliner, GradientId, GradientStop, ImageCommand, ImageDecoder,
    LayerCommand, LinearGradient, Mask, MaskKind, Paint, PathId, PatternPaint, RadialGradient, SceneCommand,
    SpreadMethod, StrokeCommand, TextAnchor, TextOrientation, TextOutline, TextRequest, VectorScene,
};
pub use stroke::{LineCap, LineJoin, StrokeStyle};
pub use style::{Color, FillRule};
pub use transform::{Align, AspectRatio, Transform, ViewBox};

use css::{CssRule, Element as CssElement};
use style::parse_url;
use xml::{NodeId, NodeKind};

/// Errors produced while parsing or rendering an SVG document.
///
/// The enum is `#[non_exhaustive]`: match the variants you handle and keep
/// a wildcard arm. Every variant has a short [`Display`](fmt::Display)
/// message, and limit variants carry the limit that was hit.
///
/// ```
/// use svg_flat::{ParseOptions, SvgDocument, SvgError};
///
/// let svg = r#"<svg xmlns="http://www.w3.org/2000/svg"><g><g><g/></g></g></svg>"#;
/// match SvgDocument::parse_with_options(svg, &ParseOptions::default().max_depth(2)) {
///     Err(SvgError::TooDeep { limit }) => assert_eq!(limit, 2),
///     Err(other) => panic!("unexpected error: {other}"),
///     Ok(_) => panic!("the document is deeper than 2"),
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SvgError {
    /// The input is not valid in its encoding (UTF-8, UTF-16).
    InvalidEncoding,
    /// The XML declaration names an encoding svg-flat does not support.
    UnsupportedEncoding {
        /// The declared encoding (lower-cased, truncated).
        encoding: String,
    },
    /// A gzip-compressed (`.svgz`) input is corrupt.
    Decompress {
        /// Description.
        message: &'static str,
    },
    /// The input exceeds [`ParseOptions::max_input_bytes`].
    InputTooLarge {
        /// Configured limit.
        limit: usize,
    },
    /// Malformed XML.
    Xml {
        /// Byte offset of the error.
        position: usize,
        /// Description.
        message: String,
    },
    /// The root element is not `<svg>`.
    NotSvg,
    /// More XML nodes (elements and text nodes) than
    /// [`ParseOptions::max_nodes`].
    TooManyNodes {
        /// Configured limit.
        limit: usize,
    },
    /// Element nesting (including through references) deeper than [`ParseOptions::max_depth`].
    TooDeep {
        /// Configured limit.
        limit: usize,
    },
    /// Reference expansion (`<use>`, `clip-path`) would exceed
    /// [`ParseOptions::max_expanded_nodes`] ("billion laughs" guard).
    ExpansionLimit {
        /// Configured limit.
        limit: usize,
    },
    /// A reference cycle (e.g. a `<use>` that ends up referencing itself).
    CyclicReference {
        /// The `id` at which the cycle was detected.
        id: String,
    },
    /// A reference to an external resource (only local `#id` fragments are allowed).
    ExternalReference {
        /// The offending reference.
        href: String,
    },
    /// An element has more attributes than [`ParseOptions::max_attributes`].
    TooManyAttributes {
        /// Configured limit.
        limit: usize,
    },
    /// Stylesheet matching would exceed [`ParseOptions::max_css_work`].
    StyleTooComplex {
        /// Configured limit.
        limit: usize,
    },
    /// Rendering was cancelled through [`RenderOptions::cancel`].
    Cancelled,
    /// The requested output size is zero or exceeds [`raster::MAX_PIXELS`].
    InvalidSize {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },
    /// Adding to a [`VectorScene`] would exceed
    /// [`RenderLimits::max_scene_commands`] (each draw and each layer counts).
    SceneCommandLimit {
        /// The configured limit.
        limit: usize,
    },
    /// A [`VectorScene`] layer would nest deeper than
    /// [`scene::MAX_LAYER_NESTING`].
    LayerNesting {
        /// The nesting limit.
        limit: usize,
    },
    /// [`VectorScene::pop_layer`] was called with no layer open.
    UnbalancedLayer,
    /// Text given to [`TextRequest::layout`] or [`VectorScene::push_text`]
    /// has more than [`scene::MAX_TEXT_CHARS`] characters.
    TextTooLong {
        /// The character limit.
        limit: usize,
    },
    /// The root `<svg>` has `width="0"` or `height="0"`, which disables
    /// its rendering (SVG 2 §8.2): [`SvgDocument::size`] is zero on that
    /// axis and there is nothing to draw.
    EmptyViewport,
    /// [`RasterOptions::scale`] is not finite and positive.
    InvalidScale,
}

impl fmt::Display for SvgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SvgError::InvalidEncoding => write!(f, "input is not valid in its text encoding"),
            SvgError::UnsupportedEncoding { encoding } => write!(f, "unsupported encoding: {encoding}"),
            SvgError::Decompress { message } => write!(f, "invalid gzip data: {message}"),
            SvgError::InputTooLarge { limit } => write!(f, "input exceeds {limit} bytes"),
            SvgError::Xml { position, message } => write!(f, "XML error at byte {position}: {message}"),
            SvgError::NotSvg => write!(f, "root element is not <svg>"),
            SvgError::TooManyNodes { limit } => write!(f, "document has more than {limit} nodes"),
            SvgError::TooDeep { limit } => write!(f, "document nesting exceeds depth {limit}"),
            SvgError::ExpansionLimit { limit } => {
                write!(f, "reference expansion exceeds {limit} nodes")
            }
            SvgError::CyclicReference { id } => write!(f, "cyclic reference involving #{id}"),
            SvgError::ExternalReference { href } => write!(f, "external reference rejected: {href}"),
            SvgError::TooManyAttributes { limit } => write!(f, "element has more than {limit} attributes"),
            SvgError::StyleTooComplex { limit } => write!(f, "stylesheet matching exceeds {limit} steps"),
            SvgError::Cancelled => write!(f, "rendering was cancelled"),
            SvgError::InvalidSize { width, height } => write!(f, "invalid output size {width}x{height}"),
            SvgError::SceneCommandLimit { limit } => write!(f, "scene exceeds {limit} commands"),
            SvgError::LayerNesting { limit } => write!(f, "scene layers nest deeper than {limit}"),
            SvgError::UnbalancedLayer => write!(f, "pop_layer without an open layer"),
            SvgError::TextTooLong { limit } => write!(f, "text exceeds {limit} characters"),
            SvgError::EmptyViewport => write!(f, "width or height of the root <svg> is zero"),
            SvgError::InvalidScale => write!(f, "raster scale is not finite and positive"),
        }
    }
}

impl std::error::Error for SvgError {}

// Documents, scenes and pixmaps can be shared with or moved to other
// threads (render one document from several threads, build a scene on a
// worker, hand a pixmap to a UI thread). These assertions make losing
// that a compile error rather than a silent breaking change.
const _: () = {
    const fn send_sync<T: Send + Sync>() {}
    send_sync::<SvgDocument>();
    send_sync::<SvgError>();
    send_sync::<ParseOptions>();
    send_sync::<VectorScene>();
    send_sync::<SceneCommand>();
    send_sync::<Pixmap>();
    send_sync::<Rasterizer>();
    send_sync::<RasterOptions<'static>>();
    send_sync::<RenderLimits>();
    send_sync::<Path>();
    send_sync::<PathError>();
    send_sync::<filter::Filter>();
};

/// Hard ceiling for [`ParseOptions::max_depth`].
///
/// Rendering walks the tree with a heap-allocated work list, so thread
/// stack use does not grow with nesting. The ceiling is a resource bound:
/// it caps the work list (a few hundred bytes per level), `<use>` chains
/// and the per-element ancestor walks, whatever the options say.
pub const MAX_DEPTH_CEILING: usize = 4096;

/// Limits and policies applied while parsing.
///
/// The defaults suit untrusted input on a desktop or server; tighten them
/// for constrained hosts. The struct is `#[non_exhaustive]`, so build it
/// from [`ParseOptions::default`] with the builder-style setters:
///
/// ```
/// use svg_flat::{ColorScheme, ParseOptions};
///
/// let options = ParseOptions::default()
///     .max_input_bytes(1 << 20)
///     .max_nodes(10_000)
///     .color_scheme(ColorScheme::Dark);
/// assert_eq!(options.max_nodes, 10_000);
/// assert!(options.reject_external_references);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParseOptions {
    /// Maximum input size in bytes, after `.svgz` decompression: larger
    /// input fails with [`SvgError::InputTooLarge`]. SVG images nested as
    /// `data:` URIs share a quarter of it, decoded or parsed, over the
    /// document's lifetime.
    ///
    /// Default: 64 MiB.
    pub max_input_bytes: usize,
    /// Maximum number of XML nodes (elements + text nodes); more fail with
    /// [`SvgError::TooManyNodes`].
    ///
    /// Default: 1,000,000.
    pub max_nodes: usize,
    /// Maximum nesting depth, both in the XML tree and through references.
    /// Values above [`MAX_DEPTH_CEILING`] are clamped to it.
    ///
    /// Rendering does not recurse per level, so this is a resource bound,
    /// not a stack-size concern: any value up to the ceiling renders on
    /// small thread stacks. Deeper documents fail with
    /// [`SvgError::TooDeep`].
    ///
    /// Default: 128.
    pub max_depth: usize,
    /// Maximum total weight after expanding all `<use>` and `clip-path`
    /// references. Every element weighs 1 plus 1 per 16 bytes of geometry
    /// data (`d`, `points`), so heavy paths referenced many times are
    /// bounded as well as deep reference fan-out ("billion laughs").
    /// Exceeding it fails with [`SvgError::ExpansionLimit`].
    ///
    /// Default: 8,000,000.
    pub max_expanded_nodes: usize,
    /// Maximum number of attributes on a single element; more fail with
    /// [`SvgError::TooManyAttributes`].
    ///
    /// Default: 1024.
    pub max_attributes: usize,
    /// Maximum work units spent matching `<style>` rules against elements.
    /// Every compound selector tried costs a unit (those inside `:is()`,
    /// `:not()` and `:where()` included), every attribute lookup costs the
    /// attribute names it compares, and long class and attribute values and
    /// sibling walks cost more. Exceeding it fails with
    /// [`SvgError::StyleTooComplex`]. Together with the other limits this
    /// bounds parse time: parsing has no cancellation flag (about half a
    /// second at the default on a laptop, on the worst shapes measured).
    /// SVG images nested as `data:` URIs share one more such budget.
    ///
    /// Default: 50,000,000.
    pub max_css_work: usize,
    /// Reject external references (`href="file.svg#x"`, `url(http://…)`).
    /// When `false`, they are silently ignored instead. Nothing external
    /// is ever fetched either way.
    ///
    /// Default: `true`.
    pub reject_external_references: bool,
    /// Reject documents whose references form a cycle (`<use>`,
    /// `clip-path`, `mask`, markers, patterns, filters, gradient `href`)
    /// with [`SvgError::CyclicReference`]. When `false`, the cycle is cut
    /// where it closes: the reference that would re-enter an element being
    /// rendered draws nothing, as browsers do. Rendering stays bounded
    /// either way.
    ///
    /// Default: `true`.
    pub reject_cyclic_references: bool,
    /// The color scheme `@media (prefers-color-scheme: …)` rules in
    /// `<style>` sheets are evaluated against.
    ///
    /// Default: [`ColorScheme::Light`].
    pub color_scheme: ColorScheme,
}

/// A user color-scheme preference (`prefers-color-scheme`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColorScheme {
    /// A light background with dark content (the default).
    #[default]
    Light,
    /// A dark background with light content.
    Dark,
}

impl Default for ParseOptions {
    fn default() -> Self {
        ParseOptions {
            max_input_bytes: 64 * 1024 * 1024,
            max_nodes: 1_000_000,
            max_depth: 128,
            max_expanded_nodes: 8_000_000,
            max_attributes: 1024,
            max_css_work: 50_000_000,
            reject_external_references: true,
            reject_cyclic_references: true,
            color_scheme: ColorScheme::Light,
        }
    }
}

setters!(ParseOptions {
    max_input_bytes: usize,
    max_nodes: usize,
    max_depth: usize,
    max_expanded_nodes: usize,
    max_attributes: usize,
    max_css_work: usize,
    reject_external_references: bool,
    reject_cyclic_references: bool,
    color_scheme: ColorScheme,
});

setters!(RenderOptions<'a> {
    tolerance: f32,
    glyph_outliner: Option<&'a dyn GlyphOutliner>,
    limits: RenderLimits,
    cancel: Option<&'a AtomicBool>,
    image_decoder: Option<&'a dyn ImageDecoder>,
    languages: &'a [&'a str],
    threads: usize,
});

/// Options for [`SvgDocument::flatten_with_options`] and
/// [`SvgDocument::render_rgba_with_options`].
///
/// The struct is `#[non_exhaustive]`: start from
/// [`RenderOptions::default`] and chain the builder-style setters. It
/// borrows the host's plugins and cancel flag, so it is cheap to copy.
///
/// ```
/// use std::sync::atomic::AtomicBool;
/// use svg_flat::{Color, RenderLimits, RenderOptions, SvgDocument};
///
/// let cancel = AtomicBool::new(false); // set from a timer thread for a deadline
/// let opts = RenderOptions::default()
///     .limits(RenderLimits::default().max_pixel_work(1 << 28))
///     .cancel(Some(&cancel))
///     .languages(&["fr", "en"])
///     .threads(4);
///
/// let doc = SvgDocument::parse(r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"/>"#)?;
/// let pixmap = doc.render_rgba_with_options(4, 4, Color::BLACK, &opts)?;
/// assert_eq!(pixmap.width(), 4);
/// # Ok::<(), svg_flat::SvgError>(())
/// ```
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct RenderOptions<'a> {
    /// Curve flattening tolerance in device pixels (CPU rasterizer):
    /// smaller is smoother and slower.
    ///
    /// Default: 0.1.
    pub tolerance: f32,
    /// Optional text shaper that provides glyph outlines for `<text>`.
    /// Without one, text is skipped. See the [`integration`] guide.
    ///
    /// Default: `None`.
    pub glyph_outliner: Option<&'a dyn GlyphOutliner>,
    /// Scene-building and rasterizer resource limits.
    ///
    /// Default: [`RenderLimits::default`].
    pub limits: RenderLimits,
    /// Cooperative cancellation flag, checked while building the scene,
    /// between draw commands, every few rows of a fill and every few rows
    /// of each filter primitive. Set it from another thread to bound render
    /// time; the render then fails with [`SvgError::Cancelled`].
    ///
    /// Default: `None`.
    pub cancel: Option<&'a AtomicBool>,
    /// Optional decoder for embedded image formats other than PNG and SVG
    /// (JPEG, GIF, WebP, …). Without one, such images are skipped. See the
    /// [`integration`] guide.
    ///
    /// Default: `None`.
    pub image_decoder: Option<&'a dyn ImageDecoder>,
    /// User languages for `systemLanguage` (BCP 47 tags, preferred first).
    ///
    /// Default: `["en"]`.
    pub languages: &'a [&'a str],
    /// Rasterizer threads (see [`RasterOptions::threads`]). `0` or `1`, the
    /// default, renders on the calling thread only.
    ///
    /// Default: 1.
    pub threads: usize,
}

impl Default for RenderOptions<'_> {
    fn default() -> Self {
        RenderOptions {
            tolerance: 0.1,
            glyph_outliner: None,
            limits: RenderLimits::default(),
            cancel: None,
            image_decoder: None,
            languages: &["en"],
            threads: 1,
        }
    }
}

impl fmt::Debug for RenderOptions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenderOptions")
            .field("tolerance", &self.tolerance)
            .field("glyph_outliner", &self.glyph_outliner.is_some())
            .field("limits", &self.limits)
            .field("cancel", &self.cancel)
            .field("languages", &self.languages)
            .field("image_decoder", &self.image_decoder.is_some())
            .field("threads", &self.threads)
            .finish()
    }
}

/// A parsed, validated SVG document.
///
/// Parsing checks every limit in [`ParseOptions`] and the reference graph
/// (cycles, external references, expansion size) up front, so a document
/// that parses can be rendered at any size without further errors other
/// than an invalid output size, cancellation, or a root `width` or
/// `height` of zero ([`SvgError::EmptyViewport`]).
///
/// `SvgDocument` is `Send + Sync`. Clones are cheap to flatten: they share
/// the cache of parsed geometry and gradient stops, as do several threads
/// rendering one document.
///
/// ```
/// use svg_flat::{Color, ParseOptions, SvgDocument};
///
/// let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8">
///     <rect width="8" height="8" fill="red"/>
/// </svg>"#;
/// let doc = SvgDocument::parse_with_options(svg, &ParseOptions::default().max_nodes(1_000))?;
/// assert_eq!(doc.size(), (16.0, 8.0));
///
/// let pixmap = doc.try_render_rgba(16, 8, Color::BLACK)?;
/// assert_eq!(pixmap.pixel(2, 2), Some(Color::rgb(255, 0, 0)));
/// assert_eq!(pixmap.pixel(12, 2), Some(Color::TRANSPARENT));
/// # Ok::<(), svg_flat::SvgError>(())
/// ```
#[derive(Clone, Debug)]
pub struct SvgDocument {
    nodes: Vec<xml::Node>,
    root: NodeId,
    ids: HashMap<String, NodeId>,
    /// Cascaded presentation properties per node (attributes < CSS < `style`).
    props: Vec<Vec<style::Decl>>,
    /// Parent element per node (`usize::MAX` for the root and text).
    parents: Vec<NodeId>,
    /// Attribute positions sorted by name, for every element with more than
    /// [`WIDE_ELEMENT_ATTRS`] attributes, ordered by node id: lookups on wide
    /// elements are binary searches instead of linear scans.
    attr_index: Vec<(NodeId, Box<[u32]>)>,
    options: ParseOptions,
    width: f32,
    height: f32,
    view_box: Option<ViewBox>,
    aspect: AspectRatio,
    /// Work shared by every flatten of this document (clones share it too).
    cache: Arc<scene::DocCache>,
}

impl SvgDocument {
    /// Parses an SVG document with default [`ParseOptions`].
    ///
    /// # Errors
    ///
    /// Any [`SvgError`] about the input: malformed XML
    /// ([`SvgError::Xml`]), a root element other than `<svg>`, an exceeded
    /// [`ParseOptions`] limit, or a cyclic or external reference that the
    /// options reject.
    pub fn parse(svg: &str) -> Result<SvgDocument, SvgError> {
        Self::parse_with_options(svg, &ParseOptions::default())
    }

    /// Parses an SVG document from raw bytes: plain or gzip-compressed
    /// (`.svgz`), UTF-8 or UTF-16 (BOM or XML signature), or a single-byte
    /// encoding (ISO-8859-1/2/15, Windows-1250/1251/1252, KOI8-R) when the
    /// XML declaration says so.
    ///
    /// # Errors
    ///
    /// As [`parse`](Self::parse), plus [`SvgError::InvalidEncoding`],
    /// [`SvgError::UnsupportedEncoding`] and [`SvgError::Decompress`] for
    /// input that cannot be decoded.
    pub fn from_bytes(data: &[u8]) -> Result<SvgDocument, SvgError> {
        Self::from_bytes_with_options(data, &ParseOptions::default())
    }

    /// Like [`from_bytes`](Self::from_bytes) with custom options. The
    /// decompressed size of `.svgz` input is bounded by
    /// [`ParseOptions::max_input_bytes`].
    ///
    /// # Errors
    ///
    /// As [`from_bytes`](Self::from_bytes).
    pub fn from_bytes_with_options(data: &[u8], options: &ParseOptions) -> Result<SvgDocument, SvgError> {
        if data.len() > options.max_input_bytes {
            return Err(SvgError::InputTooLarge {
                limit: options.max_input_bytes,
            });
        }
        let s = encoding::decode(data, options)?;
        Self::parse_with_options(&s, options)
    }

    /// Parses an SVG document with custom options.
    ///
    /// # Errors
    ///
    /// Any [`SvgError`] about the input: malformed XML
    /// ([`SvgError::Xml`]), a root element other than `<svg>`, an exceeded
    /// [`ParseOptions`] limit, or a cyclic or external reference that the
    /// options reject.
    pub fn parse_with_options(svg: &str, options: &ParseOptions) -> Result<SvgDocument, SvgError> {
        // No setting may lift the depth above the ceiling (a resource bound).
        let options = &ParseOptions {
            max_depth: options.max_depth.min(MAX_DEPTH_CEILING),
            ..options.clone()
        };
        if svg.len() > options.max_input_bytes {
            return Err(SvgError::InputTooLarge {
                limit: options.max_input_bytes,
            });
        }
        let tree = xml::parse(svg, options.max_nodes, options.max_depth, options.max_attributes)?;
        let attr_index = build_attr_index(&tree.nodes);
        let mut doc = SvgDocument {
            nodes: tree.nodes,
            root: tree.root,
            ids: HashMap::new(),
            props: Vec::new(),
            parents: Vec::new(),
            attr_index,
            options: options.clone(),
            width: 100.0,
            height: 100.0,
            view_box: None,
            aspect: AspectRatio::default(),
            cache: Arc::default(),
        };
        if doc.name(doc.root) != "svg" {
            return Err(SvgError::NotSvg);
        }
        for id in 0..doc.nodes.len() {
            if let Some(v) = doc.attr(id, "id") {
                let v = v.trim().to_string();
                doc.ids.entry(v).or_insert(id);
            }
        }
        doc.compute_props()?;
        doc.validate()?;

        let root = doc.root;
        doc.view_box = doc.attr(root, "viewBox").and_then(ViewBox::parse);
        doc.aspect = doc
            .attr(root, "preserveAspectRatio")
            .map(AspectRatio::parse)
            .unwrap_or_default();
        let dim = |doc: &SvgDocument, name: &str, fallback: f32| -> f32 {
            match doc.attr(root, name).and_then(style::Length::parse) {
                Some(l) if l.unit != style::Unit::Percent => {
                    let v = l.resolve(16.0, fallback);
                    // SVG 2 §8.2: zero disables rendering; a negative or
                    // non-finite value is an error, which falls back.
                    if v == 0.0 {
                        0.0
                    } else if v > 0.0 && v.is_finite() {
                        v
                    } else {
                        fallback
                    }
                }
                _ => fallback,
            }
        };
        let (vbw, vbh) = doc.view_box.map_or((100.0, 100.0), |v| (v.width, v.height));
        doc.width = dim(&doc, "width", vbw);
        doc.height = dim(&doc, "height", vbh);
        Ok(doc)
    }

    /// Intrinsic size in CSS pixels (from `width`/`height`, else the `viewBox`, else 100×100).
    ///
    /// An explicit `width="0"` or `height="0"` (in any absolute unit) gives
    /// 0 on that axis: SVG 2 §8.2 says a zero size disables rendering, so
    /// [`is_empty_viewport`](Self::is_empty_viewport) is then `true` and
    /// the document draws nothing. A negative, non-finite, percentage or
    /// unparsable value falls back to the `viewBox` size (or 100), as if
    /// the attribute were absent.
    ///
    /// ```
    /// use svg_flat::{Color, SvgDocument, SvgError};
    ///
    /// let doc = SvgDocument::parse(r#"<svg xmlns="http://www.w3.org/2000/svg" width="0" viewBox="0 0 8 8"><rect width="8" height="8"/></svg>"#)?;
    /// assert_eq!(doc.size(), (0.0, 8.0));
    /// assert!(doc.is_empty_viewport());
    /// assert_eq!(doc.try_render_rgba(8, 8, Color::BLACK), Err(SvgError::EmptyViewport));
    /// # Ok::<(), SvgError>(())
    /// ```
    #[must_use]
    pub fn size(&self) -> (f32, f32) {
        (self.width, self.height)
    }

    /// Whether the root `width` or `height` is zero, which disables
    /// rendering (SVG 2 §8.2). Such a document flattens to a scene without
    /// commands, [`render_rgba`](Self::render_rgba) returns an empty
    /// (0×0) pixmap, the fallible render and flatten methods return
    /// [`SvgError::EmptyViewport`], and
    /// [`VectorScene::push_document`] and SVG `<image>` elements that
    /// reference it add nothing.
    #[must_use]
    pub fn is_empty_viewport(&self) -> bool {
        self.width == 0.0 || self.height == 0.0
    }

    /// The root `viewBox`, if any.
    #[must_use]
    pub fn view_box(&self) -> Option<ViewBox> {
        self.view_box
    }

    /// The root `preserveAspectRatio`.
    #[must_use]
    pub fn aspect_ratio(&self) -> AspectRatio {
        self.aspect
    }

    /// Resolves the document into a [`VectorScene`] for a `target_width` ×
    /// `target_height` pixel viewport. `current_color` is the initial value
    /// of the CSS `color` property (used by `currentColor`).
    #[must_use]
    pub fn flatten(&self, target_width: u32, target_height: u32, current_color: Color) -> VectorScene {
        self.flatten_with_options(target_width, target_height, current_color, &RenderOptions::default())
    }

    /// Like [`flatten`](Self::flatten) with custom [`RenderOptions`].
    #[must_use]
    pub fn flatten_with_options(
        &self,
        target_width: u32,
        target_height: u32,
        current_color: Color,
        options: &RenderOptions<'_>,
    ) -> VectorScene {
        let mut scene = VectorScene::default();
        self.flatten_into(&mut scene, target_width, target_height, current_color, options);
        scene
    }

    /// Like [`flatten_with_options`](Self::flatten_with_options), but
    /// writes into `scene`, replacing its contents and reusing its memory:
    /// a host that redraws every frame keeps one scene and avoids
    /// reallocating the command list. Geometry and gradient stops are
    /// cached by the document, so repeated flattens also skip parsing.
    pub fn flatten_into(
        &self,
        scene: &mut VectorScene,
        target_width: u32,
        target_height: u32,
        current_color: Color,
        options: &RenderOptions<'_>,
    ) {
        scene::build_scene_into(scene, self, target_width, target_height, current_color, options);
    }

    /// Like [`flatten_with_options`](Self::flatten_with_options), but
    /// reports cancellation through [`RenderOptions::cancel`] as an error
    /// instead of returning an empty scene. Scene building polls the flag
    /// regularly, so even very large documents stop promptly.
    ///
    /// # Errors
    ///
    /// [`SvgError::EmptyViewport`] when the root `width` or `height` is
    /// zero ([`is_empty_viewport`](Self::is_empty_viewport)), and
    /// [`SvgError::Cancelled`] when the cancel flag is set.
    pub fn try_flatten_with_options(
        &self,
        target_width: u32,
        target_height: u32,
        current_color: Color,
        options: &RenderOptions<'_>,
    ) -> Result<VectorScene, SvgError> {
        if self.is_empty_viewport() {
            return Err(SvgError::EmptyViewport);
        }
        let scene = self.flatten_with_options(target_width, target_height, current_color, options);
        if options
            .cancel
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(SvgError::Cancelled);
        }
        Ok(scene)
    }

    /// Renders the document into a straight-alpha `RGBA8` [`Pixmap`].
    ///
    /// Returns an empty (0×0) pixmap when the size is zero or exceeds
    /// [`raster::MAX_PIXELS`], or when the root `width` or `height` is zero
    /// ([`is_empty_viewport`](Self::is_empty_viewport)); use
    /// [`try_render_rgba`](Self::try_render_rgba) to get an error instead.
    #[must_use]
    pub fn render_rgba(&self, width: u32, height: u32, current_color: Color) -> Pixmap {
        self.try_render_rgba(width, height, current_color)
            .unwrap_or_else(|_| Pixmap::empty())
    }

    /// Renders the document, failing on invalid output sizes.
    ///
    /// # Errors
    ///
    /// [`SvgError::InvalidSize`] when `width × height` is zero or exceeds
    /// [`raster::MAX_PIXELS`], and [`SvgError::EmptyViewport`] when the
    /// root `width` or `height` is zero.
    pub fn try_render_rgba(&self, width: u32, height: u32, current_color: Color) -> Result<Pixmap, SvgError> {
        self.render_rgba_with_options(width, height, current_color, &RenderOptions::default())
    }

    /// Renders the document with custom [`RenderOptions`].
    ///
    /// # Errors
    ///
    /// [`SvgError::InvalidSize`] when `width × height` is zero or exceeds
    /// [`raster::MAX_PIXELS`] (checked first), [`SvgError::EmptyViewport`]
    /// when the root `width` or `height` is zero
    /// ([`is_empty_viewport`](Self::is_empty_viewport)), and
    /// [`SvgError::Cancelled`] when [`RenderOptions::cancel`] is set before
    /// rendering finishes.
    ///
    /// ```
    /// use std::sync::atomic::AtomicBool;
    /// use svg_flat::{Color, RenderOptions, SvgDocument, SvgError};
    ///
    /// let doc = SvgDocument::parse(r#"<svg xmlns="http://www.w3.org/2000/svg"><circle r="40"/></svg>"#)?;
    /// // Another thread would set the flag to stop a long render.
    /// let cancel = AtomicBool::new(true);
    /// let options = RenderOptions::default().cancel(Some(&cancel)).tolerance(0.25);
    /// assert_eq!(doc.render_rgba_with_options(64, 64, Color::BLACK, &options), Err(SvgError::Cancelled));
    /// # Ok::<(), SvgError>(())
    /// ```
    pub fn render_rgba_with_options(
        &self,
        width: u32,
        height: u32,
        current_color: Color,
        options: &RenderOptions<'_>,
    ) -> Result<Pixmap, SvgError> {
        let n = width as u64 * height as u64;
        if n == 0 || n > raster::MAX_PIXELS {
            return Err(SvgError::InvalidSize { width, height });
        }
        if self.is_empty_viewport() {
            return Err(SvgError::EmptyViewport);
        }
        let scene = self.flatten_with_options(width, height, current_color, options);
        if options
            .cancel
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(SvgError::Cancelled);
        }
        let raster = RasterOptions {
            tolerance: options.tolerance,
            limits: options.limits,
            cancel: options.cancel,
            threads: options.threads,
            ..RasterOptions::default()
        };
        render_scene_with_options(&scene, &raster)
    }

    // ----- internal accessors -------------------------------------------------

    pub(crate) fn root(&self) -> NodeId {
        self.root
    }

    pub(crate) fn max_depth(&self) -> usize {
        self.options.max_depth
    }

    pub(crate) fn max_expanded(&self) -> usize {
        self.options.max_expanded_nodes
    }

    pub(crate) fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub(crate) fn cache(&self) -> &scene::DocCache {
        &self.cache
    }

    /// Element name (empty for text nodes).
    pub(crate) fn name(&self, id: NodeId) -> &str {
        match &self.nodes[id].kind {
            NodeKind::Element { name, .. } => name,
            NodeKind::Text(_) => "",
        }
    }

    pub(crate) fn text(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].kind {
            NodeKind::Text(t) => Some(t),
            NodeKind::Element { .. } => None,
        }
    }

    /// The value of attribute `name` on element `id`: a linear scan on
    /// elements with up to [`WIDE_ELEMENT_ATTRS`] attributes, a binary search
    /// of the attribute index on wider ones.
    pub(crate) fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        let NodeKind::Element { attrs, .. } = &self.nodes[id].kind else {
            return None;
        };
        if attrs.len() > WIDE_ELEMENT_ATTRS
            && let Ok(k) = self.attr_index.binary_search_by_key(&id, |&(n, _)| n)
            && let Some((_, index)) = self.attr_index.get(k)
        {
            let at = |i: u32| attrs.get(i as usize);
            let p = index.partition_point(|&i| at(i).is_some_and(|a| a.name.as_str() < name));
            return index
                .get(p)
                .and_then(|&i| at(i))
                .filter(|a| a.name == name)
                .map(|a| a.value.as_str());
        }
        attrs.iter().find(|a| a.name == name).map(|a| a.value.as_str())
    }

    /// The number of attributes of element `id` (0 for text).
    pub(crate) fn attr_count(&self, id: NodeId) -> usize {
        match &self.nodes[id].kind {
            NodeKind::Element { attrs, .. } => attrs.len(),
            NodeKind::Text(_) => 0,
        }
    }

    pub(crate) fn href(&self, id: NodeId) -> Option<&str> {
        self.attr(id, "href").or_else(|| self.attr(id, "xlink:href"))
    }

    pub(crate) fn prop(&self, id: NodeId, name: &str) -> Option<&str> {
        self.props.get(id)?.iter().find(|(n, _)| *n == name).map(|(_, v)| &**v)
    }

    /// The parent element of `id`, if any.
    pub(crate) fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.parents.get(id).copied().filter(|&p| p != usize::MAX)
    }

    pub(crate) fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id].children
    }

    pub(crate) fn is_element(&self, id: NodeId) -> bool {
        self.nodes
            .get(id)
            .is_some_and(|n| matches!(n.kind, NodeKind::Element { .. }))
    }

    pub(crate) fn element_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.nodes[id]
            .children
            .iter()
            .copied()
            .filter(move |&c| matches!(self.nodes[c].kind, NodeKind::Element { .. }))
    }

    /// Resolves a local `#id` reference.
    pub(crate) fn resolve_fragment(&self, href: &str) -> Option<NodeId> {
        let frag = href.trim().strip_prefix('#')?;
        self.ids.get(frag).copied()
    }

    // ----- parse-time processing --------------------------------------------

    /// Computes the cascaded presentation properties of every element:
    /// presentation attributes < `<style>` rules (by specificity, then
    /// source order) < inline `style`, then the same order again for
    /// `!important` declarations.
    ///
    /// Rules are bucketed by their subject's id, class or tag so each element
    /// only tests candidate rules; bare `*` rules are folded once. All
    /// matching work (including selector backtracking, attribute lookups by
    /// the names they compare, and value sizes) is bounded by
    /// [`ParseOptions::max_css_work`].
    fn compute_props(&mut self) -> Result<(), SvgError> {
        let mut rules: Vec<CssRule> = Vec::new();
        for id in 0..self.nodes.len() {
            if self.name(id) == "style" {
                let ty = self.attr(id, "type").unwrap_or("text/css").trim();
                // MIME types are case-insensitive.
                if ty.is_empty() || ty.eq_ignore_ascii_case("text/css") {
                    let css: String = self.children(id).iter().filter_map(|&c| self.text(c)).collect();
                    css::parse_stylesheet(&css, self.options.color_scheme, &mut rules);
                }
            }
        }
        rules.sort_by(|a, b| {
            a.selector
                .specificity()
                .cmp(&b.selector.specificity())
                .then(a.order.cmp(&b.order))
        });

        // Structural links for combinators and pseudo-classes.
        let n = self.nodes.len();
        let mut parent = vec![usize::MAX; n];
        let mut prev = vec![usize::MAX; n];
        let mut next = vec![usize::MAX; n];
        for id in 0..n {
            let mut last = usize::MAX;
            for c in self.element_children(id) {
                parent[c] = id;
                prev[c] = last;
                if last != usize::MAX {
                    next[last] = c;
                }
                last = c;
            }
        }
        // Sibling positions for :nth-*() (1-based, among all element
        // siblings and among same-named ones), computed in O(n).
        let mut index = vec![0u32; n];
        let mut count = vec![0u32; n];
        let mut type_index = vec![0u32; n];
        let mut type_count = vec![0u32; n];
        if !rules.is_empty() {
            let mut seen: HashMap<&str, u32> = HashMap::new();
            for id in 0..n {
                seen.clear();
                let mut k = 0u32;
                for c in self.element_children(id) {
                    k = k.saturating_add(1);
                    index[c] = k;
                    let t = seen.entry(self.name(c)).or_insert(0);
                    *t = t.saturating_add(1);
                    type_index[c] = *t;
                }
                for c in self.element_children(id) {
                    count[c] = k;
                    type_count[c] = seen.get(self.name(c)).copied().unwrap_or(0);
                }
            }
        }
        // `id` and `class` per element, looked up once: compound tests read
        // them in O(1) however many attributes the element has.
        let (mut el_ids, mut el_classes): (Vec<Option<&str>>, Vec<&str>) = (Vec::new(), Vec::new());
        if !rules.is_empty() {
            el_ids = (0..n).map(|id| self.attr(id, "id").map(str::trim)).collect();
            el_classes = (0..n).map(|id| self.attr(id, "class").unwrap_or("")).collect();
        }
        let tree = Tree {
            doc: self,
            ids: &el_ids,
            classes: &el_classes,
            parent: &parent,
            prev: &prev,
            next: &next,
            positions: (!rules.is_empty()).then_some([&index[..], &count[..], &type_index[..], &type_count[..]]),
        };

        // Index: bare universal rules folded; others bucketed by subject.
        let (mut universal, mut universal_imp): (Vec<style::Decl>, Vec<style::Decl>) = (Vec::new(), Vec::new());
        let mut by_id: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_class: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_tag: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut any: Vec<usize> = Vec::new();
        for (i, rule) in rules.iter().enumerate() {
            let subject = rule.selector.subject();
            if rule.selector.is_bare_universal() {
                for (n, v) in rule.declarations.iter() {
                    set_prop(&mut universal, n, v);
                }
                for (n, v) in rule.important.iter() {
                    set_prop(&mut universal_imp, n, v);
                }
            } else if let Some(id) = &subject.id {
                by_id.entry(id.as_str()).or_default().push(i);
            } else if let Some(class) = subject.classes.first() {
                by_class.entry(class.as_str()).or_default().push(i);
            } else if let Some(tag) = &subject.tag {
                by_tag.entry(tag.as_str()).or_default().push(i);
            } else {
                any.push(i);
            }
        }

        let budget = self.options.max_css_work;
        let mut work = 0usize;
        let mut candidates: Vec<usize> = Vec::new();
        let mut class_list: Vec<&str> = Vec::new();
        let mut props = Vec::with_capacity(n);
        for id in 0..n {
            let mut list: Vec<style::Decl> = Vec::new();
            if let NodeKind::Element { name, attrs } = &self.nodes[id].kind {
                for a in attrs {
                    if let Some(pn) = style::presentation_name(&a.name)
                        && !style::CSS_ONLY_PROPERTIES.contains(&pn)
                        && a.value.len() <= style::MAX_PROPERTY_LEN
                    {
                        set_prop(&mut list, pn, &Arc::from(a.value.trim()));
                    }
                }
                candidates.clear();
                if !rules.is_empty() {
                    let el_id = el_ids.get(id).copied().flatten();
                    class_list.clear();
                    class_list.extend(el_classes.get(id).copied().unwrap_or("").split_ascii_whitespace());
                    work = work.saturating_add(class_list.len());
                    class_list.sort_unstable();
                    class_list.dedup();
                    let mut add = |v: &Vec<usize>, work: &mut usize| {
                        *work = work.saturating_add(v.len());
                        if *work <= budget {
                            candidates.extend_from_slice(v);
                        }
                    };
                    if let Some(v) = el_id.and_then(|i| by_id.get(i)) {
                        add(v, &mut work);
                    }
                    for class in &class_list {
                        if let Some(v) = by_class.get(class) {
                            add(v, &mut work);
                        }
                    }
                    if let Some(v) = by_tag.get(name.as_str()) {
                        add(v, &mut work);
                    }
                    add(&any, &mut work);
                    if work > budget {
                        return Err(SvgError::StyleTooComplex { limit: budget });
                    }
                    // Indices follow the sorted (specificity, order) rule list.
                    candidates.sort_unstable();
                    candidates.dedup();
                    let el = TreeEl { tree: &tree, id };
                    candidates.retain(|&ri| rules[ri].selector.matches(el, &mut work, budget));
                    if work > budget {
                        return Err(SvgError::StyleTooComplex { limit: budget });
                    }
                    for (n, v) in &universal {
                        work = work.saturating_add(1 + v.len() / 32);
                        set_prop(&mut list, n, v);
                    }
                    for &ri in &candidates {
                        for (n, v) in rules[ri].declarations.iter() {
                            work = work.saturating_add(1 + v.len() / 32);
                            set_prop(&mut list, n, v);
                        }
                    }
                }
                let inline = self
                    .attr(id, "style")
                    .map(|st| style::filter_declarations(style::parse_declarations(st)));
                if let Some((normal, _)) = &inline {
                    for (n, v) in normal {
                        set_prop(&mut list, n, v);
                    }
                }
                // !important: stylesheet (by specificity), then inline.
                for (n, v) in &universal_imp {
                    set_prop(&mut list, n, v);
                }
                for &ri in &candidates {
                    for (n, v) in rules[ri].important.iter() {
                        work = work.saturating_add(1 + v.len() / 32);
                        set_prop(&mut list, n, v);
                    }
                }
                if let Some((_, important)) = &inline {
                    for (n, v) in important {
                        set_prop(&mut list, n, v);
                    }
                }
                if work > budget {
                    return Err(SvgError::StyleTooComplex { limit: budget });
                }
            }
            list.shrink_to_fit();
            props.push(list);
        }
        self.props = props;
        self.parents = parent;
        Ok(())
    }

    /// Classifies a reference: `Ok(Some(target))` for a resolvable local
    /// fragment, `Ok(None)` for a missing target (or an ignored external
    /// reference), `Err` for a rejected external reference.
    fn check_ref(&self, href: &str) -> Result<Option<NodeId>, SvgError> {
        let h = href.trim();
        if h.is_empty() {
            return Ok(None);
        }
        if h.starts_with('#') {
            return Ok(self.resolve_fragment(h));
        }
        if self.options.reject_external_references {
            return Err(SvgError::ExternalReference { href: h.to_string() });
        }
        Ok(None)
    }

    /// Builds the reference graph (tree edges plus `<use>`, gradient `href`
    /// and `clip-path` edges), rejecting cycles, external references, and
    /// excessive expansion / depth.
    fn validate(&self) -> Result<(), SvgError> {
        let n = self.nodes.len();
        let mut edges: Vec<Vec<NodeId>> = vec![Vec::new(); n];
        for (id, slot) in edges.iter_mut().enumerate() {
            let name = self.name(id);
            if name.is_empty() {
                continue;
            }
            slot.extend(self.element_children(id));
            match name {
                "use" | "linearGradient" | "radialGradient" | "pattern" => {
                    if let Some(h) = self.href(id)
                        && let Some(t) = self.check_ref(h)?
                    {
                        slot.push(t);
                    }
                }
                // feImage renders a local element (an edge, so cycles are
                // caught); like <image>, other targets are never fetched.
                "feImage" => {
                    if let Some(h) = self.href(id).map(str::trim).filter(|h| h.starts_with('#'))
                        && let Some(t) = self.check_ref(h)?
                    {
                        slot.push(t);
                    }
                }
                "image" | "a" | "script" => {}
                _ => {
                    if let Some(h) = self.href(id) {
                        // Unsupported referencing elements (pattern, textPath, …):
                        // still enforce the external-reference policy.
                        self.check_ref(h)?;
                    }
                }
            }
            // Every url() in a filter list (`url(#a) blur(2px) url(#b)`).
            if let Some(v) = self.prop(id, "filter") {
                let mut rest = v;
                while let Some(pos) = rest.find("url(") {
                    let Some((target, after)) = parse_url(&rest[pos..]) else {
                        break;
                    };
                    if let Some(t) = self.check_ref(target)? {
                        slot.push(t);
                    }
                    rest = after;
                }
            }
            // clip-path and mask references expand content and may form cycles.
            for prop in [
                "clip-path",
                "mask",
                "marker",
                "marker-start",
                "marker-mid",
                "marker-end",
            ] {
                if let Some(v) = self.prop(id, prop)
                    && let Some((target, _)) = parse_url(v)
                    && let Some(t) = self.check_ref(target)?
                {
                    slot.push(t);
                }
            }
            for paint in ["fill", "stroke"] {
                if let Some(v) = self.prop(id, paint)
                    && let Some((target, _)) = parse_url(v)
                {
                    // Pattern content is rendered per use: count it and
                    // detect patterns that (indirectly) paint with themselves.
                    if let Some(t) = self.check_ref(target)?
                        && self.name(t) == "pattern"
                    {
                        slot.push(t);
                    }
                }
            }
        }

        // Iterative DFS with white/gray/black colouring, memoising the
        // expanded subtree size and depth of every node.
        let max_exp = self.options.max_expanded_nodes as u64;
        let mut state = vec![0u8; n];
        let mut count = vec![0u64; n];
        let mut depth = vec![0u32; n];
        let mut stack: Vec<(NodeId, usize)> = vec![(self.root, 0)];
        state[self.root] = 1;
        while let Some(&mut (node, ref mut next)) = stack.last_mut() {
            if *next < edges[node].len() {
                let child = edges[node][*next];
                *next += 1;
                match state[child] {
                    0 => {
                        state[child] = 1;
                        stack.push((child, 0));
                    }
                    // A back edge: a cycle. Lenient mode drops the edge (the
                    // builder's reference stacks cut it at render time).
                    1 if self.options.reject_cyclic_references => {
                        let id = self.attr(child, "id").unwrap_or("").to_string();
                        return Err(SvgError::CyclicReference { id });
                    }
                    _ => {}
                }
            } else {
                let mut c = geometry_weight(self, node);
                let mut d = 0u32;
                for &child in &edges[node] {
                    c = c.saturating_add(count[child]);
                    d = d.max(depth[child]);
                }
                count[node] = c;
                depth[node] = d.saturating_add(1);
                state[node] = 2;
                if c > max_exp {
                    return Err(SvgError::ExpansionLimit {
                        limit: self.options.max_expanded_nodes,
                    });
                }
                if depth[node] as usize > self.options.max_depth {
                    return Err(SvgError::TooDeep {
                        limit: self.options.max_depth,
                    });
                }
                stack.pop();
            }
        }
        Ok(())
    }
}

/// Structural view of the document for selector matching.
struct Tree<'a> {
    doc: &'a SvgDocument,
    /// Per element: the trimmed `id` attribute and the `class` attribute.
    ids: &'a [Option<&'a str>],
    classes: &'a [&'a str],
    parent: &'a [usize],
    prev: &'a [usize],
    next: &'a [usize],
    /// Per element: sibling index, sibling count, same-name index and
    /// same-name count (1-based; 0 for the root).
    positions: Option<[&'a [u32]; 4]>,
}

#[derive(Clone, Copy)]
struct TreeEl<'a> {
    tree: &'a Tree<'a>,
    id: NodeId,
}

impl TreeEl<'_> {
    fn link(&self, v: usize) -> Option<Self> {
        (v != usize::MAX).then_some(TreeEl { tree: self.tree, id: v })
    }
}

impl CssElement for TreeEl<'_> {
    fn local_name(&self) -> &str {
        self.tree.doc.name(self.id)
    }
    fn id(&self) -> Option<&str> {
        self.tree.ids.get(self.id).copied().flatten()
    }
    fn class_attr(&self) -> &str {
        self.tree.classes.get(self.id).copied().unwrap_or("")
    }
    fn attr(&self, name: &str) -> Option<&str> {
        self.tree.doc.attr(self.id, name)
    }
    fn attr_lookup_cost(&self) -> usize {
        attr_lookup_cost(self.tree.doc.attr_count(self.id))
    }
    fn parent(&self) -> Option<Self> {
        self.link(self.tree.parent[self.id])
    }
    fn prev_sibling(&self) -> Option<Self> {
        self.link(self.tree.prev[self.id])
    }
    fn next_sibling(&self) -> Option<Self> {
        self.link(self.tree.next[self.id])
    }
    fn has_children(&self) -> bool {
        !self.tree.doc.children(self.id).is_empty()
    }
    fn sibling_position(&self, from_end: bool, of_type: bool) -> Option<usize> {
        let [index, count, type_index, type_count] = self.tree.positions?;
        let (i, c) = if of_type {
            (*type_index.get(self.id)?, *type_count.get(self.id)?)
        } else {
            (*index.get(self.id)?, *count.get(self.id)?)
        };
        if i == 0 {
            return None; // the root has no siblings: walk (finds none)
        }
        let p = if from_end { c - i + 1 } else { i };
        Some(p as usize)
    }
}

/// Elements with more attributes than this get a sorted name index
/// ([`build_attr_index`]); scanning up to this many names takes tens of
/// nanoseconds and needs no memory.
const WIDE_ELEMENT_ATTRS: usize = 16;

/// Extra CSS work units of one attribute lookup on an element with `count`
/// attributes: a quarter of the names a linear scan compares, or half the
/// probes of the binary search on a wide element (each probe is an indirect,
/// unpredictable comparison). Measured, a unit then costs at most about as
/// much as a compound test on a one-attribute element (~12 ns).
fn attr_lookup_cost(count: usize) -> usize {
    if count > WIDE_ELEMENT_ATTRS {
        (count.ilog2() as usize).saturating_add(1) / 2
    } else {
        count / 4
    }
}

/// Sorts the attribute positions of every wide element by name. A stable
/// sort keeps equal names in document order, so the binary search finds the
/// first one, as the linear scan does. Costs O(a log a) per element, within
/// the parse's existing per-attribute work.
fn build_attr_index(nodes: &[xml::Node]) -> Vec<(NodeId, Box<[u32]>)> {
    let mut out = Vec::new();
    for (id, node) in nodes.iter().enumerate() {
        if let NodeKind::Element { attrs, .. } = &node.kind
            && attrs.len() > WIDE_ELEMENT_ATTRS
            && let Ok(len) = u32::try_from(attrs.len())
        {
            let name = |i: u32| attrs.get(i as usize).map(|a| a.name.as_str());
            let mut index: Vec<u32> = (0..len).collect();
            index.sort_by(|&a, &b| name(a).cmp(&name(b)));
            out.push((id, index.into_boxed_slice()));
        }
    }
    out
}

/// Expansion weight of one element: 1, plus 1 per 16 bytes of geometry data.
fn geometry_weight(doc: &SvgDocument, id: NodeId) -> u64 {
    let len = doc.attr(id, "d").map_or(0, str::len) + doc.attr(id, "points").map_or(0, str::len);
    1 + (len / 16) as u64
}

/// Inserts or replaces a property in a cascaded property list.
fn set_prop(list: &mut Vec<style::Decl>, name: &'static str, value: &Arc<str>) {
    match list.iter_mut().find(|(n, _)| *n == name) {
        Some(slot) => slot.1 = Arc::clone(value),
        None => list.push((name, Arc::clone(value))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intrinsic_size() {
        let d = SvgDocument::parse(r#"<svg viewBox="0 0 24 12"/>"#).unwrap();
        assert_eq!(d.size(), (24.0, 12.0));
        let d = SvgDocument::parse(r#"<svg width="2in" height="10mm"/>"#).unwrap();
        assert_eq!(d.size().0, 192.0);
        assert!((d.size().1 - 37.795).abs() < 0.01);
        let d = SvgDocument::parse(r#"<svg width="100%"/>"#).unwrap();
        assert_eq!(d.size(), (100.0, 100.0));
    }

    #[test]
    fn css_cascade() {
        let d = SvgDocument::parse(
            r#"<svg><style>.a { fill: red } #x { fill: blue } rect { fill: green }</style>
               <rect id="x" class="a" fill="black"/><rect class="a" style="fill: pink"/><rect/></svg>"#,
        )
        .unwrap();
        let rects: Vec<NodeId> = (0..d.nodes.len()).filter(|&i| d.name(i) == "rect").collect();
        assert_eq!(d.prop(rects[0], "fill"), Some("blue"));
        assert_eq!(d.prop(rects[1], "fill"), Some("pink"));
        assert_eq!(d.prop(rects[2], "fill"), Some("green"));
    }

    #[test]
    fn wide_elements_find_attributes_like_a_scan() {
        // 40 attributes in no particular order, plus narrow elements.
        let names: Vec<String> = (0..40).map(|i| format!("a{}", (i * 17) % 40)).collect();
        let attrs: String = names.iter().map(|n| format!(r#" {n}="v{n}""#)).collect();
        let svg = format!(r#"<svg><g id="w"{attrs} class="k"/><g a3="x"/><g/></svg>"#);
        let d = SvgDocument::parse(&svg).unwrap();
        let wide = d.resolve_fragment("#w").unwrap();
        assert_eq!(d.attr_index.len(), 1);
        assert_eq!(d.attr_index[0].0, wide);
        assert_eq!(d.attr_count(wide), 42);
        for n in &names {
            assert_eq!(d.attr(wide, n), Some(format!("v{n}").as_str()));
        }
        for absent in ["", "a", "a40", "a39x", "b", "\u{10ffff}"] {
            assert_eq!(d.attr(wide, absent), None, "{absent}");
        }
        assert_eq!(d.attr(wide, "id"), Some("w"));
        assert_eq!(d.attr(wide, "class"), Some("k"));
        let narrow: Vec<NodeId> = d.element_children(d.root).skip(1).collect();
        assert_eq!(d.attr(narrow[0], "a3"), Some("x"));
        assert_eq!(d.attr(narrow[1], "a3"), None);
        assert_eq!(d.attr_count(narrow[1]), 0);
    }

    #[test]
    fn attribute_lookup_cost_follows_the_compares() {
        assert_eq!(attr_lookup_cost(0), 0);
        assert_eq!(attr_lookup_cost(3), 0);
        assert_eq!(attr_lookup_cost(16), 4);
        assert_eq!(attr_lookup_cost(17), 2); // binary search: 5 probes
        assert_eq!(attr_lookup_cost(1024), 5); // 11 probes
        assert_eq!(attr_lookup_cost(usize::MAX), 32);
    }

    #[test]
    fn not_svg() {
        assert_eq!(SvgDocument::parse("<html/>").unwrap_err(), SvgError::NotSvg);
        assert_eq!(
            SvgDocument::from_bytes(b"<svg>\xff</svg>").unwrap_err(),
            SvgError::InvalidEncoding
        );
    }
}
