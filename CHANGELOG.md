# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Security (phase 18)
- `feConvolveMatrix` no longer panics when the kernel sum overflows or a
  kernel, divisor or bias value is huge, infinite or NaN (audit C1). An
  overflowing kernel sum now falls back to a divisor of 1, like a zero
  sum, and every output channel is finite and in range. `f32::clamp` and
  `f64::clamp` are banned in the crate in favour of a panic-free helper.
- Decoded images share a byte budget per document build: new
  `RenderLimits::max_image_bytes` (default 256 MiB, nested SVG images
  included). PNG sizes are charged from the header before inflating, and
  identical `data:` URIs are decoded once. A PNG decodes only if its
  peak (RGBA output plus inflated scanlines, known from the header) fits
  the remaining budget; the decoded pixels stay charged. Nested SVG
  images share the parent's image budget and element-visit budget
  (audit L2). Twenty-four copies of a 4096² PNG in a 20 KB `.svgz`
  previously held 1.7 GB.
- Filter primitives poll the cancel flag every 16 rows, and primitives
  whose results the output never reads are skipped. A chain of 63
  full-size `feConvolveMatrix` primitives used to ignore cancellation for
  15 s per megapixel; it now stops within milliseconds.
- `max_css_work` now charges every compound selector test, including
  those nested in `:not()`, `:is()` and `:where()`. Before, nested
  compounds were free, so one rule could make parsing take seconds per
  thousand elements (audit H2). Selectors with more than 1024 compounds
  in all, nested ones included, are skipped.
- Fills, strokes, clip shapes, `stroke::stroke_to_path` and `<textPath>`
  stop flattening once a path exceeds twice `max_path_edges` points,
  instead of flattening it completely and then discarding it: a 61 KB
  `.svgz` path peaked at 711 MB, now 119 MB. New
  `Path::flatten_culled_limited` gives hosts the same bound.
- Layers count against `RenderLimits::max_scene_commands` in the scene
  builder and the rasterizer, as the README always said: empty filtered
  groups multiplied by `<use>` produced 100k layers and no draws.
- New `RenderLimits::max_pixel_work` (default 2³², about ten seconds on a
  laptop) bounds render time without a cancel flag: draws, layers, clip
  shapes and filters (weighted per primitive) are charged, and the rest
  of the scene is dropped once it is spent. A 1.3 KB document of one
  million full-canvas draws took an estimated 43 minutes at 1024²; it now
  stops after about 11 s.

### Added (phase 18)
- XML namespace prefixes are resolved against `xmlns` / `xmlns:*`
  declarations: `svg:rect` under `xmlns:svg` is SVG, elements bound to
  another namespace are not rendered, any prefix bound to XLink works as
  `xlink:`, and `xlink:` or `svg:` prefixes bound elsewhere are not
  references. Documents without declarations behave as before. Entities
  are still never expanded.
- `mix-blend-mode: plus-lighter`: premultiplied source and backdrop are
  added and clamped, alpha included. New `BlendMode::PlusLighter`
  (`feBlend` keeps rejecting it, as the Filter Effects spec requires).

### Performance (phase 18)
- Decoded `data:` images (and parsed SVG images) are cached per document
  and reused by later flattens; each build still charges their pixels to
  `max_image_bytes`. Re-flattening a document with a 4096² PNG went from
  128 ms to 42 µs per frame.
- The scanline rasterizer merges newly active edges into the sorted
  crossing list instead of re-sorting it, and lets the insertion sort
  repair more reordering before falling back (still linear per
  sub-scanline). Output is byte-identical; the stroked icon benchmark
  renders 16% faster (779 → 655 µs) and the resvg suite 10-13% faster.

### Fixed (phase 18)
- Filters on rotated, skewed or mirrored elements run in filter space
  (the element's user space scaled by the transform's axis lengths) and
  the result is drawn back through the remaining transform, as resvg and
  browsers do. Offsets, blurs, lighting and subregions used to follow the
  device axes: 12 more resvg reference tests match.
- Filtered elements whose filter region exceeds `MAX_FILTER_PIXELS`
  (4096², reached by full-canvas filters at 4096 px outputs and above)
  or the filter memory budget are filtered at reduced resolution (the
  layer averaged down by an integer factor, upsampled afterwards) instead
  of disappearing.

## [0.1.0] - unreleased

The first release. It has not been tagged or published yet; see
`RELEASING.md`. The public API is frozen as of this section: from here
on, breaking changes need a new minor version and a "Changed" entry. The
entries below record development history; "Changed" entries before
phase 17 describe changes between unpublished development snapshots, not
breaking changes for crate users.

### Changed (phase 17: API freeze)
- Internal helpers are no longer public: the `geometry` Bézier functions
  (`flatten_cubic`, `flatten_cubic_culled`, `flatten_quad`,
  `quad_to_cubic`, `eval_cubic`, `cubic_extrema`, `signed_area`),
  `style::parse_color` and `style::NAMED_COLORS` (use `Color::parse`),
  and `stroke::dash_polylines` (dashing happens inside stroking). Use
  `Path::flatten` / `Path::flatten_culled` to flatten curves.
- `stroke::stroke_polylines` takes a point budget and returns `None` when
  the outline would exceed it (it was `stroke_polylines_limited`; the
  old unbudgeted `stroke_polylines` is gone). `stroke::stroke_to_path`
  takes the same budget and returns `Option<Path>` instead of an empty
  path. `stroke::DEFAULT_MAX_STROKE_POINTS` is a reasonable budget.
- `Path::from_svg` is now `Path::parse_lenient`.
- `LineJoin`, `BlendMode`, `filter::CompositeOp`, `filter::FilterInput`
  and `PathError` are `#[non_exhaustive]`.
- Pure public functions (constructors, accessors, conversions, parsers,
  renderers) are `#[must_use]`.

### Added (phase 17)
- `Align` is re-exported at the crate root, next to `AspectRatio`.
- Compile-time `Send + Sync` guarantees for `SvgDocument`, `VectorScene`,
  `SceneCommand`, `Pixmap`, `Rasterizer`, the option, limit and error
  types.
- Documentation: every enum variant and every error case is documented,
  runnable examples on the main types, and README sections on default
  limits, Cargo features and `cfg`s (there are none besides `kani`), the
  MSRV policy and API stability.
- `RELEASING.md` with the steps for the first release (not done yet).
- The API compatibility CI job compares against the frozen API
  (`.github/semver-baseline`) instead of the pull request's base branch.
- The package ships only `src/`, the README, CHANGELOG, SECURITY.md and
  licenses: 26 files, 193 KiB compressed (was 108 files, 286 KiB).

### Added (phase 16: differential testing against resvg)
- `tools/compare-resvg`, a standalone crate (never a library dependency)
  that renders SVG files with svg-flat and with resvg 0.50.0 at the same
  size and reports the maximum channel difference, mean absolute error,
  share of differing pixels and parse / render times for both, sorted
  worst first, with `[svg-flat | resvg | heatmap]` images. Each renderer
  runs in its own child process per file under time and memory limits,
  and canvases are capped at 4096 px per side and 4 MP. CI builds, lints
  and smoke-runs it; a manual workflow runs it on the resvg suite. On
  that suite (1801 files) svg-flat never faulted, the two agree within
  3/255 on 28 files and within 1% of pixels on 1354, and svg-flat took
  0.66× resvg's time.

### Added (phase 15: verification tooling)
See `docs/verification.md` for how to run each tool and what it found.
- cargo-fuzz (libFuzzer) targets in the standalone `fuzz-libfuzzer/`
  crate: parsing, rendering with small limits, CSS, path data, PNG,
  image hrefs and the programmatic scene API, seeded from the test data
  and the resvg suite. 30 s per target on every pull request, 20 minutes
  weekly.
- Miri on the unit tests (pull requests) and the API tests (weekly).
- AddressSanitizer and ThreadSanitizer runs of the whole test suite on
  pull requests and MemorySanitizer weekly, with std rebuilt.
- A cargo-geiger job confirming there is no `unsafe` in the crate.
- Nine Kani proofs of small critical functions (crossing-key packing and
  sort, channel / opacity clamps, gradient and coverage indexing, PNG
  sampling and unfiltering bounds), run on every pull request.
- Weekly cargo-mutants on the parsers and decoders (CI only, under a
  4 GiB per-process limit); new tests for the surviving limit and
  validation mutants raised the score on the re-run modules from 88.4% to
  96.0%.

### Fixed (phase 15)
- Smooth image sampling overflowed `i64` when a nearly singular image
  transform mapped pixels to huge texel coordinates (found by the `scene`
  fuzz target; a panic with overflow checks, a wrap-around without).
- Every parse loop whose only exit is a cursor moving forward now stops
  if the cursor stalls, and list loops cap their length by the input
  length (defence in depth, prompted by runaway mutants).
- Four timing checks in `tests/security.rs` ignored
  `SVG_FLAT_TEST_TIME_SCALE`.

### Fixed (phase 14: reference-suite mismatches)
The resvg reference suite (commit 433d021) now matches 1280 of 1754
tests in strict mode (was 1216) and 1303 of 1798 with `--lenient-cycles`
(was 1239); 91.0% of the non-text tests match (was 86.3%). No previously
matching test regressed, nothing panics, the slowest test takes under
10 ms and `--threads 4` output is identical to single-threaded output.
- SVG 2 `context-fill` / `context-stroke` from `<use>` and markers; paint
  servers resolve in the context element's space and bounding box.
- `stop-color: inherit` and `currentColor` on stops resolve from the
  gradient's own ancestors.
- Gradient and pattern attributes are inherited through `href` only when
  valid; gradient geometry only from gradients of the same kind.
- Radial gradients follow SVG 2: `fr` may reach or exceed `r`, a focal
  point outside the end circle makes a cone, negative `r` / `fr` clamp
  to 0.
- The fallback color of a `url()` paint is used when the paint server
  cannot be drawn (no stops, objectBoundingBox units on a zero-size box).
- An invalid `url()` inside a filter list is skipped.
- Filter number pairs with more than two values are invalid.
- Filter primitive subregions default to the union of their inputs'
  subregions (except `feTile` and standard inputs).
- `drop-shadow()`: the color defaults to the element's `color`, `em`
  lengths use its font size, and the blur length is the standard deviation.
- `feTurbulence` seeds are truncated toward zero; invalid `tableValues`
  lists are empty.
- `flood-color` / `flood-opacity` `inherit`, inherited `clip-rule` into
  clip paths, inherited `color-interpolation` into gradients and
  `overflow: inherit` on markers.
- `<switch>` may choose a `display: none` child; conditional attributes
  apply to the root element; `<symbol>` `x` / `y`; images have their
  viewport as bounding box; `<style type>` is case-insensitive.
- Markers on all basic shapes, marker percentages against the viewport,
  and the `marker` shorthand is CSS-only (no presentation attribute).

### Added (phase 13: scene construction and frame reuse)
- Per-document caches: geometry of `path` / `polyline` / `polygon` and
  resolved gradient stops are computed once per document (shared by
  clones) and reused by every flatten. `PathId` and `GradientId`
  (`FillCommand::path_id`, `StrokeCommand::path_id`,
  `LinearGradient::stops_id`, `RadialGradient::stops_id`) identify the
  shared allocations, so GPU hosts can key uploads by them across frames.
- `SvgDocument::flatten_into` writes into an existing `VectorScene`;
  `VectorScene::clear` keeps capacity up to twice `max_scene_commands`.
- `Rasterizer` with `render_into(&scene, &mut pixmap, &opts)`: edge,
  crossing, row and point buffers, spare layer buffers (counted against
  `max_layer_bytes`) and gradient lookup tables are kept between frames.
- Building scenes by hand: `VectorScene::push_fill`, `push_stroke`,
  `push_image`, `push_layer`, `pop_layer`, `with_limits`, `open_layers`.
  Draws and layers count against `max_scene_commands`, layers nest at
  most `scene::MAX_LAYER_NESTING` deep, and errors are the new
  `SvgError::SceneCommandLimit`, `LayerNesting` and `UnbalancedLayer`.
- `VectorScene::push_document` embeds a document at a transform, clipped
  to its viewport; it fits whole or leaves the scene unchanged.
- `SceneCommand::device_bounds`, computed on demand.
- `Color::oklab` and `Color::oklch` (non-finite input gives transparent
  black).
- `From` impls building a `Paint` from a color, gradient or pattern.
- `tools/gpu-scene-bench`: a standalone criterion / allocation benchmark
  crate (not a dependency of the library) with recorded numbers in its
  `baseline.md`.

### Changed (phase 13)
- `Paint::LinearGradient`, `Paint::RadialGradient` and `Paint::Pattern`
  are boxed: `SceneCommand` shrinks from 192 to 112 bytes.
- `VectorScene::commands` is private: read it with `commands()` or
  `into_commands()`, build with `VectorScene::new` or the `push_*` methods.
- The rasterizer enforces `max_scene_commands` on top-level draws, so a
  hand-built command list cannot exceed it either.
- A group whose only effect is opacity and which holds a single fill or
  stroke folds the opacity into that draw's paint (no layer); a solid
  color folds only while opaque, so deep opacity chains keep 16-bit
  precision.

### Fixed (phase 13)
- A hand-built radial gradient with a NaN radius panicked in the
  rasterizer (found by the extended fuzzer).

### Added (phase 12: text)
- `GlyphOutliner::grapheme_boundaries` and `GlyphOutliner::bidi_levels`,
  with defaults that keep the old behaviour (every `char` a cluster,
  everything left-to-right). The host's shaper supplies the Unicode
  answers, so the crate stays free of Unicode tables and dependencies;
  the trait docs show `unicode-segmentation` / `unicode-bidi` /
  cosmic-text implementations.
- Bidi: the `<text>` element is one paragraph with its `direction` as
  base direction; `unicode-bidi` (`embed`, `isolate`, `bidi-override`,
  `isolate-override`, `plaintext`) becomes explicit controls in the text
  given to the host. Chunks are reordered by the levels (UAX #9 rule L2)
  and every bidi run is shaped in one call with `TextRequest::rtl`.
  `text-anchor` start and end follow the base direction.
- Vertical text: `writing-mode` `vertical-rl`, `vertical-lr`, `tb`,
  `tb-rl`, with `text-orientation` and `glyph-orientation-vertical`.
  Upright and mixed runs are requested with the new
  `TextRequest::orientation` (`TextOrientation`); sideways runs are shaped
  horizontally and rotated onto the central baseline.
- `baseline-shift` (`sub`, `super`, lengths, percentages; nested shifts
  add up) and `text-decoration` (`underline`, `overline`,
  `line-through`, drawn as geometry with the declaring element's paint).
- `direction`, `unicode-bidi`, `writing-mode`,
  `glyph-orientation-vertical`, `baseline-shift` and `text-decoration`
  presentation attributes; `text-orientation` as a CSS property.

### Changed (phase 12)
- Text is laid out in grapheme clusters: `x`/`y`/`dx`/`dy`/`rotate` lists
  index UTF-16 code units (SVG 2 addressable characters) and apply to
  whole clusters, ignoring the values given to the rest of a cluster, so
  combining marks and emoji sequences are never shaped apart.
  `letter-spacing` counts clusters, and `word-spacing` applies to every
  CSS word separator (U+0020, U+00A0, U+1361, U+10100, U+10101, U+1039F,
  U+1091F), not only U+0020.
- `TextRequest` has new `rtl` and `orientation` fields.
- Text layout moved to `src/scene/text.rs`.

### Fixed (phase 12)
- `Path::rect` panicked on a negative or NaN width or height.

### Security (phase 12)
- Outliner answers are untrusted: cluster boundaries out of range,
  inside a `char`, unsorted or duplicated are dropped (O(n log n) at
  most, reading at most text length + 2 entries); bidi levels of the
  wrong length are ignored and levels are clamped to 125, which bounds
  reordering to 125 linear passes; non-finite advances count as zero.
  `MAX_BIDI_CONTROLS` bounds the inserted controls, `MAX_DECORATIONS`
  the decorations per run and `MAX_DECORATION_RECTS` the decoration
  rectangles per `<text>`. Tested with hostile outliners and texts past
  `MAX_TEXT_CHARS`.

The resvg reference suite is unchanged (1216 of 1754 match, identical
scores per test); it renders without an outliner, so `text/` tests show
no text and do not measure this phase.

### Added (phase 11: speed)
- Opt-in multithreaded rasterization: `RasterOptions::threads` and
  `RenderOptions::threads` (default 1, clamped to `MAX_THREADS` = 64).
  Large fills, layer compositing and the final 8-bit conversion split
  into bands of rows on `std::thread::scope`; no `unsafe`, no
  dependencies. Output is identical for every thread count, byte for
  byte (tested on the golden cases, the regression corpus, hostile
  documents under tight limits, and the resvg suite with
  `reference_suite --threads N`). Layer decisions never depend on the
  thread count, and extra threads' scratch memory must fit the remaining
  `max_layer_bytes`. Cancellation stops every band. Threads that cannot
  be created leave their work to the calling thread, and on
  `wasm32-unknown-unknown` threads are not tried.
- `examples/bench.rs`: filter, mask, pattern and clip cases, and
  `BENCH_THREADS`.

### Changed (phase 11)
- Clip masks cost each shape's own area, not the clip's: shapes are
  scanned over their device bounds, a child's own `clip-path` is rendered
  over those bounds only, and shapes whose rows are already fully covered
  are skipped. Clip coverage within 1/4096 of full snaps to 1, so shapes
  with fractional edges saturate. A `<clipPath>` of 6,000 canvas-sized
  rects at 1024 px: 5.35 s → 12.7 ms. Shapes whose bounds include pixels
  that never become fully covered (for example under a sparse own clip)
  still cost their bounds' area each, within `MAX_CLIP_SHAPES` and
  cancellation.
- Scan crossings are ordered by position, then by activation order,
  packed into integer keys, so a row's coverage does not depend on the
  rows scanned before it.
- Filters borrow their inputs instead of copying them, move a result into
  its last in-place reader, and build `SourceAlpha` only when it is read:
  peak memory drops by one or two 16-byte-per-pixel buffers per filter
  chain. The memory budget reserves the same amounts as before. A masked
  layer without a clip uses the mask values directly.

Benchmarks (`cargo run --release --example bench`, Apple M-series,
4 performance cores, best of several runs; single-threaded numbers vary
by about ±10% between runs on this machine):

| Case | Before | After, 1 thread | After, 4 threads |
|---|---|---|---|
| icon (stroked), 1024 px | 5.91 ms | 6.13 ms | 1.95 ms |
| 5000 translucent circles | 22.7 ms | 25.7 ms | 25.0 ms |
| 20k-segment stroke | 52.1 ms | 44.6 ms | 16.3 ms |
| full-canvas gradient + layer, 2048 px | 27.5 ms | 28.8 ms | 8.5 ms |
| blurred circle | 15.7 ms | 15.3 ms | 13.1 ms |
| drop shadow + color matrix | 37.0 ms | 35.7 ms | 32.0 ms |
| luminance mask | 16.9 ms | 18.3 ms | 7.7 ms |
| pattern fill | 17.3 ms | 18.2 ms | 5.0 ms |
| clip: 6000 full rects | 5.35 s | 12.7 ms | 7.5 ms |
| clip: 6000 small circles | 17.7 ms | 21.0 ms | 18.3 ms |

Interleaved A/B runs against the phase 10 code: stroked icon level,
20k-segment stroke 18% faster, documents of many small shapes about 6%
slower (the price of the deterministic crossing order). Filters and clip
masks still run on one thread. The resvg reference suite is unchanged:
1216 of 1754 match, with identical scores per test.

### Changed (phase 10: core architecture)
- Scene building no longer recurses per nesting level: the scene walk and
  the bounding-box walk run on heap-allocated work stacks, so any document
  the limits accept renders on a small thread stack (tests use 256 KiB).
  Paint servers, markers, masks and `feImage` still start nested walks,
  each capped by a small constant independent of `max_depth`.
- `MAX_DEPTH_CEILING` raised from 512 to 4096. It is now a resource bound
  (work-stack size, reference chains), not a stack-overflow guard; the
  stack-size guidance in `ParseOptions::max_depth`, `SECURITY.md` and the
  README is gone.
- Filters see content beyond the canvas edges ("edge bleed"): a blur near
  an edge pulls in off-canvas content and `feOffset` shifts it in. Filtered
  layers may extend past the canvas within `MAX_FILTER_BLEED`, 4x their
  canvas-clipped area, `MAX_FILTER_PIXELS` and `max_layer_bytes`; a filter
  that runs out of memory is retried on the canvas-clipped part.

### Fixed (phase 10)
- In lenient-cycle mode, a branching `<use>` cycle under a filtered or
  masked element no longer exhausts the element budget in the
  bounding-box walk (which left the document blank).

### Added (phase 9: remaining features)
- Filters: `feDiffuseLighting` and `feSpecularLighting` with
  `feDistantLight`, `fePointLight` and `feSpotLight` (`LightSource`), and
  `feImage` for local elements and `data:` images (`FilterKind::Image`;
  at most 4 rendered per filter, nesting capped at 2, cycles rejected).
  `feComposite operator="lighter"`.
- CSS: `:not()`, `:is()`, `:where()`, `:nth-child()`, `:nth-last-child()`,
  `:nth-of-type()`, `:nth-last-of-type()`, `:first-of-type`,
  `:last-of-type`, `:only-of-type` (sibling positions precomputed in
  O(n)), and `@media` queries with `prefers-color-scheme`
  (`ParseOptions::color_scheme`, `ColorScheme`).
- `color-interpolation: linearRGB` on gradients
  (`LinearGradient::linear_rgb`, `RadialGradient::linear_rgb`).
- Encodings: Windows-1250, Windows-1251, ISO-8859-2, ISO-8859-15, KOI8-R.
- `ParseOptions::reject_cyclic_references(false)`: an opt-in lenient
  policy that renders cyclic documents, cutting each cycle where it
  closes.
- Reference suite: 86.3% of the non-text resvg tests match (was 79.6%).

### Fixed (phase 9)
- Element `opacity` is applied after a filter, and only once with a
  blend mode (it was folded into the paint in both cases).
- Filter errors follow other renderers: an unknown `in` reads the
  default input; a zero or negative `feMorphology` radius passes the
  input through; an explicit zero `divisor` or an out-of-range target in
  `feConvolveMatrix` gives transparent output; `feColorMatrix saturate`
  is clamped to 0..1; `currentColor` in `flood-color` and
  `lighting-color` resolves within the filter.

### Changed (rename to svg-flat)
- The crate is renamed from `svg-std` to **`svg-flat`** (`use svg_flat::…`)
  and the repository moved to `github.com/torocruzand/svg-flat`: `-std`
  read as a statement about `no_std` support, which confused Rust users.
  "flat" names what the crate does, flattening SVG into a resolved draw
  list or pixels. The test time-scale variable is now
  `SVG_FLAT_TEST_TIME_SCALE`, and the logos were replaced.

### Added (phase 8: reference suite)
- `examples/reference_suite.rs` renders a suite of SVG + reference PNG
  pairs and reports how many match. A weekly workflow runs it on the
  resvg test suite (pinned commit): no panics, no hangs (slowest test
  4 ms), and 79.6% of the non-text tests match (was 71.6%). The 44
  rejected documents are by design (reference cycles, external
  references, one `windows-1251` file).
- Masks honour `color-interpolation: linearRGB` (`Mask::linear_rgb`).
- `clip-path` on the children of a `<clipPath>` (`ClipShape::clip`).
  Shapes per resolved clip are capped at 65 536, shared copies included.
- `data:` URIs without a media type are sniffed for SVG content.

### Fixed (phase 8)
- Gradient stops are interpolated unpremultiplied, as the spec requires.
- `isolation` and `mix-blend-mode` are CSS-only: XML attributes of those
  names are ignored.
- `transform-origin` follows CSS syntax (one or two values, keywords in
  either order) and applies to `gradientTransform` and `patternTransform`.
- `<ellipse>`: a missing or negative `rx`/`ry` is `auto` (SVG 2).
- A `<symbol>` instantiated by `<use>` applies its own opacity, clip,
  mask and filter.
- A filter list with a malformed entry (unknown function, negative
  amount, unitless `hue-rotate` angle, bad `drop-shadow()` arguments) is
  ignored and the element renders unfiltered; it was hidden or partly
  filtered.
- Non-invertible `gradientTransform` / `patternTransform` values are
  ignored instead of hiding the paint.
- `transform` on the root `<svg>` applies in canvas space after the
  viewBox mapping, about the center; `transform` on nested `<svg>`
  elements is honoured; a `<use>`d `<svg>` keeps its `x` and `y`.

### Added (phase 7: stability)
- CI: an informational API-compatibility job (`cargo semver-checks`
  against the PR's base branch) flags accidental breaking changes.
- Regression corpus: `tests/data/regressions/` holds minimized inputs that
  once crashed or hung (seeded with the four filter overflows found during
  development); `tests/regressions.rs` replays each one.
- `MAX_DEPTH_CEILING` (512): `ParseOptions::max_depth` is clamped to it, so
  no configuration can make rendering recurse deep enough to overflow a
  default 2 MiB thread stack (an overflow aborts the process).
- Scene building honours `RenderOptions::cancel` (polled every 256 element
  visits), and the new `SvgDocument::try_flatten_with_options` reports
  cancellation as `SvgError::Cancelled`; previously only rasterization
  could be cancelled.

### Changed (rename)
- The crate is renamed from `svg4rust` to **`svg-std`** (`use svg_std::…`)
  and the repository moved to `github.com/torocruzand/svg-std`: the name
  states its defining property (built on `std` only, no dependencies, no
  `unsafe`) and avoids the `4rust` suffix usually used for bindings. The
  test time-scale variable is now `SVG_STD_TEST_TIME_SCALE`, and the logos
  were replaced.

### Added (phase 6: CI and test infrastructure)
- `fuzz/`: the grammar-based fuzzer as an unpublished std-only crate.
- CI: wasm32 build, 20k-case fuzz smoke test per PR, coverage report, and
  a nightly 4 × 300k-case fuzzing workflow.

### Changed (phase 5: release readiness)
- The README is the crate documentation (its Rust examples run as
  doctests), uses absolute links so images and documents work on
  crates.io and docs.rs, and the published package excludes
  repository-only files (CI, logos, agent rules).
- API freeze for future additions: option structs (`ParseOptions`,
  `RenderOptions`, `RenderLimits`, `RasterOptions`, `StrokeStyle`) and
  scene types (`VectorScene`, `FillCommand`, `StrokeCommand`,
  `LayerCommand`, `ImageCommand`, `ClipPath`, `ClipShape`, `Mask`,
  `PatternPaint`, `GradientStop`, `LinearGradient`, `RadialGradient`,
  `TextRequest`, `TextOutline`, `Filter`, `FilterPrimitive`) are
  `#[non_exhaustive]`, so new fields are not breaking changes. Build options
  with chainable setters (`ParseOptions::default().max_depth(64)`) or by
  assigning fields on a `default()` value, and scene types with the new
  `new` constructors.
- Default `ParseOptions::max_depth` lowered from 256 to 128, and heavy
  builder helpers kept out of line: the deepest accepted document now needs
  95 KiB of stack in release builds (was 207 KiB) and 239 KiB in debug (was
  463 KiB). Documented in `ParseOptions::max_depth` and `SECURITY.md`.
- `Transform` components are `f64` (constructors take `impl Into<f64>`):
  composing large translations with scales no longer loses precision
  (a `viewBox` at map coordinates around 1e7 was off by tens of pixels).

### Performance (phase 4)
- Scan conversion is limited to each shape's horizontal extent and clears
  only touched accumulator cells (edges right of the target are collapsed
  instead of dropped).
- Scanline crossings stay sorted incrementally (budgeted insertion sort
  with an O(n log n) fallback).
- Fast paths: solid paint blending, opaque stores, incremental linear
  gradients, plain layer compositing, and a cheaper final 16-bit to 8-bit
  conversion.
- `examples/bench.rs`: a zero-dependency benchmark.
- Release-build results on an Apple-silicon laptop (before → after):
  stroked icon at 1024 px 9.8 → 5.9 ms; 5000 translucent circles 62 →
  22 ms; 20k-segment stroke 57 → 52 ms; 2048 px gradient + layer 34 →
  27 ms. A worst-case crossing input went from 11.3 s to 3.3 s.

### Added (phase 3: rendering features)
- `<mask>`: luminance and alpha (`mask-type`) masks, `maskUnits`,
  `maskContentUnits`, mask regions and nested masks (`Mask`, `MaskKind`,
  `LayerCommand::mask`). Cyclic masks are rejected; over-budget masked
  layers are hidden rather than revealed.
- `<pattern>` paint (`Paint::Pattern`, `PatternPaint`): `patternUnits`,
  `patternContentUnits`, `viewBox`, `preserveAspectRatio`,
  `patternTransform` and `href` inheritance. Tiles are rendered at device
  resolution (capped at 2048 px per axis / 1 MPx) and sampled bilinearly;
  content and tiles are cached; pattern cycles are rejected and nesting is
  capped.

- Markers: `marker-start`, `marker-mid`, `marker-end` and the `marker`
  shorthand on paths, lines, polylines and polygons, with `orient`
  (`auto`, `auto-start-reverse`, angles), `markerUnits`, `refX`/`refY`,
  `markerWidth`/`markerHeight`, `viewBox` and overflow clipping. Marker
  cycles are rejected and nesting is capped.

- Painting: `paint-order`, `vector-effect: non-scaling-stroke`,
  `shape-rendering` (`crispEdges` / `optimizeSpeed` disable anti-aliasing;
  `FillCommand::anti_alias`, `StrokeCommand::anti_alias`), `mix-blend-mode`
  with all 16 CSS blend modes (`BlendMode`, `LayerCommand::blend`) and
  `isolation`.

- CSS: combinators (descendant, `>`, `+`, `~`), attribute selectors,
  `:first-child`, `:last-child`, `:only-child`, `:root`, `:empty`,
  `!important`, the `transform` property (CSS syntax and angle units,
  `translateX/Y`, `scaleX/Y`, `skew`), `transform-origin` and the `font`
  shorthand. Selector matching charges every backtracking step to
  `max_css_work`; unsupported selectors are skipped.

- CSS Color 4: `hwb()`, `lab()`, `lch()`, `oklab()`, `oklch()` and
  `color()` (`srgb`, `srgb-linear`, `display-p3`, `xyz`, `xyz-d50`,
  `xyz-d65`), with hue units and `none` components; results are clamped
  to sRGB.

- Conditional processing: `systemLanguage` (matched against the new
  `RenderOptions::languages`, default `["en"]`) and `requiredExtensions`
  on any element, and `<switch>` renders its first passing child.

- Text layout: per-glyph `x`/`y`/`dx`/`dy`/`rotate` lists,
  `letter-spacing`, `word-spacing`, `xml:space="preserve"` and
  `<textPath>` (`href` or `path`, `startOffset`, `text-anchor`). Plain runs
  are still shaped whole (kerning kept); adjusted characters are shaped
  individually. Layout is capped at 1M characters per `<text>`.

- `<image>` with `data:` URIs (`SceneCommand::Image`, `ImageCommand`):
  PNG through a new hardened zero-dependency decoder (`image::decode_png`:
  every color type and bit depth, palette + `tRNS`, Adam7, CRC checks,
  4096 × 4096 limit, exact inflate limit), SVG images rendered as vectors
  one level deep, and other formats through a host `ImageDecoder`
  (`RenderOptions::image_decoder`). Supports `preserveAspectRatio`,
  intrinsic sizes and `image-rendering`. Decoding happens once per element
  and is charged to the builder budget; external images are never fetched.

- Filters (`filter::Filter`, `LayerCommand::filter`): `url()` chains and
  CSS filter functions; `feGaussianBlur`, `feOffset`, `feFlood`,
  `feColorMatrix`, `feComponentTransfer`, `feComposite`, `feMerge`,
  `feBlend`, `feMorphology`, `feTile`, `feDropShadow`, `feTurbulence`,
  `feConvolveMatrix`, `feDisplacementMap`, with `filterUnits`,
  `primitiveUnits`, subregions, named results, `SourceGraphic` /
  `SourceAlpha` and linearRGB/sRGB per primitive. Bounded: at most 64
  primitives, 16 MPx working area, results freed after last use, O(n)
  blur and morphology for any radius, 15×15 kernels, 10 octaves. Lighting
  and `feImage` produce transparent output. Invalid filter references hide
  the element. Known limitation: content outside the canvas does not
  bleed into filters near the canvas edge.

### Security (phase 3)
- `RenderLimits::max_scene_commands` (default 1M) caps emitted draw
  commands, bounding amplification such as markers on every vertex.

### Changed (phase 3)
- `Paint` and `SceneCommand` are `#[non_exhaustive]`.

### Security
- Curves are culled against the visible area before flattening; huge
  off-screen control points no longer cause unbounded subdivision.
- Strokes:
  - round joins are wedges instead of full circles, and arc segments are
    capped;
  - stroke expansion has a point budget, degrading to bevel/butt and then
    skipping;
  - strokes entirely off screen are culled.
- Layers:
  - layers and clip masks are allocated only for their device bounding box;
  - layer depth and memory are bounded (`RenderLimits`), with a virtual-layer
    fallback;
  - empty layers are skipped.
- Coverage is streamed row by row (no full-size masks).
- XML:
  - attribute count per element is limited (`max_attributes`) and duplicate
    detection is no longer quadratic;
  - entity decoding no longer rescans the input for every `&` (it was
    quadratic).
- CSS:
  - rules are indexed by id, class and tag, universal rules are folded, and
    matching work is budgeted (`max_css_work`, `StyleTooComplex`);
  - declarations are filtered to presentation properties and shared
    (`Arc`), and values over 16 KiB are ignored.
- `<use>` expansion is weighted by geometry size, so large paths referenced
  many times are bounded.
- Scene building:
  - path geometry is parsed once and shared (`Arc<Path>`);
  - gradient stops are capped (`MAX_GRADIENT_STOPS`), shared and cached with
    bounded caches;
  - dash arrays are capped (`MAX_DASH_ENTRIES`);
  - the builder budget now covers bounding-box walks and gradient
    resolution.
- Rendering can be cancelled cooperatively (`RenderOptions::cancel`,
  `SvgError::Cancelled`).

### Added
- `.svgz` support through a hardened, zero-dependency DEFLATE / gzip / zlib
  decoder (zip-bomb limit, checksum verification).
- Text encodings: UTF-8 BOM, UTF-16 LE/BE (BOM or signature), ISO-8859-1
  and Windows-1252 via the XML declaration.
- `RenderLimits`, `RasterOptions`, `render_scene_with_options`.
- `stroke::stroke_polylines_limited`, `stroke::DEFAULT_MAX_STROKE_POINTS`.
- `Path::flatten_culled`, `geometry::flatten_cubic_culled`,
  `Rect::{intersects, intersection, outset}`.
- `SvgError` variants: `TooManyAttributes`, `StyleTooComplex`, `Cancelled`,
  `InvalidEncoding`, `UnsupportedEncoding`, `Decompress`.
- Repository files: `AGENTS.md`, `CLAUDE.md`, Code of Conduct,
  `CONTRIBUTING.md`, `SECURITY.md`, `docs/ARCHITECTURE.md`, issue and PR
  templates.

### Changed
- **MSRV is now Rust 1.100** (edition 2024).
- `SvgError` is `#[non_exhaustive]`; `SvgError::InvalidUtf8` was renamed
  to `InvalidEncoding`.
- Scene types:
  - `FillCommand::path`, `StrokeCommand::path` and `ClipShape::path` are
    `Arc<Path>`;
  - gradient `stops` are `Arc<[GradientStop]>`, and gradients gained an
    `opacity` field;
  - `StrokeStyle::dash_array` is `Arc<[f32]>`.
- `ParseOptions` gained `max_attributes` and `max_css_work`, and
  `max_expanded_nodes` now counts geometry weight (default raised to 8M).
- `RenderOptions` gained `limits` and `cancel`.
- Layers composite in premultiplied 16-bit precision (deep opacity nesting
  is now accurate).

### Initial development snapshot (2026-11-17, not published)
- SVG parser, `VectorScene` emitter and anti-aliased CPU rasterizer with
  zero dependencies.
