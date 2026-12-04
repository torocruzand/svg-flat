# AGENTS.md — rules for AI coding agents (and humans) working on svg-flat

This file is the canonical instruction set for automated contributors
(Claude Code, Copilot, Cursor, Codex, Aider, …). `CLAUDE.md` and
`.github/copilot-instructions.md` point here. Read it fully before changing
anything.

## What this project is

`svg-flat` is a **zero-dependency, `#![forbid(unsafe_code)]` Rust library**
that parses SVG (including `.svgz`), resolves it into a renderer-agnostic
vector draw list (`VectorScene`), and rasterizes it on the CPU into RGBA8
(`Pixmap`). It processes **untrusted input**: every SVG must be assumed
hostile.

## Priority order (non-negotiable)

When goals conflict, decide in this order:

1. **Security**: no panics, no unbounded memory or time, no external I/O,
   on any input.
2. **Efficiency**: bounded allocations, linear-time parsing, no needless
   copies.
3. **Compatibility**: SVG 1.1 / SVG 2 behaviour as implemented by browsers.
4. **Speed**: raw throughput.

A faster or more feature-complete change that weakens 1 or 2 is rejected.

## Hard rules

- **No dependencies.** `[dependencies]` and `[dev-dependencies]` stay empty.
  Do not add crates, build scripts, proc macros or git submodules. If you
  think one is needed, stop and ask a maintainer.
- **No `unsafe`.** It is forbidden at the crate level; never relax this.
- **No panics on input.** `unwrap`, `expect`, `panic!`, `unreachable!`,
  `todo!` and `unimplemented!` are denied by lints in library code. Be
  careful with slice indexing, integer arithmetic (use `saturating_*` /
  `checked_*` where values come from input), `as` casts from floats (clamp
  first; NaN must be handled) and division (guard zero). `f32::clamp` and
  `f64::clamp` panic on a NaN or inverted bound, so `clippy.toml` bans them:
  use `crate::num::ClampSafe::clamp_safe`, which has the same results
  without the panic (a NaN input still stays NaN).
- **No external access.** Never read files, open sockets, follow URLs, or
  resolve `href`s other than local `#fragment`s. External references are
  rejected or ignored according to `ParseOptions::reject_external_references`.
- **Every loop, recursion and allocation driven by input must be bounded**
  by a limit in `ParseOptions` / `RenderLimits`, a module constant, or a
  budget (see "Resource limits" below). Recursion depth must have an
  explicit bound. Prefer iterative algorithms.
- **No breaking changes to the public API** without a CHANGELOG entry under
  "Changed" and a semver-appropriate version bump. The API was frozen for
  0.1.0; the "API compatibility" CI job checks every pull request against
  it (`.github/semver-baseline`). Releasing is a maintainer step: see
  `RELEASING.md`.
- **Toolchain**: Rust 1.100 (`rust-toolchain.toml`), edition 2024. Use
  modern idioms (let-chains, `let … else`, `is_some_and`, `as_chunks`,
  `Vec::from_fn`, `#[expect(…, reason = "…")]` instead of `#[allow]`).

## Repository map

| Path | Purpose |
|---|---|
| `src/lib.rs` | `SvgDocument`, `ParseOptions`, `RenderOptions`, `SvgError`, CSS cascade, reference-graph validation |
| `src/xml.rs` | Non-recursive XML tokenizer and tree builder (no entity expansion) |
| `src/encoding.rs` | gzip detection, BOM / UTF-16 / Latin-1 / Windows-1252 decoding |
| `src/inflate.rs` | Hardened DEFLATE / gzip / zlib decoder |
| `src/image.rs` | `data:` URIs, base64, hardened PNG decoder |
| `src/filter.rs` | Filter effect types and the CPU implementation |
| `src/css.rs` | Selector parsing / matching (combinators, attributes, pseudo-classes) |
| `src/color4.rs` | CSS Color 4 functions (`lab`, `oklch`, `color()`, …) |
| `src/lexer.rs` | Shared number and list micro-syntax lexer |
| `src/style.rs` | Colors, paints, lengths, CSS declarations and selectors |
| `src/transform.rs` | Affine transforms, `viewBox`, `preserveAspectRatio` |
| `src/path.rs` | Path model and SVG path-data parser (arcs become cubics) |
| `src/geometry.rs` | Points, rects, adaptive and culled Bézier flattening |
| `src/stroke.rs` | Stroke expansion: dashes, joins, caps, point budget |
| `src/scene.rs` | `VectorScene` types, the programmatic builder API, per-document caches and the document → scene builder |
| `src/scene/text.rs` | Text layout through the host's `GlyphOutliner`: clusters, bidi, vertical text, decorations |
| `src/raster.rs` | Scanline anti-aliasing rasterizer, reusable `Rasterizer`, layers, `Pixmap`, PNG writer |
| `src/integration.rs` | Documentation-only module: integration guides for fonts, image decoders, GPU and GUI hosts (doctests use mocks; external crates in `ignore` blocks) |
| `tests/render.rs` | Analytic pixel tests (expected values derived from geometry) |
| `tests/golden.rs` | Golden-image regression tests (`tests/golden/*.pam`) |
| `tests/security.rs` | Malformed / cyclic / external-reference input |
| `tests/adversarial.rs` | Regression tests for every DoS vector ever found |
| `tests/regressions.rs` | Replays `tests/data/regressions/*.svg`: every input that ever crashed or hung |
| `tests/text_api.rs` | `TextRequest::layout` / `VectorScene::push_text`: identical to `<text>`, limits, hostile outliners |
| `tests/formats.rs` | `.svgz`, zip bombs, text encodings |
| `tests/*_budgets.rs`, `tests/xml_namespaces.rs` | Regression tests for CSS, filter, image and rasterizer work budgets and namespace interning |
| `examples/` | `render` (SVG → PNG), `gpu_scene`, `hybrid_scene` and `host_plugins` (integration patterns), `bench`, `reference_suite`, `amplification` (CI) |
| `docs/ARCHITECTURE.md` | Data flow and invariants: read before structural changes |
| `tools/compare-resvg/` | Differential testing against resvg: report, side-by-side and heatmap images, timings (standalone crate, never a library dependency) |
| `tools/gpu-scene-bench/` | Frame-reuse benchmarks (criterion, stats_alloc; standalone crate, never a library dependency) and `baseline.md` |
| `fuzz/` | Grammar-based fuzzer (separate unpublished crate); run it after changing parsing or rendering |
| `fuzz-libfuzzer/` | cargo-fuzz (libFuzzer) targets: standalone nightly-only crate, never a library dependency |
| `site/` | Project website (GitHub Pages): `index.html`, favicon, `robots.txt`, `sitemap.xml`; `build.sh` assembles it and renders its PNG images with the `render` example |
| `docs/verification.md` | Fuzzing, Miri, sanitizers, unsafe audit, Kani proofs, mutation testing: how to run them and what they found |

## Resource limits (where the bounds live)

| Concern | Bound |
|---|---|
| Input size, nodes, depth, attributes | `ParseOptions::{max_input_bytes, max_nodes, max_depth, max_attributes}` |
| Decompressed `.svgz` size | `max_input_bytes`, enforced inside `inflate` |
| Reference fan-out (`<use>`, `clip-path`), weighted by geometry size | `ParseOptions::max_expanded_nodes` |
| CSS matching | `ParseOptions::max_css_work` (every compound test, nested ones included); selectors over `css::MAX_SELECTOR_WEIGHT` compounds and values over `style::MAX_PROPERTY_LEN` are ignored |
| Builder work (element visits, bbox walks, gradient resolution) | `Builder::budget` (= `max_expanded_nodes`) |
| Gradient stops, dash entries, cached gradients | `MAX_GRADIENT_STOPS`, `MAX_DASH_ENTRIES`, `MAX_CACHED_GRADIENTS` |
| Edges per fill/stroke, stroke outline points | `RenderLimits::max_path_edges` (flattening stops at 2 × that many points) |
| Layers (count and bytes) | `RenderLimits::{max_layer_depth, max_layer_bytes}`; cached pattern tiles count in the same bytes |
| Output size | `raster::MAX_PIXELS` |
| Emitted draw commands and layers (marker / `<use>` amplification) | `RenderLimits::max_scene_commands` (also enforced by the rasterizer on top-level draws and layers) |
| Hand-built scenes (`VectorScene::push_*`, `push_document`) | `max_scene_commands` (draws and layers), `scene::MAX_LAYER_NESTING`; `clear` keeps ≤ 2 × `max_scene_commands` capacity |
| Per-document caches | one path per node (`max_nodes`), `MAX_CACHED_SHAPES` basic shapes, `MAX_CACHED_GRADIENTS` stop lists |
| `Rasterizer` state kept between frames | spare layers within `max_layer_bytes`, buffers trimmed to `max_path_edges`, `MAX_CACHED_LUTS`, `MAX_SPARE_LAYERS` |
| Filters | `filter::MAX_PRIMITIVES`, `MAX_FILTER_PIXELS`, `MAX_KERNEL`, octave cap, buffer budget from `max_layer_bytes`; edge bleed past the canvas capped by `raster::MAX_FILTER_BLEED` and an area factor |
| Images | `image::MAX_IMAGE_PIXELS`, `RenderLimits::max_image_bytes` (decoded pixels per build, charged from the PNG header), decode once per distinct `data:` URI, SVG images one level deep |
| Mask / pattern / marker nesting, pattern tile size | `MAX_MASK_NESTING`, `MAX_PATTERN_NESTING`, `MAX_MARKER_NESTING`, `MAX_SUBRENDER_NESTING`, `MAX_TILE_DIM`, `MAX_TILE_PIXELS` |
| Text | `MAX_TEXT_CHARS` per `<text>` (also bounds outliner calls), cluster boundaries read up to text length + 2, bidi levels clamped to 125 (reordering passes), `MAX_BIDI_CONTROLS`, `MAX_DECORATIONS`, `MAX_DECORATION_RECTS`, tspan nesting 32 |
| Render work | `RenderLimits::max_pixel_work` (scanned draw area, layer and clip area, filter area × `filter::work_per_pixel`) |
| Wall-clock time | Host-controlled `RenderOptions::cancel` (`AtomicBool`), polled in the builder, between draws, every 32 fill rows and every 16 filter-kernel rows |

A new feature that iterates over input **must** hook into one of these, or
add a new documented limit with a test.

## Definition of done

Run all of the following; every one must pass with zero warnings:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo test --release --all-targets
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
(cd fuzz && cargo run --release -- 100000)   # after parser/renderer changes
```

On every PR, CI also builds for `wasm32-unknown-unknown` and runs a
20k-case fuzz smoke test; every merge to `main` adds a short cargo-fuzz run
of each libFuzzer target and AddressSanitizer. The grammar fuzzer runs
1.2M cases nightly, and the heavier tools (coverage included) run weekly;
see `docs/verification.md`. When you add a
parser, decoder or public entry point, add or extend a cargo-fuzz target
for it.

Also:

- **Attack your change.** For each new loop, allocation or recursion, write a
  hostile input (huge counts, deep nesting, NaN/∞, enormous coordinates,
  self-references) and add it to `tests/adversarial.rs` using
  `common::timed` (30 s bound, scalable with `SVG_FLAT_TEST_TIME_SCALE`).
  Size inputs so they run in well under a second locally: CI runners are
  several times slower.
- **Fuzz findings and crash reports** become regression inputs: minimize
  the document, add it to `tests/data/regressions/` with a leading XML
  comment describing the original failure, then fix the bug.
- **New rendering behaviour** needs an analytic test in `tests/render.rs`
  (compute the expected pixels from geometry). Golden images are only for
  regression; regenerate them with `UPDATE_GOLDEN=1 cargo test --test golden`
  **only** when an intentional rendering change was verified visually, and
  say so in the PR.
- **Docs**: update `CHANGELOG.md` (Unreleased) and, if user-visible, the
  README feature table. Public items need doc comments (`missing_docs` is
  denied).

## Style

- Small, focused commits with imperative subjects ("Add pattern paint").
- Comments explain *why* (invariants, spec references, security
  reasoning), not *what*.
- Keep functions short; extract helpers rather than nesting deeply.
- Floating point: use `f32` for geometry (GPU-friendly), `f64` where
  precision matters (arc conversion, inversion).
- Never silently change output for valid documents without a test that
  proves the new output is more correct.

## Things agents must not do

- Do not push, tag, publish to crates.io, or edit GitHub settings unless a
  maintainer explicitly asks in the current conversation.
- Do not weaken, delete or "fix" tests to make them pass; fix the code or
  explain why the test is wrong.
- Do not raise default limits to make a hostile test pass.
- Do not commit generated artifacts other than intentional golden images
  and test fixtures under `tests/`.
- Do not add telemetry, network access, file-system access, or `std::process`
  use to the library.
- Do not run cargo-mutants (or any other open-ended, unbounded-memory run)
  on a developer machine: it runs only in the weekly CI workflow. A
  mutant that stops a parser's cursor grows a `Vec` without bound; local
  runs drove test processes to 40-80 GiB and panicked a 16 GB Mac's kernel
  three times, and macOS does not enforce `ulimit -v`. cargo-fuzz keeps
  its default `-rss_limit_mb`. See `docs/verification.md`.
