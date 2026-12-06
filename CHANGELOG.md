# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.3] - 2026-12-06

### Added

- Scaled rasterization ([#32](https://github.com/torocruzand/svg-flat/issues/32)):
  `RasterOptions::scale` draws a `VectorScene` into a pixmap of
  `ceil(scene size × scale)` pixels, scaled by exactly that factor, so a
  scene laid out in logical pixels renders sharply on HiDPI displays
  without being rebuilt; `RasterOptions::transform` adds a device-space
  transform after the scale; `RasterOptions::output_size` reports the
  resulting size. A non-finite, zero or negative scale is rejected with
  the new `SvgError::InvalidScale`; `MAX_PIXELS` and every
  `RenderLimits` budget apply to the scaled output.

### Fixed

- Layers nested in a clipped or masked layer are limited to its clip and
  mask region bounds ([#33](https://github.com/torocruzand/svg-flat/issues/33)):
  a group inside a small clip no longer allocates, rasterizes and
  charges `max_pixel_work` / `max_layer_bytes` for its whole on-canvas
  content. Output is unchanged; filtered layers keep their region-based
  rectangle, since a filter can pull content from outside the clip.

- A root `<svg>` with `width="0"` or `height="0"` no longer renders its
  content ([#31](https://github.com/torocruzand/svg-flat/issues/31)):
  SVG 2 §8.2 says a zero size disables rendering. `SvgDocument::size`
  reports 0 on that axis, the new `SvgDocument::is_empty_viewport` is
  `true`, `try_render_rgba`, `render_rgba_with_options` and
  `try_flatten_with_options` return the new `SvgError::EmptyViewport`,
  `render_rgba` returns an empty pixmap, `flatten` returns a scene
  without commands, and `VectorScene::push_document` and `<image>`
  elements add nothing. Negative, non-finite and percentage values keep
  falling back to the `viewBox` size (or 100).

## [0.1.2] - 2026-11-29

### Added

- Text without a document ([#25](https://github.com/torocruzand/svg-flat/issues/25)):
  `TextRequest::new` with `weight`, `italic`, `rtl` and `orientation`
  builders; `TextRequest::layout` lays a request out through a
  `GlyphOutliner` (bidi runs, `TextAnchor`) for measuring; and
  `VectorScene::push_text` appends it to a scene. Both match a `<text>`
  element with the same text and properties, and stay within
  `MAX_TEXT_CHARS` (now public, `SvgError::TextTooLong` past it) and
  `max_scene_commands`.

### Documentation

- docs.rs builds the documentation for `x86_64-unknown-linux-gnu`,
  `aarch64-apple-darwin`, `x86_64-pc-windows-msvc` and
  `wasm32-unknown-unknown` ([#27](https://github.com/torocruzand/svg-flat/issues/27)),
  and the README states that svg-flat is platform- and GUI-agnostic.
- Pre-release polish ([#29](https://github.com/torocruzand/svg-flat/issues/29)):
  the README gains a "When to use `svg-flat` (and when not to)" section
  and an example of the text API; `RELEASING.md` covers any version, not
  only the first release; doc comments and docs were reviewed for
  accuracy and consistent style.

### Website

- The site has a description, canonical URL, Open Graph and Twitter Card
  tags, JSON-LD `SoftwareSourceCode` data, `robots.txt` and `sitemap.xml`
  ([#29](https://github.com/torocruzand/svg-flat/issues/29)).
- The favicon is a relative `./favicon.svg` next to `index.html`, so it
  also works when the page is opened as a local file, with PNG fallbacks.
  The PNG favicons and the 1200 × 630 link-preview image are rendered
  from SVG by svg-flat itself when the site is built (`site/build.sh`).

## [0.1.0] - 2026-11-28

The first public release. From this version on, breaking changes to the
public API need a new minor version (while the version starts with 0) and
a "Changed" entry.

### Parsing

- SVG 1.1 / SVG 2 documents from `&str` or bytes: plain or gzip-compressed
  (`.svgz`, through a hardened zero-dependency DEFLATE / gzip / zlib
  decoder with strict Huffman validation and CRC-32 checks).
- Text encodings: UTF-8 (with or without BOM), UTF-16 LE/BE, ISO-8859-1,
  ISO-8859-2, ISO-8859-15, Windows-1250, Windows-1251, Windows-1252 and
  KOI8-R, selected by BOM or the XML declaration.
- A non-recursive XML tokenizer and tree builder. DOCTYPEs are skipped and
  entities are never expanded; only the five predefined entities and
  numeric references are decoded. Namespace prefixes resolve against
  `xmlns` / `xmlns:*` declarations (`svg:rect` under `xmlns:svg` is SVG,
  elements in other namespaces are not rendered, any prefix bound to
  XLink works as `xlink:`).
- CSS: `<style>` sheets and `style` attributes with the full cascade
  (presentation attributes < sheets < inline, then `!important`), type,
  universal, class, id and attribute selectors, structural pseudo-classes
  (`:first-child`, `:nth-child()`, `:nth-of-type()`, `:root`, `:empty`, …),
  `:not()` / `:is()` / `:where()`, all four combinators, and `@media`
  queries with `prefers-color-scheme` (`ParseOptions::color_scheme`).
  Unsupported selectors (`:hover`, …) are skipped.
- Colors: hex forms, `rgb()` / `rgba()`, `hsl()` / `hsla()`, `hwb()`,
  `lab()`, `lch()`, `oklab()`, `oklch()`, `color()` (`srgb`,
  `srgb-linear`, `display-p3`, `xyz`, `xyz-d50`, `xyz-d65`), all named
  colors, `transparent` and `currentColor`.
- Path data: every SVG 1.1 / 2 command with compact number and flag
  syntax; arcs become cubic Béziers. `Path::parse` is strict,
  `Path::parse_lenient` renders up to the first error as the spec requires.
- Conditional processing: `<switch>`, `systemLanguage` (matched against
  `RenderOptions::languages`) and `requiredExtensions`.
- Validation up front: cyclic references (`<use>`, `clip-path`, `mask`,
  markers, patterns, filters, `feImage`, gradient `href`) are rejected with
  `SvgError::CyclicReference`, or cut where they close with
  `ParseOptions::reject_cyclic_references(false)`. External references are
  rejected (`SvgError::ExternalReference`) or ignored; nothing is ever
  fetched.

### Vector scene

- `SvgDocument::flatten` resolves a document into a `VectorScene`: a flat,
  renderer-agnostic list of `SceneCommand`s (`Fill`, `Stroke`, `Image`,
  `PushLayer`, `PopLayer`) in device pixels, with styles, `<use>`,
  symbols, markers, nested viewports, `viewBox` / `preserveAspectRatio`
  and units already resolved. Paths contain only move / line / quad /
  cubic / close segments, ready for GPU path APIs.
- Paints: solid colors, linear and radial gradients (SVG 2 focal radius
  and cones, `spreadMethod`, `gradientTransform`, sRGB or linearRGB
  interpolation, `href` inheritance) and patterns.
- Layers carry opacity, clip paths (nested, with `clipPathUnits`), masks
  (luminance and alpha, nested), the 16 CSS blend modes plus
  `plus-lighter`, `isolation`, and filters. A group whose only effect is
  opacity over a single draw folds into that draw's paint.
- Strokes: all joins and caps, miter limit, dashes, `paint-order`,
  `vector-effect: non-scaling-stroke`, `shape-rendering: crispEdges`, and
  SVG 2 `context-fill` / `context-stroke`.
- Images: `data:` URIs only. PNG through a hardened decoder (every color
  type and bit depth, palette and `tRNS`, Adam7, CRC checks), SVG images
  rendered as vectors one level deep, and other formats (JPEG, GIF, WebP,
  …) through a host-supplied `ImageDecoder`.
- Text: `<text>`, `<tspan>` and `<textPath>` through a host-supplied
  `GlyphOutliner` (no fonts are bundled). Layout in grapheme clusters
  with per-cluster `x` / `y` / `dx` / `dy` / `rotate`, `letter-spacing`,
  `word-spacing`, `xml:space`, `text-anchor`, bidi reordering
  (`direction`, `unicode-bidi`), vertical writing modes
  (`text-orientation`, `glyph-orientation-vertical`), `baseline-shift`
  and `text-decoration`. The host's shaper supplies grapheme and bidi
  answers, so the crate carries no Unicode tables.
- Frame reuse for animation and GPU hosts: the geometry of every shape
  element, gradient stops and decoded images are cached per document
  (shared by clones and threads). `PathId` and `GradientId` identify the
  shared allocations, stable across frames, so hosts can key GPU uploads
  by them, and `SvgDocument::flatten_into` refills an existing scene
  without reallocating.
- Programmatic scenes: `VectorScene::push_fill`, `push_stroke`,
  `push_image`, `push_layer`, `pop_layer`, and `push_document` to embed a
  parsed document at a transform, all under the same limits as documents
  (`SvgError::SceneCommandLimit`, `LayerNesting`, `UnbalancedLayer`).
  `SceneCommand::device_bounds` computes a command's pixel bounds.

### CPU rasterizer

- Anti-aliased scanline rasterizer (8 sub-scanlines, exact horizontal
  coverage), non-zero and even-odd fill rules, premultiplied 16-bit
  layers sized to their bounding box, straight-alpha `RGBA8` output
  (`Pixmap`) with conversions to premultiplied RGBA, `0RGB` `u32` and PNG.
- Filters: `url()` chains and CSS filter functions; `feGaussianBlur`,
  `feOffset`, `feFlood`, `feColorMatrix`, `feComponentTransfer`,
  `feComposite` (including `arithmetic` and `lighter`), `feMerge`,
  `feBlend`, `feMorphology`, `feTile`, `feDropShadow`, `feTurbulence`,
  `feConvolveMatrix`, `feDisplacementMap`, `feDiffuseLighting`,
  `feSpecularLighting` (distant, point and spot lights) and `feImage`.
  Filters on rotated or skewed elements run in filter space, see content
  beyond the canvas edge, and fall back to reduced resolution instead of
  disappearing when their area exceeds the limits.
- `Rasterizer::render_into` keeps edge, row and layer buffers and gradient
  tables between frames.
- Opt-in multithreading (`RenderOptions::threads`, `RasterOptions::threads`)
  on `std::thread::scope`: output is byte-identical for every thread
  count, and every thread shares the same limits and cancel flag.
- Builds for `wasm32-unknown-unknown`, where rendering stays on the
  calling thread.

### Security and resource limits

- Zero dependencies and `#![forbid(unsafe_code)]`. Library code never
  panics on input: `unwrap`, `expect`, `panic!` and friends are denied by
  lints, `f32::clamp` / `f64::clamp` are banned in favour of a panic-free
  helper, and non-finite numbers are rejected or mapped everywhere.
- XML parsing, validation, scene building and filter-space copies don't
  recurse per nesting level (nested clips, masks, patterns and markers
  recurse only to small fixed depths), so deep documents and hand-built
  scenes run on small thread stacks.
- Every input-driven loop, allocation and recursion is bounded:
  - `ParseOptions`: `max_input_bytes` (also caps decompressed `.svgz`),
    `max_nodes`, `max_depth` (clamped to `MAX_DEPTH_CEILING`),
    `max_attributes`, `max_expanded_nodes` (reference fan-out weighted by
    geometry size) and `max_css_work` (every compound selector tested,
    nested ones included, and every attribute lookup by the names it
    compares).
  - `RenderLimits`: `max_scene_commands` (draws and layers),
    `max_path_edges` (flattening stops early), `max_layer_depth`,
    `max_layer_bytes` (layers, clips, filter buffers, cached pattern tiles
    and a `Rasterizer`'s spare buffers), `max_image_bytes` (decoded pixels
    and nested SVG documents per build, sized from headers before
    decoding) and
    `max_pixel_work` (draws by area and edges, layers and clips by area,
    filters by area times a measured per-primitive cost).
  - Fixed caps on output size, image size, filter area, primitives and
    kernels, gradient stops, dash entries, mask / pattern / marker nesting,
    text length, bidi controls, decorations and namespace URIs.
- Cooperative cancellation (`RenderOptions::cancel`, `SvgError::Cancelled`)
  is polled while building the scene, between draws, every 32 rows of a
  fill and every 16 rows of a filter primitive, and stops every rasterizer
  thread.
- Answers from host callbacks (`GlyphOutliner`, `ImageDecoder`) are
  untrusted: out-of-range cluster boundaries and bidi levels are dropped
  or clamped, non-finite advances count as zero, and oversized decoded
  images are discarded.
- Verification: unit, analytic pixel, golden-image, adversarial and
  regression tests; a grammar-based fuzzer on every pull request,
  cargo-fuzz targets on every merge to `main`; Miri, sanitizers, Kani
  proofs, cargo-geiger and mutation testing in CI (see
  `docs/verification.md`). Rendering is compared against the
  resvg reference suite and, differentially, against resvg itself
  (`tools/compare-resvg`).

### Not included

- External resources (files, URLs, non-`data:` images), scripting,
  animation (SMIL), interactive pseudo-classes and bundled fonts or
  Unicode tables are out of scope by design.

[Unreleased]: https://github.com/torocruzand/svg-flat/compare/v0.1.3...HEAD
[0.1.3]: https://github.com/torocruzand/svg-flat/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/torocruzand/svg-flat/compare/v0.1.0...v0.1.2
[0.1.0]: https://github.com/torocruzand/svg-flat/releases/tag/v0.1.0
