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
| Reference cycles | Rejected at parse time (`CyclicReference`) |
| Stack exhaustion | Iterative XML parser, validator and scene walk (heap work lists, no per-level recursion); nested paint servers, markers, masks and `feImage` capped by small constants; depth capped by `max_depth` (at most `MAX_DEPTH_CEILING`) as a resource bound |
| Zip bombs (`.svgz`) | Decompression stops at `max_input_bytes` |
| Corrupt compressed data | Strict Huffman validation; CRC-32 / Adler-32 verified |
| Attribute floods | `max_attributes` per element |
| CSS selector or cascade blow-up | Indexed matching, folded universal rules, `max_css_work`, value length cap |
| Geometry blow-up (curves, strokes, dashes) | Off-screen culling, per-path edge budget, stroke point budget with graceful degradation, dash count cap |
| Layer memory (opacity / clip nesting) | Bounding-box-sized layers, `max_layer_depth`, `max_layer_bytes`, virtual-layer fallback |
| Gradient stop floods | Stops capped and shared; resolution charged to the builder budget |
| External resource access | Nothing is ever fetched; external references rejected (or ignored if configured) |
| Unbounded render time | Cooperative cancellation via `RenderOptions::cancel` |
| Memory-safety bugs | `#![forbid(unsafe_code)]`, zero dependencies |

## Hardening guidance for integrators

- Keep `reject_external_references = true` unless you control the input.
- Lower `ParseOptions` and `RenderLimits` to match your use case (for
  example, icons rarely need more than 10k nodes).
- Run rendering on a worker thread and set `RenderOptions::cancel` from a
  timer to enforce a deadline.
- Parsing takes no cancel flag. Its time is bounded by `ParseOptions`
  alone, and stylesheet matching by `max_css_work`: lower it if parse
  latency matters, and parse on a worker thread too.
- Rendering needs a fixed amount of stack, whatever the nesting depth:
  256 KiB is enough in release and debug builds.
- Choose the output size yourself: never take it from the document
  unchecked (`try_render_rgba` rejects sizes above `MAX_PIXELS`).
