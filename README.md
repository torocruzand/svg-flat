<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/torocruzand/svg-flat/main/assets/svg-flat-horizontal-dark.svg">
    <img src="https://raw.githubusercontent.com/torocruzand/svg-flat/main/assets/svg-flat-horizontal.svg" alt="svg-flat" width="480">
  </picture>
</p>

A zero-dependency, 100% safe Rust SVG parser, vector scene emitter and
anti-aliased software rasterizer.

[Website](https://torocruzand.github.io/svg-flat/) ·
[Documentation](https://docs.rs/svg-flat) ·
[crates.io](https://crates.io/crates/svg-flat)

> **How this crate was written.** The code, tests and documentation were
> written with an AI coding assistant
> ([Claude Code](https://claude.com/claude-code)) under the maintainer's
> direction. Confidence in it rests on verification, not on authorship:
> unit, analytic pixel, golden-image, adversarial and regression tests,
> continuous fuzzing, Miri, sanitizers and Kani proofs (see
> [Testing](#testing)). It is a 0.1 release; review it as you would any
> new dependency before relying on it in production.

- **Zero dependencies.** `[dependencies]` is empty. The XML tokenizer, CSS
  color/style resolver, path parser, affine math, Bézier flattening, stroker
  and rasterizer are all written against `std`.
- **No unsafe code.** The crate root has `#![forbid(unsafe_code)]`.
- **Platform- and GUI-agnostic.** Pure safe Rust with no platform, windowing
  or GPU API code: it runs on Linux, macOS, Windows, iOS, Android and
  `wasm32`, under any GUI toolkit or none.
- **Every SVG input format.** Plain or gzip-compressed `.svgz`, in UTF-8,
  UTF-16 (LE/BE), ISO-8859-1/2/15, Windows-1250/1251/1252 or KOI8-R.
- **Hardened against malicious input.** No entity expansion, cyclic-reference
  detection, node/depth/expansion limits, rejection of external references,
  and structured errors (`Result<SvgDocument, SvgError>`) instead of panics.
- **Two outputs.** A resolved vector draw list for GPU renderers (`vello`,
  `wgpu`, …), and a built-in CPU rasterizer producing tight `RGBA8` buffers
  (`softbuffer`, image encoders, …).

```rust
use svg_flat::{Color, SvgDocument};

let doc = SvgDocument::parse(r#"<svg viewBox="0 0 24 24">
    <circle cx="12" cy="12" r="10" fill="none" stroke="currentColor" stroke-width="2"/>
</svg>"#)?;

// CPU: straight-alpha RGBA8, 64×64, currentColor = teal.
let pixmap = doc.render_rgba(64, 64, Color::rgb(0, 128, 128));
assert_eq!(pixmap.data().len(), 64 * 64 * 4);
let png: Vec<u8> = pixmap.encode_png(); // e.g. std::fs::write("icon.png", png)

// GPU: resolved paths, transforms, paints, layers and clips.
let scene = doc.flatten(64, 64, Color::BLACK);
for cmd in scene.commands() {
    // match on SceneCommand::{Fill, Stroke, Image, PushLayer, PopLayer}
    // (the enum is non_exhaustive: keep a wildcard arm)
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

## When to use `svg-flat` (and when not to)

`svg-flat` is a good fit when:

- **You load SVG you did not write**: user uploads, themes, third-party
  icon sets. Every resource it uses is bounded, nothing outside the
  document is read, and malformed or hostile input comes back as an
  `SvgError` instead of a panic, a hang or unbounded memory use.
- **You want few moving parts in your build.** It depends on nothing but
  `std`, has no Cargo features, contains no `unsafe` and builds for
  `wasm32-unknown-unknown`.
- **You draw SVG yourself.** `VectorScene` hands a GPU or custom renderer
  resolved paths, paints, transforms, clips and layers, with stable ids
  for caching; nothing about your renderer is assumed.
- **You need pixels without a graphics stack**: thumbnails, icons, chart
  or diagram exports, server-side previews, or frames redrawn many times
  a second with reused buffers.
- **You already have a font system** and want SVG text, and labels you
  lay out yourself, to go through it.

Consider something else when:

- **You need text with no font code of your own.** `svg-flat` bundles no
  fonts, shaping or Unicode tables; without a `GlyphOutliner`, text is
  skipped.
- **You need every document to look exactly as it does in a browser.**
  It matches 1294 of the 1754 reference-suite tests it is checked against
  (see [Testing](#testing)); the known differences are listed in
  [docs/ARCHITECTURE.md](https://github.com/torocruzand/svg-flat/blob/main/docs/ARCHITECTURE.md).
  Try it on your own files first.
- **You need animation, scripting or interactivity** (SMIL, `<script>`,
  `:hover`), `<foreignObject>`, or external resources such as linked
  images, URLs or web fonts. These are out of scope by design.
- **You need to edit or write SVG.** It reads and renders; it has no
  serializer.
- **You need JPEG, GIF or WebP images without extra code.** Only PNG and
  SVG `data:` images are decoded built in; other formats need an
  `ImageDecoder`.
- **You need GPU rasterization built in.** The built-in rasterizer runs
  on the CPU; on the GPU you draw the `VectorScene` with your own
  renderer.
- **You need an older compiler or a long track record.** It requires
  Rust 1.100, and it is a new 0.1 crate: review it as you would any new
  dependency.

## What it does, and what it does not

| svg-flat does | svg-flat does not, by design |
|---|---|
| Parse untrusted `.svg` and `.svgz` (gzip) in many encodings, with every resource bounded and no panics | Bundle fonts or Unicode tables: `<text>` needs a host [`GlyphOutliner`](https://docs.rs/svg-flat/latest/svg_flat/trait.GlyphOutliner.html) (`rustybuzz` + `ttf-parser`, `cosmic-text`, …); without one, text is skipped |
| Resolve CSS, `<use>`, markers, units and viewports into a flat [`VectorScene`](https://docs.rs/svg-flat/latest/svg_flat/struct.VectorScene.html) of fills, strokes, images and layers for GPU renderers | Decode JPEG, GIF or WebP: PNG and SVG `data:` images are built in, other formats need a host [`ImageDecoder`](https://docs.rs/svg-flat/latest/svg_flat/trait.ImageDecoder.html) (the `image` crate, …) |
| Rasterize on the CPU into straight-alpha `RGBA8` ([`Pixmap`](https://docs.rs/svg-flat/latest/svg_flat/struct.Pixmap.html)), optionally multithreaded, with conversions for `softbuffer`, `tiny-skia` and PNG | Fetch anything: no files, URLs or non-`data:` images are ever read; external references are rejected or ignored |
| Build scenes in code and embed SVG documents in them | Run scripts, SMIL animation, `<foreignObject>` content or interactive pseudo-classes (`:hover`, …) |
| Depend on nothing but `std`, with `#![forbid(unsafe_code)]` | Write SVG: it is a reader and renderer, not an editor or serializer |

The [`integration`](https://docs.rs/svg-flat/latest/svg_flat/integration/index.html)
module has guides and examples for connecting svg-flat to fonts
(`rustybuzz`, `cosmic-text`), image decoders (`image`), GPU renderers
(`vello`, `wgpu`) with `PathId` / `GradientId` caching, GUI toolkits
(`softbuffer`, `tiny-skia`, `egui`, `iced`), and programmatic scenes.
Complete programs are in [`examples/`](https://github.com/torocruzand/svg-flat/tree/main/examples).

## Supported features

| Area | Support |
|---|---|
| Elements | `svg` (root and nested), `g`, `defs`, `use`, `symbol`, `a`, `switch` (`systemLanguage`, `requiredExtensions`), `mask`, `pattern`, `marker`, `path`, `rect` (rounded), `circle`, `ellipse`, `line`, `polyline`, `polygon`, `linearGradient`, `radialGradient`, `stop`, `clipPath`, `image` (`data:` URIs: PNG natively, SVG one level deep, other formats through a plug-in `ImageDecoder`), `text`/`tspan`/`textPath` (through a plug-in glyph outliner; laid out in grapheme clusters; per-cluster `x`/`y`/`dx`/`dy`/`rotate`, `letter-spacing`, `word-spacing`, `xml:space`, bidi reordering with `direction` / `unicode-bidi`, vertical `writing-mode` with `text-orientation` / `glyph-orientation-vertical`, `baseline-shift`, `text-decoration`), `style` |
| Path data | All SVG 1.1 / 2.0 commands, absolute and relative: `M L H V C S Q T A Z`. Arcs become cubic Béziers. Compact number and flag syntax works. Malformed data renders up to the error, as the spec requires (`Path::parse` is the strict version). |
| Geometry | Adaptive De Casteljau flattening with a configurable tolerance. Tight path bounds. |
| Strokes | `miter` / `round` / `bevel` joins, `butt` / `round` / `square` caps, `stroke-miterlimit`, `stroke-dasharray`, `stroke-dashoffset`, and caps on zero-length subpaths |
| Styling | Presentation attributes < `<style>` sheets < inline `style="…"`, then `!important` in the same order. Selectors: type, `*`, `.class`, `#id`, attribute (`[a]`, `=`, `~=`, `\|=`, `^=`, `$=`, `*=`), `:first-child`, `:last-child`, `:only-child`, `:first-of-type`, `:last-of-type`, `:only-of-type`, `:nth-child()`, `:nth-last-child()`, `:nth-of-type()`, `:nth-last-of-type()`, `:root`, `:empty`, `:not()` / `:is()` / `:where()` (compound-selector lists), and the combinators descendant, `>`, `+`, `~`. `@media` queries with media types and `prefers-color-scheme` (`ParseOptions::color_scheme`). Properties: `fill`, `stroke`, `opacity`, `fill-opacity`, `stroke-opacity`, `fill-rule`, `clip-rule`, `display`, `visibility`, `color`, `font-*` and the `font` shorthand, `text-anchor`, `stop-*`, `transform` (CSS syntax and units), `transform-origin`, and the painting properties above |
| Colors | `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()`, `rgba()` (comma or space syntax, `/ alpha`), `hsl()`, `hsla()`, `hwb()`, `lab()`, `lch()`, `oklab()`, `oklch()`, `color()` (`srgb`, `srgb-linear`, `display-p3`, `xyz`, `xyz-d50`, `xyz-d65`), all 148 named colors, `transparent`, `currentColor` |
| Paint | Solid colors, patterns (`patternUnits`, `patternContentUnits`, `viewBox`, `patternTransform`, `href`), linear and radial (focal point, `fr`) gradients, `objectBoundingBox` / `userSpaceOnUse`, `gradientTransform`, `spreadMethod` pad / reflect / repeat, `color-interpolation` (sRGB / linearRGB), `href` inheritance, paint fallbacks |
| Transforms | `matrix`, `translate`, `scale`, `rotate` (with a center), `skewX`, `skewY` |
| Viewport | `viewBox` + `preserveAspectRatio` (all alignments, `meet` / `slice`), absolute and relative units (`px pt pc mm cm in em ex %`) |
| Filters | `filter` with `url()` chains and CSS functions (`blur`, `drop-shadow`, `grayscale`, `sepia`, `saturate`, `hue-rotate`, `invert`, `opacity`, `brightness`, `contrast`); `feGaussianBlur`, `feOffset`, `feFlood`, `feColorMatrix`, `feComponentTransfer`, `feComposite` (incl. `arithmetic`), `feMerge`, `feBlend`, `feMorphology`, `feTile`, `feDropShadow`, `feTurbulence`, `feConvolveMatrix`, `feDisplacementMap`, `feDiffuseLighting`, `feSpecularLighting` (`feDistantLight`, `fePointLight`, `feSpotLight`), `feImage` (local elements and `data:` images); `filterUnits`, `primitiveUnits`, subregions, named results, `color-interpolation-filters` |
| Compositing | `mix-blend-mode` (all 16 blend modes and `plus-lighter`), `isolation`, `paint-order`, `vector-effect: non-scaling-stroke`, `shape-rendering` (aliased `crispEdges`), isolated group opacity, nested clip paths, `clipPathUnits`, masks (luminance / alpha, `maskUnits`, `maskContentUnits`, nested) |
| Rasterizer | Anti-aliased scanline fills, premultiplied 16-bit layers. Opt-in multithreading on `std` only (`RenderOptions::threads`): bands of rows, output identical for every thread count, limits shared by all threads. |
| Scenes and frames | Build a `VectorScene` by hand (`push_fill`, `push_stroke`, `push_layer`, `pop_layer`, `push_document` to embed an SVG at a transform, `push_text` for text laid out through the host outliner) under the same limits as documents. For animation or GPU hosts: per-document geometry, gradient and decoded-image caches with stable `PathId` / `GradientId`, `flatten_into` and `Rasterizer::render_into` reuse memory every frame; `RasterOptions::scale` rasterizes a scene laid out in logical pixels at a HiDPI scale without rebuilding it. `Color::oklch` / `Color::oklab`. |

**Not supported:** external (non-`data:`) images (by design: nothing is
fetched), scripting and SMIL animation, and interactive CSS
pseudo-classes (`:hover`, `:focus`, …; rules using them are skipped).

## Requirements and MSRV policy

Rust **1.100** or newer (edition 2024); `rust-version` in `Cargo.toml`
says the same, and CI builds with exactly that toolchain (pinned in
`rust-toolchain.toml`). The minimum supported Rust version may rise in a
minor release (`0.x` → `0.x+1` while the version starts with 0), never in
a patch release, and every rise is recorded in the changelog.

## Cargo features and `cfg`s

svg-flat has **no Cargo features** and no optional code: every build has
the same parser, renderer and limits, on every target `std` supports:
Linux, macOS, Windows, iOS, Android and `wasm32-unknown-unknown` (CI
tests Linux, macOS and Windows and builds `wasm32-unknown-unknown`;
docs.rs documents one target per platform). Multithreaded rasterizing is a
run-time option (`RenderOptions::threads`) built on `std::thread::scope`;
on targets that cannot start threads (`wasm32-unknown-unknown`) it renders
on the calling thread. The only custom `cfg` is `kani`, set by the Kani
verifier for the proofs in `docs/verification.md`; it never changes normal
builds.

## API stability

The public API was frozen for 0.1.0 and follows
[semantic versioning](https://semver.org): while the version is `0.x`, a
breaking change bumps the minor version. Structs that may gain fields
(`ParseOptions`, `RenderOptions`, `RenderLimits`, the scene commands, …)
and enums that may gain variants (`SvgError`, `SceneCommand`, `Paint`,
`BlendMode`, …) are `#[non_exhaustive]`: build options from `default()`
with the builder-style setters, scene commands with their `new`
constructors, and keep a wildcard arm when matching. Documents, scenes,
pixmaps and errors are `Send + Sync`.

## Text

svg-flat bundles no font code. To render `<text>`, implement `GlyphOutliner`,
for example with `cosmic-text`, `rustybuzz` + `ttf-parser`, or your engine's
font system, and pass it in `RenderOptions`:

```rust
use svg_flat::{GlyphOutliner, RenderOptions, TextOutline, TextRequest};

struct MyFonts;
impl GlyphOutliner for MyFonts {
    fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
        // Shape `req.text` with `req.font_family`, `req.font_size`, ... and
        // return outlines with the origin at the start of the baseline (y down).
        // `req.rtl` marks a right-to-left run; `req.orientation` asks for
        // vertical layout.
        None
    }
    // Optional: Unicode answers from the host's own tables (svg-flat embeds
    // none). Defaults: every `char` is a cluster, everything is LTR.
    // fn grapheme_boundaries(&self, text: &str) -> Vec<usize> { ... }
    // fn bidi_levels(&self, text: &str, rtl: bool) -> Vec<u8> { ... }
}

let opts = RenderOptions::default().glyph_outliner(Some(&MyFonts));
// doc.render_rgba_with_options(w, h, color, &opts) / doc.flatten_with_options(...)
```

Without an outliner, text is skipped.

The same outliner lays out text outside a document, such as chart labels
or captions: `TextRequest::layout` returns the outline and advance for
measuring, and `VectorScene::push_text` adds the text to a scene as fills.
Both give the same result as a `<text>` element with the same properties.

```rust
use svg_flat::{Color, GlyphOutliner, Path, TextAnchor, TextOutline, TextRequest, Transform, VectorScene};

/// A stand-in font: every character is a box half an em wide.
struct Boxes;
impl GlyphOutliner for Boxes {
    fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
        let width = req.text.chars().count() as f32 * req.font_size / 2.0;
        let mut out = TextOutline::default();
        out.path = Path::rect(0.0, -req.font_size * 0.7, width, req.font_size * 0.7, 0.0, 0.0);
        out.advance = width;
        Some(out)
    }
}

let label = TextRequest::new("Revenue", "sans-serif", 12.0).weight(700);
assert_eq!(label.layout(&Boxes, TextAnchor::Start)?.advance, 42.0);

let mut scene = VectorScene::new(200, 100, Vec::new());
scene.push_text(&Boxes, &label, TextAnchor::Middle, Transform::translate(100.0, 90.0), Color::BLACK.into())?;
assert_eq!(scene.commands().len(), 1);
# Ok::<(), svg_flat::SvgError>(())
```

The trait docs describe implementing `grapheme_boundaries` with
`unicode-segmentation` and `bidi_levels` with `unicode-bidi` (both already
dependencies of cosmic-text). With them, combining marks and emoji
sequences stay whole, and right-to-left and mixed text is reordered; each
bidi run is shaped in one call, in logical order. svg-flat has no font
metrics: decoration lines and the central baseline of sideways vertical
text use typical em fractions, and `textPath` text is always horizontal.

## Security model

| Threat | Mitigation |
|---|---|
| Entity expansion ("billion laughs" via `<!ENTITY>`) | DOCTYPE is skipped. Only the five predefined entities and numeric references are decoded. |
| Reference expansion (`<use>` fan-out) | The expanded size of the reference graph is computed exactly (memoized) and capped by `max_expanded_nodes`. |
| Cycles (`<use>`, `clip-path`, `mask`, markers, patterns, filters, `feImage`, gradient `href`) | Detected at parse time: `SvgError::CyclicReference`. Opt-in `ParseOptions::reject_cyclic_references(false)` renders them instead, cutting each cycle where it closes. |
| Stack overflow | The XML parser, validator and scene walk don't recurse per nesting level (nested clips, masks, patterns and markers recurse only to small fixed depths), so deep documents render on small thread stacks. Nesting depth, including through references, is capped by `max_depth` as a resource bound. |
| External resources | Nothing is ever fetched. External `href` / `url()` values are rejected (`SvgError::ExternalReference`) or ignored, depending on `reject_external_references`. |
| Zip bombs (`.svgz`) | Decompression stops at `max_input_bytes`. CRC-32 is verified and Huffman tables are validated strictly. |
| Attribute and CSS floods | `max_attributes`, indexed selector matching, a name index on elements with many attributes, `max_css_work` (every compound tried costs a unit, including those inside `:is()` / `:not()`, and every attribute lookup is charged by the names it compares), a 16 KiB value cap |
| Geometry blow-up | Off-screen culling before flattening, flattening that stops at the per-path edge budget, stroke point budget with graceful degradation, dash and gradient-stop caps |
| Image bombs | PNG sizes are read from the header before decompressing; decoded images and the parsed size of nested SVG images share `max_image_bytes` per document build; nested SVG images also share a quarter of `max_input_bytes` and one `max_css_work` over the document's lifetime; identical `data:` URIs decode once |
| Layer memory | Layers sized to their bounding box, `RenderLimits::{max_layer_depth, max_layer_bytes}`; cached pattern tiles and spare layers kept by a `Rasterizer` count against the same budget |
| Hand-built scenes | `push_*` methods count draws and layers against `max_scene_commands` and cap nesting at `MAX_LAYER_NESTING`; the rasterizer enforces `max_scene_commands` on any command list |
| Namespace floods | Each distinct namespace URI is stored once per parse, within fixed count and byte caps, so a name's size does not depend on its URI |
| Render time | `RenderLimits::max_pixel_work` bounds the work of a render approximately (draws and clip shapes by area and edges, layers by area, filters by area times a measured per-primitive weight) without any host help; cooperative cancellation (`RenderOptions::cancel`) is checked while building the scene, between draws, every 32 rows of a fill and every 16 rows of a filter primitive, and stops every rasterizer thread. Parsing has no cancel flag: its limits bound it (stylesheet matching about half a second at the default `max_css_work`, on the worst shapes measured). |
| Malformed numbers / geometry | Non-finite values are rejected or skipped everywhere. A grammar-based and mutation fuzzer runs on every pull request, coverage-guided (libFuzzer) targets on every merge to `main`, and 1.2M fuzz cases nightly. |

All limits are configurable through `ParseOptions` and `RenderLimits`. See
[SECURITY.md](https://github.com/torocruzand/svg-flat/blob/main/SECURITY.md) for the full threat model.

## Limits

Parsing and rendering never read files or open sockets, and every loop,
allocation and recursion driven by the input is bounded by the limits
below. The defaults suit untrusted input on a desktop or server. With
them, one parse plus render of a hostile document can still use a few
GiB at peak (layers and filter buffers up to 1 GiB, decoded images and
nested SVG documents 256 MiB, path data and the parsed tree roughly
10-16× the 64 MiB input).

Time is bounded approximately, not measured. Rasterizing is charged in
`max_pixel_work` units, weighted per draw (area and edges) and per filter
primitive from measurements on one laptop (about 2-3 ns per unit there),
so the default budget is about ten seconds of rendering on such a
machine; a single draw or filter charged just under the budget can take
that long, and slower machines take longer. Stylesheet matching is
charged in `max_css_work` units (about half a second at the default
budget, measured on the worst shapes known), and nested SVG images share
one more such budget over a document's lifetime. Set
`RenderOptions::cancel` from a timer for a wall-clock deadline on
rendering; parsing takes no cancel flag. Constrained hosts should lower
the limits, for example:

```rust
use svg_flat::{ParseOptions, RenderLimits, RenderOptions};

let parse = ParseOptions::default()
    .max_input_bytes(4 << 20)
    .max_nodes(100_000)
    .max_expanded_nodes(1_000_000);
let limits = RenderLimits::default()
    .max_layer_bytes(128 << 20)
    .max_image_bytes(32 << 20)
    .max_scene_commands(100_000)
    .max_pixel_work(1 << 29);
let render = RenderOptions::default().limits(limits);
# let _ = (parse, render);
```

| Limit | Default | Exceeding it |
|---|---|---|
| `ParseOptions::max_input_bytes` | 64 MiB (also caps decompressed `.svgz`); SVG images nested as `data:` URIs share a quarter of it, decoded or parsed, over the document's lifetime | `SvgError::InputTooLarge`; a nested SVG image over its share is not drawn |
| `ParseOptions::max_nodes` | 1,000,000 | `SvgError::TooManyNodes` |
| `ParseOptions::max_depth` | 128 (never above `MAX_DEPTH_CEILING` = 4096) | `SvgError::TooDeep` |
| `ParseOptions::max_expanded_nodes` | 8,000,000 (weighted by geometry size) | `SvgError::ExpansionLimit` |
| `ParseOptions::max_attributes` | 1024 per element | `SvgError::TooManyAttributes` |
| `ParseOptions::max_css_work` | 50,000,000 matching steps: one per compound selector tested (nested `:not()` / `:is()` ones included), plus every attribute lookup by the attribute names it compares; nested SVG images share one more such budget | `SvgError::StyleTooComplex`; a nested SVG image over the shared budget is not drawn |
| `RenderLimits::max_scene_commands` | 1,000,000 draws and layers | the rest of the document is dropped; `push_*` returns `SvgError::SceneCommandLimit` |
| `RenderLimits::max_path_edges` | 4,000,000 per fill or stroke (flattening stops at twice as many points) | strokes fall back to bevel joins and butt caps, then are skipped; fills are skipped |
| `RenderLimits::max_layer_depth` | 64 layers allocated at once | deeper layers are applied to each draw directly |
| `RenderLimits::max_layer_bytes` | 1 GiB of layer, clip, filter and pattern-tile buffers | as above; filters run at reduced resolution |
| `RenderLimits::max_image_bytes` | 256 MiB per document build: decoded image pixels, plus the estimated parsed size of nested SVG images | later images are not drawn |
| `RenderLimits::max_pixel_work` | 2³² work units, about ten seconds on a laptop (approximate): every draw its scanned area plus its edges, every layer and clip its area (clips also their edges), every filter its area times a measured per-primitive weight | a filter that does not fit runs at reduced resolution; otherwise the rest of the scene is dropped |
| `raster::MAX_PIXELS` | 8192 × 8192 output pixels | `SvgError::InvalidSize` |
| `image::MAX_IMAGE_PIXELS` | 4096 × 4096 per embedded image | the image is not drawn |
| `filter::MAX_FILTER_PIXELS` | 4096 × 4096 filter working area (in filter space for rotated or skewed elements) | the filter runs at reduced resolution; the element is hidden only if no resolution fits |
| `filter::MAX_PRIMITIVES` | 64 primitives per filter chain | the element is not drawn |
| `scene::MAX_GRADIENT_STOPS` | 1024 per gradient | later stops are ignored |
| `raster::MAX_THREADS` | 64 rasterizer threads | clamped |
| XML namespace URIs | each distinct URI stored once per parse: at most 4096 URIs of up to 512 bytes, 256 KiB in all | further URIs count as one foreign namespace (their elements are not rendered either way) |

Filters, masks, patterns, markers and text have further fixed caps,
listed in [AGENTS.md](https://github.com/torocruzand/svg-flat/blob/main/AGENTS.md#resource-limits-where-the-bounds-live).

## Rasterizer

The rasterizer uses 8 vertical sub-scanlines per pixel, with exact (analytic)
horizontal coverage per span, streamed row by row. Fill rules are non-zero
and even-odd. Compositing is source-over in premultiplied 16-bit precision,
with isolated layers (sized to their bounding box) for group opacity and
clipping. Output is straight-alpha `RGBA8`. Helpers convert to
premultiplied RGBA (the `tiny-skia` layout), to `0RGB` `u32` (the `softbuffer`
format), or to an uncompressed PNG.

```sh
cargo run --release --example render -- input.svg output.png 512
```

Hosts that redraw every frame keep one scene, one `Rasterizer` and one
`Pixmap`, so steady-state frames reuse their buffers:

```rust
use svg_flat::{Color, Pixmap, RasterOptions, Rasterizer, RenderOptions, SvgDocument, VectorScene};

let doc = SvgDocument::parse(r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><circle cx="4" cy="4" r="3"/></svg>"#)?;
let (mut scene, mut raster, mut frame) = (VectorScene::default(), Rasterizer::new(), Pixmap::empty());
for size in [64, 64, 128] {
    doc.flatten_into(&mut scene, size, size, Color::BLACK, &RenderOptions::default());
    raster.render_into(&scene, &mut frame, &RasterOptions::default())?;
}
# Ok::<(), svg_flat::SvgError>(())
```

## Testing

```sh
cargo test                       # unit, analytic, adversarial, format, regression and golden tests
cargo clippy --all-targets -- -D warnings
cargo doc --no-deps
UPDATE_GOLDEN=1 cargo test --test golden   # regenerate reference images
```

- **Analytic tests** (`tests/render.rs`) check pixels against values derived
  from the geometry: exact rect coverage, half-pixel anti-aliasing, πr² circle
  area, cap areas, gradient ramps, clip regions.
- **Golden images** (`tests/golden/*.pam`) were rendered by svg-flat itself
  and checked by eye. They guard against regressions; they are not a
  comparison with another renderer.
- **Reference suite**: `examples/reference_suite.rs` compares renders with
  the reference images of the [resvg test suite](https://github.com/linebender/resvg/tree/main/crates/resvg/tests);
  a weekly workflow runs it (no panics or hangs). 1294 of 1754 tests match
  (1317 of 1798 with `--lenient-cycles`); the
  remaining mismatches are listed in `docs/ARCHITECTURE.md`.
- **Differential testing against resvg**: [`tools/compare-resvg`](https://github.com/torocruzand/svg-flat/blob/main/tools/compare-resvg/README.md)
  renders any set of SVG files with svg-flat and with resvg and writes a
  report sorted by discrepancy, with side-by-side and heatmap images and
  timings for both (a standalone crate; the library stays dependency-free).
- **Verification tooling** ([docs/verification.md](https://github.com/torocruzand/svg-flat/blob/main/docs/verification.md)):
  coverage-guided cargo-fuzz targets, Miri, AddressSanitizer,
  ThreadSanitizer and MemorySanitizer runs of the test suite, a
  cargo-geiger unsafe audit, Kani proofs of small critical functions, and
  cargo-mutants on the parsers and decoders.

## Contributing

See [CONTRIBUTING.md](https://github.com/torocruzand/svg-flat/blob/main/CONTRIBUTING.md), [AGENTS.md](https://github.com/torocruzand/svg-flat/blob/main/AGENTS.md) (also the
rules for AI coding agents), [docs/ARCHITECTURE.md](https://github.com/torocruzand/svg-flat/blob/main/docs/ARCHITECTURE.md) and
the [Code of Conduct](https://github.com/torocruzand/svg-flat/blob/main/CODE_OF_CONDUCT.md). Report vulnerabilities privately as
described in [SECURITY.md](https://github.com/torocruzand/svg-flat/blob/main/SECURITY.md).

## License

Licensed under either of [Apache License, Version 2.0](https://github.com/torocruzand/svg-flat/blob/main/LICENSE-APACHE) or
[MIT license](https://github.com/torocruzand/svg-flat/blob/main/LICENSE-MIT) at your option.
