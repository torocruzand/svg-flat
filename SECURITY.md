# Security policy

svg-flat is designed to process **untrusted SVG files**. Any input that
makes it panic, hang, use unbounded memory, or access anything outside the
document is a security bug.

## Supported versions

Only the latest released version receives security fixes until 1.0.

## Reporting a vulnerability

Please report privately through GitHub's
[private vulnerability reporting](https://github.com/torocruzand/svg-flat/security/advisories/new).
Include:

- the SVG (or a generator script) that triggers the issue,
- the API call and options used (output size, `ParseOptions`, `RenderOptions`),
- observed behaviour (panic message, time, peak memory).

You will get an acknowledgement within 7 days. Please allow up to 90 days
for a fix before public disclosure; we will credit you unless you prefer
otherwise.

## Threat model

| Threat | Mitigation |
|---|---|
| Entity expansion ("billion laughs") | DOCTYPE skipped; only predefined and numeric entities decoded |
| Reference fan-out via `<use>` / `clip-path` | Exact memoized expansion weight (geometry-weighted) ≤ `max_expanded_nodes` |
| Reference cycles | Rejected at parse time (`CyclicReference`), or cut where they close with `reject_cyclic_references(false)` |
| Stack exhaustion | Iterative XML parser, validator and scene walk (heap work lists, no per-level recursion); nested clip paths, paint servers, markers, masks and `feImage` capped by small constants; depth capped by `max_depth` (at most `MAX_DEPTH_CEILING`) as a resource bound |
| Zip bombs (`.svgz`) | Decompression stops at `max_input_bytes` |
| Corrupt compressed data | Strict Huffman validation; CRC-32 / Adler-32 verified |
| Attribute floods | `max_attributes` per element |
| CSS selector or cascade blow-up | Indexed matching, folded universal rules, `max_css_work` charged per compound tried (nested `:is()` / `:not()` included), value length cap |
| Geometry blow-up (curves, strokes, dashes) | Off-screen culling, flattening that stops at the per-path edge budget, stroke point budget with graceful degradation, dash count cap |
| Image decompression bombs | PNG dimensions checked from the header before inflating; `max_image_bytes` shared by every image of a document build (nested SVG images included); identical `data:` URIs decoded once |
| Layer memory (opacity / clip nesting) | Bounding-box-sized layers, `max_layer_depth`, `max_layer_bytes`, virtual-layer fallback |
| Gradient stop floods | Stops capped and shared; resolution charged to the builder budget |
| External resource access | Nothing is ever fetched; external references rejected (or ignored if configured) |
| Unbounded render time | `RenderLimits::max_pixel_work` (draws, layers, clips, filters weighted per primitive; layers also count against `max_scene_commands`); cooperative cancellation via `RenderOptions::cancel`, polled while building the scene, between draws and every few rows of fills and filter primitives |
| Unbounded parse time | Linear tokenizer and validator; CSS matching bounded by `max_css_work` (about half a second at the default, on the worst shapes measured). Parsing takes no cancel flag. |
| Panics on non-finite values | NaN and infinities are rejected or mapped before reaching `clamp` bounds, divisions or casts; `f32::clamp` / `f64::clamp` are banned in favour of a helper that cannot panic |
| Memory-safety bugs | `#![forbid(unsafe_code)]`, zero dependencies |

## Hardening guidance for integrators

- Keep `reject_external_references = true` unless you control the input.
- Lower `ParseOptions` and `RenderLimits` to match your use case (for
  example, icons rarely need more than 10k nodes).
- Run parsing and rendering on a worker thread. Set `RenderOptions::cancel`
  from a timer to enforce a wall-clock deadline on rendering; parsing is
  bounded by its limits (stylesheet matching by `max_css_work`: lower it
  if parse latency matters) and is not cancellable.
- The defaults allow a few GiB at peak for one hostile document (see the
  README "Limits" section). Lower `max_layer_bytes`, `max_image_bytes`,
  `max_scene_commands`, `max_pixel_work` and `max_input_bytes` on
  constrained hosts.
- `GlyphOutliner` and `ImageDecoder` are trusted host code: svg-flat caps
  how often it calls them and the size of decoded images, but not the
  work they do or the size of the outlines they return.
- Rendering needs a fixed amount of stack, whatever the nesting depth:
  256 KiB is enough in release and debug builds.
- Choose the output size yourself: never take it from the document
  unchecked (`try_render_rgba` rejects sizes above `MAX_PIXELS`).
