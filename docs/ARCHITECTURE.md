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
8. **Clip masks.** Each shape is scanned over its own device bounds, and
   skipped when the rows it touches are already fully covered; coverage
   within 1/4096 of full snaps to 1 so fractional edges saturate.

## Invariants

* No `unsafe`, no dependencies, no I/O.
* No panics for any input bytes: enforced by lints, fuzzing and the
  `tests/` suites.
* All input-driven work is bounded by an option, a constant or a budget
  (see `AGENTS.md`).
* `VectorScene` output for valid documents is deterministic.
