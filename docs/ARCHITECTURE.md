# Architecture

```
bytes ──► encoding::decode ──► xml::parse ──► SvgDocument ──► scene::build_scene ──► VectorScene ──► raster::render_scene ──► Pixmap
          (gzip, BOM,           (tree,          (ids, CSS        (cascade, <use>,        (fills,           (scanline AA,
           UTF-16, Latin-1)      limits)         cascade,         gradients, clips,       strokes,          layers, budgets)
                                                 validation)      text, budget)           layers)
```

## 1. Input decoding (`encoding.rs`, `inflate.rs`)

`SvgDocument::from_bytes` detects gzip (`1f 8b`) and inflates it with
an output cap of `max_input_bytes`. CRC-32 and ISIZE are verified, and
concatenated members and zero padding are accepted. The text encoding then
comes from the BOM, from a UTF-16 `<?` signature, or from the XML
declaration. Unknown encodings are an error, never a guess.

## 2. XML (`xml.rs`)

A single forward pass with an explicit element stack and no recursion.
`max_nodes`, `max_depth` and `max_attributes` are enforced as nodes are
created. DOCTYPE internal subsets are skipped, and only the five predefined
entities and numeric references are decoded, so entity expansion attacks
cannot happen. Whitespace-only text is kept only inside text elements.

## 3. Document (`lib.rs`)

* **Id map**: the first element with a given `id` wins.
* **CSS cascade** (`compute_props`):
  * Precedence: presentation attributes < `<style>` rules ordered by
    (specificity, source order) < inline `style`.
  * Only known presentation properties are kept, one entry per property;
    values are `Arc<str>`, so a value cascaded onto many elements is shared,
    never copied.
  * Rules are indexed by id, first class and tag; universal rules are folded
    once.
  * Matching work is charged against `max_css_work`, including value length.
* **Validation** (`validate`): builds a reference graph from tree edges plus
  `<use>` href, gradient href and `clip-path` url edges. An iterative DFS
  with three-color marking rejects cycles. It also memoizes the expanded
  weight of every node (1 plus 1 per 16 bytes of `d`/`points`) and the
  expanded depth, enforcing `max_expanded_nodes` and `max_depth`. External
  references are rejected here.

## 4. Scene building (`scene.rs`)

An iterative walk over an explicit, heap-allocated task stack (render an
element, render the children of an element from index *n*, close a layer,
leave a `<use>`), so thread stack use does not grow with nesting. The
bounding-box walk is iterative too, and cuts reference cycles kept in
lenient mode. Paint servers, markers, masks and `feImage` content start a
nested walk; each kind is capped by a small constant (`MAX_*_NESTING`),
independent of `max_depth`, which bounds only the work stacks. Each element
visit, bounding-box visit and gradient resolution spends from a shared
`budget`.

* `Style` holds only cheap-to-clone data (`Arc` for strings and dash
  arrays), because it is cloned per element.
* Geometry of `path` / `polyline` / `polygon` elements is parsed once and
  shared as `Arc<Path>`, including across `<use>` instances.
* Gradient stops are resolved once per (gradient, current color), capped at
  `MAX_GRADIENT_STOPS`, shared as `Arc<[GradientStop]>`; element opacity is a
  separate `opacity` field so stops are never copied per element.
* Group opacity and `clip-path` become `PushLayer`/`PopLayer`. A shape with
  a single paint folds its opacity into the paint instead.

The resulting `VectorScene` is the public GPU-facing contract: paths are in
user space with a full user→device transform, gradients carry their own
gradient→user transform, and strokes carry their style in user units.

### Frame reuse and programmatic scenes

* **Document caches** (`DocCache`, shared by clones through an `Arc`):
  one `OnceLock` slot per node for `path` / `polyline` / `polygon`
  geometry, and a mutex-guarded map of resolved stops per (owner,
  current color), capped by `MAX_CACHED_GRADIENTS`. An entry is stored
  only once complete (parsing is pure; stops are inserted after their
  budget was charged), so cancellation cannot leave a wrong entry.
  Repeated flattens hand out the same `Arc`s: `PathId` / `GradientId`
  are their addresses, stable while the allocation lives.
* **`VectorScene`** keeps its command list private with two counters
  (open layers, draws + layer pushes) that the `push_*` methods check
  against `max_scene_commands` and `MAX_LAYER_NESTING`. `clear` keeps at
  most twice `max_scene_commands` of capacity. `push_document` builds the
  document capped one draw past the remaining room, so a document that
  does not fit is detected without building more than fits.
* **Opacity folding**: closing a layer that only has opacity (no clip,
  mask, filter, blend) and holds exactly one fill or stroke moves the
  opacity into the paint and drops the layer, in documents and in
  `pop_layer`. One draw covers each pixel once, so this is exact. A solid
  color folds only while opaque, so its 8-bit alpha is rounded at most
  once (as for shape opacity); chained folds would stall deep opacity
  nesting, which the 16-bit layers exist to avoid.

### Text (`scene/text.rs`)

The host's `GlyphOutliner` shapes text and answers the Unicode questions;
svg-flat embeds no Unicode tables. Every answer is untrusted.

1. **Collect.** Whitespace is collapsed and positioning lists are indexed
   in UTF-16 code units (SVG 2 addressable characters), at most
   `MAX_TEXT_CHARS` characters per `<text>`. `unicode-bidi` on the text
   and its tspans becomes explicit bidi controls (at most
   `MAX_BIDI_CONTROLS`).
2. **Clusters and levels.** `grapheme_boundaries` splits the text into
   clusters (also split where the style changes); boundaries are read up
   to `len + 2`, then filtered, sorted and deduplicated. `bidi_levels`
   gives one level per character of the paragraph; a wrong-length answer
   means all left-to-right, and levels are clamped to 125. A cluster takes
   the positioning and level of its first character.
3. **Chunks.** Each absolutely positioned cluster starts a chunk. Its
   clusters are grouped into shaping runs (one style, one level, no
   individual positioning or spacing), reordered by UAX #9 rule L2 (at
   most 125 linear passes) and shaped whole, so the shaper never sees a run
   cut apart. `text-anchor` follows the base direction and, in vertical
   writing modes, the y axis.
4. **Decorations** are rectangles in each run's glyph frame, merged per
   chunk and declaring element, and capped by `MAX_DECORATION_RECTS`.

## 5. Rasterization (`raster.rs`)

1. **Layer bounds pass.** One linear pass computes each layer's device
   bounding box (content ∪, ∩ clip ∩ viewport). Empty layers are skipped
   entirely; the others allocate only their box.
   * **Filter edge bleed.** A filter near an edge must see content just
     outside the canvas. When filter regions extend past it, the scene is
     shifted by a whole-pixel offset (at most `MAX_FILTER_BLEED` per side)
     so the canvas sits inside a larger "world"; the base layer stays
     canvas-sized. A filtered layer (and what it contains) may extend into
     the margin by the widest amount that keeps it within 4× its
     canvas-clipped area (or 2¹⁸ px), `MAX_FILTER_PIXELS` and
     `max_layer_bytes`. If the filter still runs out of memory it is
     retried on the canvas-clipped part, so bleed never loses output.
     `composite` clips layers to their parent.
2. **Fill.**
   * The path is transformed to device space.
   * It is flattened with `flatten_culled`: curve pieces whose control hull
     misses the target rect become chords, which is exact for coverage.
   * Edges are built: those above, below or right of the rect are dropped,
     and those left of it are collapsed onto `x = rect.x0 - 1`, keeping
     their winding contribution. The edge count is capped by
     `max_path_edges`.
   * Coverage is scan-converted with 8 sub-scanlines and analytic horizontal
     spans, and each row is streamed straight into the layer.
3. **Stroke.**
   * Flattened and expanded in user space (correct for non-uniform
     transforms), culled against the inverse-mapped device rect grown by
     the stroke's reach.
   * Expansion runs under a point budget. If the budget is exceeded, the
     stroke is retried with bevel joins and butt caps, and skipped if it is
     still too large.
   * The outline polygons all have positive orientation, so non-zero
     filling gives their union.
4. **Layers.**
   * Pixels are premultiplied 16-bit RGBA; 8-bit would stall deep opacity
     chains.
   * A layer that would exceed `max_layer_depth` or `max_layer_bytes`
     becomes *virtual*: its opacity and clip multiply each child draw
     instead.
5. **Gradients.**
   * A 256-entry LUT, built in one merge walk.
   * Cached per (stop list, opacity).
   * Two-point conical radial gradients, with the focal point clamped
     inside the end circle.
6. **Cancellation.** The `cancel` flag is checked between commands and
   every 32 rows.
7. **Threads** (opt-in, `RasterOptions::threads`).
   * Commands still run in order on the calling thread; large fills, layer
     compositing and the final 8-bit conversion split their rows into
     bands on `std::thread::scope`.
   * A row's coverage depends only on the edges: crossings are ordered by
     (x, edge index), so a band starting mid-shape gives the same pixels
     as one pass, and every thread count gives the same bytes.
   * Layer decisions (real or virtual, memory) never depend on the thread
     count. Extra threads' scratch must fit the remaining
     `max_layer_bytes`, or fewer threads are used.
8. **Reusable state** (`Rasterizer`). Buffers move into the renderer for
   a frame and back afterwards: edges, crossings and coverage rows,
   flattened fill points (fills flatten straight into them), spare layer
   buffers and gradient lookup tables. Spare layers count with live
   layers against `max_layer_bytes`; point and edge buffers are trimmed
   to `max_path_edges`. A lookup table holds a `Weak` to its stops, so
   its pointer key cannot be reused by another stop list while the entry
   exists; dead entries are pruned each frame. Pattern tiles are not
   kept between frames. Top-level draws beyond `max_scene_commands` are
   skipped, whoever built the scene.
9. **Clip masks.** Each shape is scanned over its own device bounds, and
   skipped when the rows it touches are already fully covered; coverage
   within 1/4096 of full snaps to 1 so fractional edges saturate.

## Reference-suite mismatches

`examples/reference_suite.rs` against the resvg tests (commit 433d021):
1280 of 1754 match in strict mode, 1303 of 1798 with `--lenient-cycles`.
What remains, and why:

* **Text (about 385 tests).** The suite renders without a
  `GlyphOutliner`; the library has no fonts or Unicode tables by design.
  Non-text tests that merely contain a label (the filter-function and
  clip-path text tests) fail for the same reason.
* **Rejected documents (47 errors in strict mode).** Reference cycles
  (`<use>`, clip paths, masks, markers, patterns, gradients, filters) are
  rejected unless `reject_cyclic_references(false)`; external references
  (`xlink:href` to files) are always refused. Both are security choices.
* **External resources and image formats (12).** External images and
  `feImage` files are never loaded; JPEG, GIF and WebP have no decoder
  (only PNG and SVG data URIs are supported).
* **Filters on rotated or skewed elements (about 12).** Filters run in an
  axis-aligned device-space region; resvg evaluates them in the
  element's user space and transforms the result. Supporting that needs
  a filter-space layer in the rasterizer.
* **resvg-specific behaviour we do not copy.** Light sources ignoring
  `primitiveUnits="objectBoundingBox"` (Chrome converts them, as we do),
  `feMorphology` with a zero or invalid radius eroding the edge (the spec
  passes the input through), `rgba()` with a percent alpha rejected (CSS
  Color 4 allows it), `<symbol transform>` ignored (SVG 2 allows it),
  nested markers not drawn, a negative `stroke-width` (undefined).
* **Not implemented.** XML entities (deliberately: no entity expansion),
  XML namespace prefixes (`xmlns-validation`), `plus-lighter` blending,
  intrinsic-size bounding boxes for images without width/height, and
  sub-pixel differences in `feTile`, `feConvolveMatrix` edge modes,
  pattern tiles, `stitchTiles` and a few markers and `<svg>` sizes.

## Invariants

* No `unsafe`, no dependencies, no I/O.
* No panics for any input bytes: enforced by lints, fuzzing and the
  `tests/` suites.
* All input-driven work is bounded by an option, a constant or a budget
  (see `AGENTS.md`).
* `VectorScene` output for valid documents is deterministic.
