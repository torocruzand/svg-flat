//! Grammar-based and mutation fuzzer for svg-flat (std only, never published).
//!
//! Generates random SVG documents from a grammar covering every supported
//! element, attribute family and CSS feature, mutates half of them at the
//! byte level, then parses, flattens and renders each one. Any panic, or a
//! single input slower than the threshold, is saved and makes the run fail.
//! Run in release mode with overflow checks (see `Cargo.toml`):
//!
//! ```sh
//! cd fuzz && cargo run --release -- [iterations] [seed] [output-dir]
//! ```
use std::fmt::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};
use svg_flat::filter::{EdgeMode, Filter, FilterInput, FilterKind, FilterPrimitive};
use svg_flat::{
    BlendMode, ClipPath, ClipShape, Color, FillCommand, FillRule, GradientStop, LayerCommand, LinearGradient, Paint,
    ParseOptions, Path, Pixmap, RadialGradient, RasterOptions, Rasterizer, Rect, RenderLimits, RenderOptions,
    StrokeCommand, StrokeStyle, SvgDocument, Transform, VectorScene,
};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn chance(&mut self, p: u32) -> bool {
        self.below(100) < p as usize
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len())]
    }
}

const NUMS: &[&str] = &[
    "0",
    "1",
    "-1",
    "0.5",
    ".5",
    "1e38",
    "-1e38",
    "3.4e39",
    "1e-40",
    "NaN",
    "inf",
    "-0",
    "1e",
    "+.e1",
    "99999999999999999999",
    "50%",
    "10px",
    "2em",
    "1in",
    "-5mm",
    "",
    " ",
    "1,2",
    "1 2 3",
];
const COLORS: &[&str] = &[
    "red",
    "#f00",
    "#ff000080",
    "rgb(1,2,3)",
    "rgba(1,2,3,.5)",
    "hsl(120 100% 50% / 50%)",
    "currentColor",
    "none",
    "url(#g)",
    "url(#c) red",
    "url(#missing)",
    "url(#p)",
    "transparent",
    "#ggg",
    "rgb(",
    "url(",
    "inherit",
];
const TAGS: &[&str] = &[
    "g",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "use",
    "svg",
    "symbol",
    "defs",
    "clipPath",
    "linearGradient",
    "radialGradient",
    "stop",
    "text",
    "tspan",
    "textPath",
    "a",
    "switch",
    "style",
    "mask",
    "pattern",
    "marker",
    "image",
    "filter",
    "feGaussianBlur",
    "feOffset",
    "feFlood",
    "feColorMatrix",
    "feComponentTransfer",
    "feFuncR",
    "feFuncA",
    "feComposite",
    "feMerge",
    "feMergeNode",
    "feBlend",
    "feMorphology",
    "feTile",
    "feDropShadow",
    "feTurbulence",
    "feConvolveMatrix",
    "feDisplacementMap",
    "feDiffuseLighting",
    "feSpecularLighting",
    "feDistantLight",
    "fePointLight",
    "feSpotLight",
    "feImage",
    "foo",
];
const IDS: &[&str] = &["g", "c", "p", "s", "u", "x"];

fn num(r: &mut Rng) -> String {
    if r.chance(70) {
        format!("{}", (r.next() % 2000) as f32 / 10.0 - 50.0)
    } else {
        r.pick(NUMS).to_string()
    }
}

/// A `kernelMatrix` of `n` entries, often all extreme: a single huge entry
/// cannot make the kernel sum overflow.
fn kernel_list(r: &mut Rng, n: usize) -> String {
    let v = r.pick(&["3e38", "-3e38", "3.4e38", "1e-45", "0", "1"]);
    match r.below(3) {
        0 => vec![v; n].join(" "),
        1 => (0..n)
            .map(|i| if i % 2 == 0 { v.to_string() } else { format!("-{v}") })
            .collect::<Vec<_>>()
            .join(" "),
        _ => (0..n)
            .map(|i| if i % 2 == 0 { v.to_string() } else { num(r) })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// A referenced `feConvolveMatrix` filter with an extreme kernel, divisor
/// and bias: the grammar alone rarely wires one up.
fn convolve_filter(r: &mut Rng) -> String {
    let order = 1 + r.below(3);
    let mut attrs = format!(r#" order="{order}" kernelMatrix="{}""#, kernel_list(r, order * order));
    for name in ["divisor", "bias", "preserveAlpha", "edgeMode"] {
        if r.chance(40) {
            let v = match name {
                "preserveAlpha" => r.pick(&["true", "false"]).to_string(),
                "edgeMode" => r.pick(&["duplicate", "wrap", "none"]).to_string(),
                _ => num(r),
            };
            let _ = write!(attrs, r#" {name}="{v}""#);
        }
    }
    format!(
        r#"<filter id="cm"><feConvolveMatrix{attrs}/></filter><rect width="60" height="60" fill="{}" filter="url(#cm)"/>"#,
        r.pick(COLORS)
    )
}

/// Attributes that take number lists (all-extreme lists are generated for
/// them, see `attrs`).
const LIST_ATTRS: &[&str] = &[
    "values",
    "tableValues",
    "kernelMatrix",
    "stroke-dasharray",
    "viewBox",
    "rotate",
    "dx",
    "dy",
    "x",
    "y",
    "stdDeviation",
    "baseFrequency",
    "radius",
    "order",
    "scale",
    "k1",
    "k4",
    "surfaceScale",
    "specularExponent",
];

fn path_data(r: &mut Rng) -> String {
    let mut d = String::from("M");
    for _ in 0..r.below(12) {
        let c = r.pick(&[
            "M", "m", "L", "l", "H", "h", "V", "v", "C", "c", "S", "s", "Q", "q", "T", "t", "A", "a", "Z", "z", ",",
            " ",
        ]);
        d.push_str(c);
        for _ in 0..r.below(8) {
            let _ = write!(d, "{} ", num(r));
        }
        if r.chance(10) {
            d.push_str(r.pick(&["0", "1", "2", "01"]));
        }
    }
    d
}

fn attrs(r: &mut Rng, tag: &str) -> String {
    let mut a = String::new();
    let pool = [
        "mask",
        "filter",
        "marker-start",
        "marker-mid",
        "marker-end",
        "paint-order",
        "vector-effect",
        "shape-rendering",
        "mix-blend-mode",
        "isolation",
        "letter-spacing",
        "rotate",
        "dx",
        "stdDeviation",
        "in",
        "in2",
        "result",
        "operator",
        "k1",
        "k4",
        "radius",
        "values",
        "type",
        "baseFrequency",
        "numOctaves",
        "stitchTiles",
        "order",
        "kernelMatrix",
        "scale",
        "tableValues",
        "patternUnits",
        "patternContentUnits",
        "maskUnits",
        "maskContentUnits",
        "mask-type",
        "orient",
        "markerUnits",
        "refX",
        "markerWidth",
        "startOffset",
        "systemLanguage",
        "image-rendering",
        "transform-origin",
        "x",
        "y",
        "width",
        "height",
        "rx",
        "ry",
        "cx",
        "cy",
        "r",
        "fx",
        "fy",
        "fr",
        "x1",
        "y1",
        "x2",
        "y2",
        "viewBox",
        "transform",
        "fill",
        "stroke",
        "stroke-width",
        "stroke-dasharray",
        "stroke-dashoffset",
        "stroke-linejoin",
        "stroke-linecap",
        "stroke-miterlimit",
        "opacity",
        "fill-opacity",
        "fill-rule",
        "clip-path",
        "clip-rule",
        "display",
        "visibility",
        "color",
        "offset",
        "stop-color",
        "stop-opacity",
        "gradientUnits",
        "gradientTransform",
        "spreadMethod",
        "clipPathUnits",
        "preserveAspectRatio",
        "font-size",
        "text-anchor",
        "style",
        "class",
        "overflow",
        "surfaceScale",
        "diffuseConstant",
        "specularConstant",
        "specularExponent",
        "azimuth",
        "elevation",
        "z",
        "pointsAtX",
        "pointsAtZ",
        "limitingConeAngle",
        "lighting-color",
        "color-interpolation",
        "divisor",
        "bias",
        "preserveAlpha",
        "targetX",
        "word-spacing",
        "direction",
        "unicode-bidi",
        "writing-mode",
        "glyph-orientation-vertical",
        "baseline-shift",
        "text-decoration",
        "dy",
        "xml:space",
    ];
    for _ in 0..r.below(6) {
        let name = pool[r.below(pool.len())];
        // Number lists where every entry is extreme:
        // sums, products and divisors over such lists overflow, which
        // single extreme values never do.
        if LIST_ATTRS.contains(&name) && r.chance(20) {
            let n = 1 + r.below(25);
            let _ = write!(a, " {name}=\"{}\"", kernel_list(r, n));
            continue;
        }
        if matches!(name, "transform" | "gradientTransform") && r.chance(10) {
            let _ = write!(a, " {name}=\"matrix({})\"", kernel_list(r, 6));
            continue;
        }
        let val = match name {
            "fill" | "stroke" | "color" | "stop-color" => r.pick(COLORS).to_string(),
            "transform" | "gradientTransform" => format!(
                "{}({} {} {})",
                r.pick(&["translate", "scale", "rotate", "skewX", "skewY", "matrix", "bogus"]),
                num(r),
                num(r),
                num(r)
            ),
            "viewBox" => format!("{} {} {} {}", num(r), num(r), num(r), num(r)),
            "clip-path" | "mask" | "marker-start" | "marker-mid" | "marker-end" => format!("url(#{})", r.pick(IDS)),
            "filter" => r
                .pick(&[
                    "url(#f)",
                    "url(#g) blur(2px)",
                    "drop-shadow(1px 2px 3px red)",
                    "grayscale(1) invert(50%)",
                    "url(#missing)",
                    "blur(1e30px)",
                    "hue-rotate(1turn) sepia(2)",
                ])
                .to_string(),
            "in" | "in2" => r
                .pick(&["SourceGraphic", "SourceAlpha", "r1", "r2", "BackgroundImage", ""])
                .to_string(),
            "result" => r.pick(&["r1", "r2"]).to_string(),
            "operator" => r
                .pick(&["over", "in", "out", "atop", "xor", "arithmetic", "erode", "dilate"])
                .to_string(),
            "type" => r
                .pick(&[
                    "matrix",
                    "saturate",
                    "hueRotate",
                    "luminanceToAlpha",
                    "table",
                    "discrete",
                    "linear",
                    "gamma",
                    "fractalNoise",
                    "turbulence",
                ])
                .to_string(),
            "orient" => r
                .pick(&["auto", "auto-start-reverse", "45deg", "1turn", "x"])
                .to_string(),
            "paint-order" => r.pick(&["stroke", "markers fill", "normal", "fill fill"]).to_string(),
            "mix-blend-mode" => r
                .pick(&["multiply", "hue", "color-burn", "soft-light", "x"])
                .to_string(),
            "systemLanguage" => r.pick(&["en", "fr, en-US", ""]).to_string(),
            "style" => format!("fill:{};stroke-width:{};opacity:{}", r.pick(COLORS), num(r), num(r)),
            "stroke-dasharray" => format!("{} {} {}", num(r), num(r), num(r)),
            "stroke-linejoin" => r.pick(&["miter", "round", "bevel", "arcs", "x"]).to_string(),
            "stroke-linecap" => r.pick(&["butt", "round", "square", "x"]).to_string(),
            "gradientUnits" | "clipPathUnits" => r.pick(&["userSpaceOnUse", "objectBoundingBox", "x"]).to_string(),
            "spreadMethod" => r.pick(&["pad", "reflect", "repeat"]).to_string(),
            "class" => r.pick(&["a", "b", "a b", ""]).to_string(),
            "direction" => r.pick(&["rtl", "ltr", "x"]).to_string(),
            "unicode-bidi" => r
                .pick(&[
                    "embed",
                    "isolate",
                    "bidi-override",
                    "isolate-override",
                    "plaintext",
                    "normal",
                ])
                .to_string(),
            "writing-mode" => r.pick(&["tb", "vertical-rl", "vertical-lr", "lr"]).to_string(),
            "glyph-orientation-vertical" => r.pick(&["0", "90", "auto", "45"]).to_string(),
            "baseline-shift" => r.pick(&["sub", "super", "50%", "-1e38", "3em"]).to_string(),
            "text-decoration" => r
                .pick(&["underline", "overline line-through", "none", "blink"])
                .to_string(),
            "xml:space" => "preserve".to_string(),
            // Whole lists of extreme values: a single huge entry cannot make
            // the kernel sum overflow.
            "kernelMatrix" => kernel_list(r, 9),
            "preserveAlpha" => r.pick(&["true", "false", "x"]).to_string(),
            _ => num(r),
        };
        let _ = write!(a, " {name}=\"{}\"", val.replace('"', "'"));
    }
    match tag {
        "path" => {
            let _ = write!(a, " d=\"{}\"", path_data(r));
        }
        "polyline" | "polygon" => {
            let _ = write!(
                a,
                " points=\"{} {} {} {} {} {}\"",
                num(r),
                num(r),
                num(r),
                num(r),
                num(r),
                num(r)
            );
        }
        "use" | "textPath" => {
            let _ = write!(a, " href=\"#{}\"", r.pick(IDS));
        }
        "image" => {
            let _ = write!(a, " href=\"{}\"", r.pick(&["data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==", "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%3E%3Crect%20width='5'%20height='5'/%3E%3C/svg%3E", "data:image/png;base64,iVBOR", "data:,x", "http://x/y.png"]));
        }
        "linearGradient" | "radialGradient" if r.chance(30) => {
            let _ = write!(a, " href=\"#{}\"", r.pick(IDS));
        }
        "feImage" => {
            let _ = write!(a, " href=\"{}\"", r.pick(&["#g", "#u", "#x", "data:,x", "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%3E%3Crect%20width='5'%20height='5'%20filter='url(%23f)'/%3E%3C/svg%3E", "x.png"]));
        }
        _ => {}
    }
    if r.chance(30) {
        let _ = write!(a, " id=\"{}\"", r.pick(IDS));
    }
    a
}

fn element(r: &mut Rng, out: &mut String, depth: usize) {
    let tag = r.pick(TAGS);
    if tag == "style" {
        let _ = write!(
            out,
            "<style>.a{{fill:{}}} #{} {{stroke:{} !important}} g > rect.b + circle, * ~ [x^='1'], :first-child:empty {{ opacity: {}; transform: rotate({}deg) }} g g g g g g * {{ filter: blur(1px) }} @media x {{ g {{ }} }} :not(.a, :nth-child(2n+1)):is(rect, g):nth-last-of-type(-n+3) {{ fill: blue }} @media (prefers-color-scheme: dark) {{ @media screen {{ * {{ opacity: .5 }} }} }}</style>",
            r.pick(COLORS),
            r.pick(IDS),
            r.pick(COLORS),
            num(r),
            num(r)
        );
        return;
    }
    let a = attrs(r, tag);
    if depth > 6 || r.chance(40) {
        let _ = write!(out, "<{tag}{a}/>");
        return;
    }
    let _ = write!(out, "<{tag}{a}>");
    for _ in 0..r.below(5) {
        if r.chance(15) {
            out.push_str(r.pick(&[
                "text &amp; ",
                "\u{5d0}\u{5d1} a\u{301}",
                "\u{1f469}\u{200d}\u{1f4bb}\u{a0}x",
                "&#x41;",
                "&#0;",
                "&bogus;",
                "<![CDATA[x]]>",
                "<!-- c -->",
            ]));
        }
        element(r, out, depth + 1);
    }
    let _ = write!(out, "</{tag}>");
}

fn generate(r: &mut Rng) -> String {
    let mut s = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">"#);
    for _ in 0..r.below(8) + 1 {
        element(r, &mut s, 0);
    }
    if r.chance(10) {
        s.push_str(&convolve_filter(r));
    }
    s.push_str("</svg>");
    s
}

fn mutate(r: &mut Rng, s: &str) -> Vec<u8> {
    let mut b = s.as_bytes().to_vec();
    let alphabet = b"<>/=\"' #-.0123456789eEMmLlCcAaZz(),;:%&!?[]";
    for _ in 0..r.below(8) + 1 {
        if b.is_empty() {
            break;
        }
        let pos = r.below(b.len());
        match r.below(5) {
            0 => b[pos] = alphabet[r.below(alphabet.len())],
            1 => {
                b.remove(pos);
            }
            2 => b.insert(pos, alphabet[r.below(alphabet.len())]),
            3 => {
                let end = (pos + r.below(16)).min(b.len());
                let chunk = b[pos..end].to_vec();
                let at = r.below(b.len());
                for (i, c) in chunk.into_iter().enumerate() {
                    b.insert(at + i, c);
                }
            }
            _ => b[pos] = r.next() as u8,
        }
    }
    b
}

/// Inputs slower than this are saved and fail the run.
const SLOW: Duration = Duration::from_secs(2);

const FLOATS: &[f32] = &[
    0.0,
    1.0,
    -1.0,
    0.5,
    2.0,
    7.5,
    33.0,
    -0.0,
    1e-30,
    1e9,
    -1e9,
    1e38,
    f32::MAX,
    f32::MIN_POSITIVE,
    f32::NAN,
    f32::INFINITY,
    f32::NEG_INFINITY,
];

fn float(r: &mut Rng) -> f32 {
    if r.chance(70) {
        (r.below(4000) as f32 - 1000.0) / 31.0
    } else {
        FLOATS[r.below(FLOATS.len())]
    }
}

fn transform(r: &mut Rng) -> Transform {
    match r.below(4) {
        0 => Transform::IDENTITY,
        1 => Transform::translate(float(r), float(r)),
        2 => Transform::scale(float(r), float(r)),
        _ => Transform::new(float(r), float(r), float(r), float(r), float(r), float(r)),
    }
}

fn color(r: &mut Rng) -> Color {
    match r.below(3) {
        0 => Color::rgba(
            r.below(256) as u8,
            r.below(256) as u8,
            r.below(256) as u8,
            r.below(256) as u8,
        ),
        1 => Color::oklch(float(r), float(r), float(r), float(r)),
        _ => Color::oklab(float(r), float(r), float(r), float(r)),
    }
}

fn path(r: &mut Rng) -> Path {
    if r.chance(50) {
        Path::rect(float(r), float(r), float(r), float(r), float(r), float(r))
    } else {
        Path::parse_lenient(&path_data(r))
    }
}

fn paint(r: &mut Rng) -> Paint {
    let stops: Arc<[GradientStop]> = (0..r.below(5)).map(|_| GradientStop::new(float(r), color(r))).collect();
    match r.below(3) {
        0 => Paint::Solid(color(r)),
        1 => {
            let mut g = LinearGradient::new(float(r), float(r), float(r), float(r), stops);
            g.opacity = float(r);
            g.transform = transform(r);
            g.into()
        }
        _ => {
            let mut g = RadialGradient::new(float(r), float(r), float(r), stops);
            g.opacity = float(r);
            g.into()
        }
    }
}

/// Drives the programmatic scene API with hostile values, reusing one
/// scene, rasterizer and pixmap across cases (as an animation host does).
fn programmatic(r: &mut Rng, doc: Option<&SvgDocument>, frame: &mut (VectorScene, Rasterizer, Pixmap)) {
    let (scene, raster, pm) = frame;
    let limits = RenderLimits::default()
        .max_scene_commands(1 + r.below(64))
        .max_layer_depth(r.below(8))
        .max_layer_bytes(r.below(1 << 20));
    let size = 1 + r.below(48) as u32;
    let opts = RenderOptions::default().limits(limits);
    match doc {
        Some(d) if r.chance(50) => d.flatten_into(scene, size, size, color(r), &opts),
        _ => {
            *scene = std::mem::take(scene).with_limits(limits);
            scene.clear();
            scene.width = size;
            scene.height = size;
        }
    }
    for _ in 0..r.below(40) {
        let _ = match r.below(7) {
            0 => scene.push_fill(FillCommand::new(
                path(r),
                transform(r),
                paint(r),
                if r.chance(50) {
                    FillRule::NonZero
                } else {
                    FillRule::EvenOdd
                },
            )),
            1 => {
                let mut style = StrokeStyle::new(float(r));
                style.miter_limit = float(r);
                style.dash_array = (0..r.below(4)).map(|_| float(r)).collect();
                scene.push_stroke(StrokeCommand::new(path(r), transform(r), paint(r), style))
            }
            2 | 3 => {
                let mut layer = LayerCommand::new(float(r));
                if r.chance(30) {
                    layer.clip = Some(ClipPath::new(vec![ClipShape::new(
                        path(r),
                        transform(r),
                        FillRule::NonZero,
                    )]));
                }
                if r.chance(20) {
                    layer.blend = BlendMode::Multiply;
                }
                if r.chance(15) {
                    layer.filter = Some(Box::new(convolve_layer_filter(r, size)));
                }
                scene.push_layer(layer)
            }
            4 | 5 => scene.pop_layer(),
            _ => match doc {
                Some(d) => scene.push_document(
                    d,
                    transform(r),
                    color(r),
                    &RenderOptions::default().glyph_outliner(Some(&FuzzOutliner)),
                ),
                None => Ok(()),
            },
        };
    }
    for c in scene.commands() {
        let _ = c.device_bounds();
    }
    // Mostly 1×; sometimes another scale, hostile ones included.
    const SCALES: [f32; 8] = [1.0, 1.0, 0.5, 1.5, 2.0, 1e-30, 0.0, f32::NAN];
    let scale = SCALES.get(r.below(8)).copied().unwrap_or(1.0);
    let raster_opts = RasterOptions::default()
        .limits(limits)
        .threads(1 + r.below(3))
        .scale(scale);
    let _ = raster.render_into(scene, pm, &raster_opts);
}

/// A `FilterKind::ConvolveMatrix` filter over the canvas with hostile
/// kernel, divisor and bias values (NaN, ±inf, ±f32::MAX, …).
fn convolve_layer_filter(r: &mut Rng, size: u32) -> Filter {
    let (ox, oy) = (1 + r.below(3), 1 + r.below(3));
    let v = float(r);
    let kernel = (0..ox * oy).map(|_| if r.chance(50) { v } else { float(r) }).collect();
    let kind = FilterKind::ConvolveMatrix {
        input: FilterInput::SourceGraphic,
        order_x: ox,
        order_y: oy,
        kernel,
        divisor: float(r),
        bias: float(r),
        target_x: r.below(ox),
        target_y: r.below(oy),
        edge: [EdgeMode::Duplicate, EdgeMode::Wrap, EdgeMode::None][r.below(3)],
        preserve_alpha: r.chance(50),
    };
    let region = Rect::from_xywh(0.0, 0.0, size as f32, size as f32);
    Filter::new(region, Transform::IDENTITY, vec![FilterPrimitive::new(kind, region)])
}

/// A fake shaper whose Unicode answers are sometimes garbage: it drives
/// text layout (clusters, bidi, vertical runs, decorations).
struct FuzzOutliner;

impl svg_flat::GlyphOutliner for FuzzOutliner {
    fn outline(&self, req: &svg_flat::TextRequest<'_>) -> Option<svg_flat::TextOutline> {
        let n = req.text.chars().count() as f32;
        let fs = req.font_size;
        let advance = if req.text.contains('x') { f32::NAN } else { n * fs / 2.0 };
        Some(svg_flat::TextOutline::new(
            svg_flat::Path::rect(0.0, -fs, n * fs / 2.0, fs, 0.0, 0.0),
            advance,
        ))
    }

    fn grapheme_boundaries(&self, text: &str) -> Vec<usize> {
        let mut b: Vec<usize> = text
            .char_indices()
            .filter(|(_, c)| !matches!(c, '\u{300}'..='\u{36f}' | '\u{200d}'))
            .map(|(i, _)| i)
            .collect();
        if text.len().is_multiple_of(3) {
            b.reverse();
            b.extend([usize::MAX, text.len() + 7, 1, 1]);
        }
        b
    }

    fn bidi_levels(&self, text: &str, rtl: bool) -> Vec<u8> {
        let levels = text.chars().map(|c| match c {
            '\u{5d0}'..='\u{5ea}' => 1 | u8::from(rtl),
            '\u{2066}'..='\u{2069}' | '\u{202a}'..='\u{202e}' => 200,
            _ => u8::from(rtl) * 2,
        });
        if text.len().is_multiple_of(5) {
            levels.skip(1).collect()
        } else {
            levels.collect()
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let iters: u64 = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(100_000);
    let seed: u64 = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(1);
    let outdir = args.get(3).cloned().unwrap_or_else(|| "fuzz-findings".to_string());
    std::fs::create_dir_all(&outdir).expect("create output directory");
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    if std::env::var_os("FUZZ_VERBOSE").is_none() {
        std::panic::set_hook(Box::new(|_| {}));
    }
    let (mut crashes, mut slow, mut parsed_ok) = (0u64, 0u64, 0u64);
    let mut slowest = Duration::ZERO;
    let mut frame = (VectorScene::default(), Rasterizer::new(), Pixmap::empty());
    for i in 0..iters {
        let base = generate(&mut r);
        let input: Vec<u8> = if r.chance(50) {
            base.into_bytes()
        } else {
            mutate(&mut r, &base)
        };
        let size = [1u32, 7, 32, 64][r.below(4)];
        // Half the cases render cyclic documents instead of rejecting them.
        let opts = ParseOptions::default().reject_cyclic_references(r.chance(50));
        let t = Instant::now();
        let res = catch_unwind(AssertUnwindSafe(|| {
            if let Ok(doc) = SvgDocument::from_bytes_with_options(&input, &opts) {
                let _ = doc.flatten(size, size, Color::BLACK);
                let _ = doc.render_rgba_with_options(
                    size,
                    size,
                    Color::rgb(9, 9, 9),
                    &RenderOptions::default().glyph_outliner(Some(&FuzzOutliner)),
                );
                if r.chance(25) {
                    programmatic(&mut r, Some(&doc), &mut frame);
                }
                true
            } else {
                if r.chance(10) {
                    programmatic(&mut r, None, &mut frame);
                }
                false
            }
        }));
        let el = t.elapsed();
        slowest = slowest.max(el);
        if el > SLOW {
            slow += 1;
            std::fs::write(format!("{outdir}/slow-{seed}-{i}.svg"), &input).expect("write finding");
        }
        match res {
            Ok(true) => parsed_ok += 1,
            Ok(false) => {}
            Err(_) => {
                crashes += 1;
                std::fs::write(format!("{outdir}/crash-{seed}-{i}.svg"), &input).expect("write finding");
            }
        }
    }
    println!(
        "seed {seed}: iterations {iters}, parsed {parsed_ok}, crashes {crashes}, slow {slow}, slowest {slowest:?}"
    );
    if crashes > 0 || slow > 0 {
        std::process::exit(1);
    }
}
