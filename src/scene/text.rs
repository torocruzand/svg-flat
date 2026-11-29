//! Text layout: turns `<text>` content into positioned glyph outlines
//! through the host's [`GlyphOutliner`](super::GlyphOutliner).

use super::*;

impl Builder<'_, '_> {
    /// Lays out a `<text>` element into positioned outlines (paths in the
    /// text element's user space, each with the style of its run).
    ///
    /// Text is laid out in grapheme clusters (from the outliner), so a
    /// cluster's characters are never shaped or positioned apart.
    /// Consecutive clusters without individual positioning, rotation or
    /// spacing are shaped as one run (keeping kerning and ligatures); the
    /// others are shaped one cluster at a time.
    pub(super) fn text_paths(&self, id: NodeId, style: &Style, vp: Viewport) -> Vec<(Path, Style)> {
        let Some(outliner) = self.outliner else {
            return Vec::new();
        };
        // Leading whitespace is dropped (as if preceded by a space).
        let mut layout = TextCollect {
            prev_space: true,
            ..TextCollect::default()
        };
        let preserve = self.doc.attr(id, "xml:space") == Some("preserve");
        // The text element is the bidi paragraph: its direction is the
        // base direction, and only overrides need explicit controls.
        let root_controls = match style.unicode_bidi {
            UnicodeBidi::Override | UnicodeBidi::IsolateOverride | UnicodeBidi::Plaintext => {
                bidi_controls(style.unicode_bidi, style.rtl)
            }
            _ => (&[][..], &[][..]),
        };
        layout.controls.extend(root_controls.0.iter().map(|&c| (0, c)));
        self.collect_text(id, style, vp, None, preserve, &mut layout, 0);
        if !preserve {
            while layout.chars.last().is_some_and(|c| c.ch == ' ') {
                layout.chars.pop();
            }
        }
        layout.controls.extend(root_controls.1.iter().map(|&c| (usize::MAX, c)));
        let TextCollect {
            runs, chars, controls, ..
        } = layout;
        let text: String = chars.iter().map(|c| c.ch).collect();
        let levels = paragraph_levels(outliner, &text, chars.len(), &controls, style.rtl);
        let clusters = text_clusters(outliner, &text, &chars, &levels);
        let shape = |text: &str, st: &Style, rtl: bool, orientation: TextOrientation| {
            shape_run(outliner, text, st, rtl, orientation)
        };
        let ctx = LayoutCtx {
            runs: &runs,
            chars: &chars,
            text: &text,
            shape: &shape,
            rtl: style.rtl,
            vertical: style.vertical,
        };

        let mut out = TextOut::default();
        let (mut pen_x, mut pen_y) = (0.0f32, 0.0f32);
        let mut k = 0;
        while let Some(cluster) = clusters.get(k) {
            let first = ctx.first(cluster);
            let run = &runs[first.run];
            let same_run = |c: &Cluster| ctx.first(c).run == first.run;
            if let Some(tp) = run.path {
                // All clusters of this textPath run are placed along the path.
                let m = k + clusters[k..].iter().take_while(|c| same_run(c)).count();
                if let Some((end_x, end_y)) = self.place_on_path(tp, &ctx, &clusters[k..m], run, vp, &mut out) {
                    pen_x = end_x;
                    pen_y = end_y;
                }
                k = m;
                continue;
            }
            // A text chunk runs up to the next absolutely positioned cluster.
            let m = k
                + 1
                + clusters[k + 1..]
                    .iter()
                    .take_while(|c| {
                        let f = ctx.first(c);
                        f.x.is_none() && f.y.is_none() && runs[f.run].path.is_none()
                    })
                    .count();
            pen_x = first.x.unwrap_or(pen_x);
            pen_y = first.y.unwrap_or(pen_y);
            (pen_x, pen_y) = ctx.layout_chunk(&clusters[k..m], (pen_x, pen_y), &mut out);
            k = m;
        }
        // Underlines and overlines go below the glyphs, line-through above.
        let TextOut { glyphs, lines, .. } = out;
        let (through, below): (Vec<_>, Vec<_>) = lines.into_iter().partition(|l| l.line == LINE_THROUGH);
        below
            .into_iter()
            .map(|l| (l.path, l.style))
            .chain(glyphs)
            .chain(through.into_iter().map(|l| (l.path, l.style)))
            .collect()
    }

    /// Places a run of clusters along a `<textPath>`. Returns the final pen
    /// position, or `None` if the path is missing.
    fn place_on_path(
        &self,
        text_path: NodeId,
        ctx: &LayoutCtx<'_>,
        clusters: &[Cluster],
        run: &TextRun,
        vp: Viewport,
        out: &mut TextOut,
    ) -> Option<(f32, f32)> {
        let doc = self.doc;
        let geometry = match doc.attr(text_path, "path") {
            Some(d) => Path::parse_lenient(d),
            None => {
                let target = doc.href(text_path).and_then(|h| doc.resolve_fragment(h))?;
                let p = self.shape_path(target, vp, run.style.font_size)?;
                p.transform(&self.transform_attr(target))
            }
        };
        let measure = PathMeasure::new(&geometry, 0.1);
        let total = measure.length();
        if total.is_nan() || total <= 0.0 {
            return None;
        }
        let st = &run.style;
        let start = doc
            .attr(text_path, "startOffset")
            .and_then(Length::parse)
            .map_or(0.0, |l| l.resolve(st.font_size, total));
        // Shape every cluster first (needed for text-anchor), in visual order.
        let mut visual = clusters.to_vec();
        reorder_by_levels(&mut visual, |c| c.level);
        let glyphs: Vec<_> = visual
            .iter()
            .map(|c| {
                let first = ctx.first(c);
                let separator = if is_word_separator(first.ch) {
                    st.word_spacing
                } else {
                    0.0
                };
                let glyph = (ctx.shape)(
                    ctx.cluster_text(c, c),
                    st,
                    c.level % 2 == 1,
                    TextOrientation::Horizontal,
                );
                (glyph, first, st.letter_spacing + separator)
            })
            .collect();
        let width: f32 = glyphs.iter().map(|(g, _, s)| g.as_ref().map_or(0.0, |g| g.1) + s).sum();
        let mut along = start + anchor_shift(st.anchor, ctx.rtl, width);
        out.index.clear();
        let mut offset_y = 0.0f32;
        let mut last = None;
        for (g, c, spacing) in glyphs {
            along += c.dx;
            offset_y += c.dy;
            let Some((path, adv)) = g else { continue };
            let mid = along + adv / 2.0;
            if mid >= 0.0
                && mid <= total
                && let Some((p, angle)) = measure.point_at(mid)
            {
                let t = Transform::translate(p.x, p.y)
                    * Transform::rotate(angle + c.rotate)
                    * Transform::translate(-adv / 2.0, offset_y - st.baseline_shift);
                out.glyphs.push((path.transform(&t), st.clone()));
                out.decorate(st, t, adv + spacing, false);
                last = Some(t.apply(Point::new(adv, 0.0)));
            }
            along += adv + spacing;
        }
        last.map(|p| (p.x, p.y))
    }

    /// Walks text content, collapsing whitespace and assigning per-character
    /// positioning from `x`/`y`/`dx`/`dy`/`rotate` lists.
    #[expect(clippy::too_many_arguments, reason = "recursive walk state")]
    fn collect_text(
        &self,
        id: NodeId,
        style: &Style,
        vp: Viewport,
        path: Option<NodeId>,
        preserve: bool,
        acc: &mut TextCollect,
        depth: usize,
    ) {
        if depth > 32 || acc.chars.len() >= MAX_TEXT_CHARS {
            return;
        }
        let doc = self.doc;
        let list = |name: &str, reference: f32| -> Vec<f32> {
            doc.attr(id, name).map_or(Vec::new(), |v| {
                v.split(|c: char| c == ',' || c.is_ascii_whitespace())
                    .filter(|t| !t.is_empty())
                    .take(MAX_TEXT_CHARS)
                    .map_while(|t| Length::parse(t).map(|l| l.resolve(style.font_size, reference)))
                    .filter(|v| v.is_finite())
                    .collect()
            })
        };
        let ctx = PositionLists {
            start: acc.units,
            x: list("x", vp.w),
            y: list("y", vp.h),
            dx: list("dx", vp.w),
            dy: list("dy", vp.h),
            rotate: doc.attr(id, "rotate").map_or(Vec::new(), |v| {
                v.split(|c: char| c == ',' || c.is_ascii_whitespace())
                    .filter(|t| !t.is_empty())
                    .take(MAX_TEXT_CHARS)
                    .map_while(parse_single_number)
                    .filter(|v| v.is_finite())
                    .collect()
            }),
        };
        let pushed =
            !(ctx.x.is_empty() && ctx.y.is_empty() && ctx.dx.is_empty() && ctx.dy.is_empty() && ctx.rotate.is_empty());
        if pushed {
            acc.lists.push(ctx);
        }
        for &c in doc.children(id) {
            if let Some(text) = doc.text(c) {
                let run = acc.runs.len();
                acc.runs.push(TextRun {
                    style: style.clone(),
                    path,
                });
                for ch in text.chars() {
                    if acc.chars.len() >= MAX_TEXT_CHARS {
                        break;
                    }
                    let ch = if matches!(ch, '\n' | '\r' | '\t') { ' ' } else { ch };
                    if ch == ' ' && !preserve {
                        if acc.prev_space {
                            continue;
                        }
                        acc.prev_space = true;
                    } else {
                        acc.prev_space = false;
                    }
                    // Lists index addressable characters in UTF-16 code units (SVG 2).
                    let i = acc.units;
                    let pick = |f: fn(&PositionLists) -> &Vec<f32>| {
                        acc.lists.iter().rev().find_map(|l| f(l).get(i - l.start).copied())
                    };
                    let rotate = acc
                        .lists
                        .iter()
                        .rev()
                        .find_map(|l| {
                            l.rotate
                                .get((i - l.start).min(l.rotate.len().saturating_sub(1)))
                                .copied()
                        })
                        .unwrap_or(0.0);
                    acc.chars.push(TextChar {
                        ch,
                        run,
                        x: pick(|l| &l.x),
                        y: pick(|l| &l.y),
                        dx: pick(|l| &l.dx).unwrap_or(0.0),
                        dy: pick(|l| &l.dy).unwrap_or(0.0),
                        rotate,
                    });
                    acc.units = acc.units.saturating_add(ch.len_utf16());
                }
            } else if matches!(doc.name(c), "tspan" | "textPath") {
                if doc.prop(c, "display") == Some("none") || !self.conditions_pass(c) {
                    continue;
                }
                let st = self.cascade(style, c, vp);
                let p = if doc.name(c) == "textPath" { Some(c) } else { path };
                let keep = preserve || doc.attr(c, "xml:space") == Some("preserve");
                // Embeddings and isolates become explicit controls in the
                // paragraph given to the host's bidi algorithm.
                let (open, close) = bidi_controls(st.unicode_bidi, st.rtl);
                let bidi = !open.is_empty() && acc.controls.len() + open.len() + close.len() <= MAX_BIDI_CONTROLS;
                if bidi {
                    let at = acc.chars.len();
                    acc.controls.extend(open.iter().map(|&ch| (at, ch)));
                }
                self.collect_text(c, &st, vp, p, keep, acc, depth + 1);
                if bidi {
                    let at = acc.chars.len();
                    acc.controls.extend(close.iter().map(|&ch| (at, ch)));
                }
            }
        }
        if pushed {
            acc.lists.pop();
        }
    }

    // Kept out of line so its locals don't enlarge the
    // `enter_node` frame (nested walks for paint servers, markers and masks).
    #[inline(never)]
    pub(super) fn render_text(&mut self, id: NodeId, style: &Style, t: Transform, vp: Viewport, paint_opacity: f32) {
        for (path, st) in self.text_paths(id, style, vp) {
            self.emit_path(&Arc::new(path), &st, t, vp, paint_opacity);
        }
    }
}

/// Shapes a string with a style into (outline, advance).
/// The flag asks for right-to-left shaping.
type ShapeFn<'a> = dyn Fn(&str, &Style, bool, TextOrientation) -> Option<(Path, f32)> + 'a;

/// Asks the host to outline one run; a non-finite advance counts as zero.
fn shape_run(
    outliner: &dyn GlyphOutliner,
    text: &str,
    st: &Style,
    rtl: bool,
    orientation: TextOrientation,
) -> Option<(Path, f32)> {
    let req = TextRequest {
        text,
        font_family: &st.font_family,
        font_size: st.font_size,
        font_weight: st.font_weight,
        italic: st.italic,
        rtl,
        orientation,
    };
    let o = outliner.outline(&req)?;
    Some((o.path, if o.advance.is_finite() { o.advance } else { 0.0 }))
}

/// Lays out a [`TextRequest`] as one `<text>` element holding its text,
/// with its font, direction and orientation and `anchor`, at the origin
/// (see [`TextRequest::layout`]). Returns the outline of each shaped run
/// in painting order and the laid-out advance.
pub(super) fn layout_request(
    outliner: &dyn GlyphOutliner,
    req: &TextRequest<'_>,
    anchor: TextAnchor,
) -> Result<(Vec<Path>, f32), SvgError> {
    if !(req.font_size.is_finite() && req.font_size > 0.0) {
        return Ok((Vec::new(), 0.0));
    }
    // Whitespace as in `<text>` without `xml:space="preserve"`.
    let mut text = String::new();
    let mut chars: Vec<TextChar> = Vec::new();
    let mut prev_space = true;
    for ch in req.text.chars() {
        let ch = if matches!(ch, '\n' | '\r' | '\t') { ' ' } else { ch };
        if ch == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if chars.len() >= MAX_TEXT_CHARS {
            return Err(SvgError::TextTooLong { limit: MAX_TEXT_CHARS });
        }
        text.push(ch);
        chars.push(TextChar {
            ch,
            run: 0,
            x: None,
            y: None,
            dx: 0.0,
            dy: 0.0,
            rotate: 0.0,
        });
    }
    while chars.last().is_some_and(|c| c.ch == ' ') {
        chars.pop();
        text.pop();
    }
    let mut style = Style::initial(Color::BLACK);
    style.font_family = Arc::from(req.font_family);
    style.font_size = req.font_size;
    style.font_weight = req.font_weight.clamp(100, 900);
    style.italic = req.italic;
    style.rtl = req.rtl;
    style.anchor = match anchor {
        TextAnchor::Start => Anchor::Start,
        TextAnchor::Middle => Anchor::Middle,
        TextAnchor::End => Anchor::End,
    };
    (style.vertical, style.orientation) = match req.orientation {
        TextOrientation::Horizontal => (false, style.orientation),
        TextOrientation::Mixed => (true, GlyphOrientation::Mixed),
        TextOrientation::Upright => (true, GlyphOrientation::Upright),
    };
    let levels = paragraph_levels(outliner, &text, chars.len(), &[], req.rtl);
    let clusters = text_clusters(outliner, &text, &chars, &levels);
    let runs = [TextRun {
        style: style.clone(),
        path: None,
    }];
    let shape = |text: &str, st: &Style, rtl: bool, orientation: TextOrientation| {
        shape_run(outliner, text, st, rtl, orientation)
    };
    let ctx = LayoutCtx {
        runs: &runs,
        chars: &chars,
        text: &text,
        shape: &shape,
        rtl: req.rtl,
        vertical: style.vertical,
    };
    let mut out = TextOut::default();
    let (x, y) = ctx.layout_chunk(&clusters, (0.0, 0.0), &mut out);
    let advance = if style.vertical { y } else { x };
    Ok((out.glyphs.into_iter().map(|(p, _)| p).collect(), advance))
}

/// A run of characters sharing a style (one text node).
struct TextRun {
    style: Style,
    /// The `<textPath>` the run is placed along, if any.
    path: Option<NodeId>,
}

/// One character with its positioning attributes.
#[derive(Clone, Copy, Debug)]
struct TextChar {
    ch: char,
    run: usize,
    x: Option<f32>,
    y: Option<f32>,
    dx: f32,
    dy: f32,
    rotate: f32,
}

impl TextChar {
    /// No individual positioning or rotation: may be shaped with neighbours.
    fn is_plain(&self) -> bool {
        self.x.is_none() && self.y.is_none() && self.dx == 0.0 && self.dy == 0.0 && self.rotate == 0.0
    }
}

/// Positioning lists of one element, indexed in UTF-16 code units from its
/// first character.
struct PositionLists {
    start: usize,
    x: Vec<f32>,
    y: Vec<f32>,
    dx: Vec<f32>,
    dy: Vec<f32>,
    rotate: Vec<f32>,
}

#[derive(Default)]
struct TextCollect {
    runs: Vec<TextRun>,
    chars: Vec<TextChar>,
    lists: Vec<PositionLists>,
    prev_space: bool,
    /// UTF-16 code units collected so far (positioning list index).
    units: usize,
    /// Bidi controls to insert before the character at each index.
    controls: Vec<(usize, char)>,
}

/// Arc-length parameterisation of a flattened path (for `<textPath>`).
struct PathMeasure {
    /// Polyline points with cumulative length; subpath jumps add no length.
    points: Vec<(Point, f32)>,
}

impl PathMeasure {
    fn new(path: &Path, tolerance: f32) -> PathMeasure {
        let mut points: Vec<(Point, f32)> = Vec::new();
        let mut total = 0.0f32;
        // Same bound as a stroke of the path: an oversized path measures as
        // empty (no text on it) instead of being flattened completely.
        let polys = path
            .flatten_culled_limited(tolerance, None, 2 * crate::stroke::DEFAULT_MAX_STROKE_POINTS)
            .unwrap_or_default();
        for poly in polys {
            let mut prev: Option<Point> = None;
            let mut pts = poly.points.clone();
            if poly.closed
                && let Some(&first) = pts.first()
            {
                pts.push(first);
            }
            for p in pts {
                if let Some(q) = prev {
                    let d = q.distance(p);
                    if d.is_finite() {
                        total += d;
                    }
                }
                points.push((p, total));
                prev = Some(p);
            }
        }
        PathMeasure { points }
    }

    fn length(&self) -> f32 {
        self.points.last().map_or(0.0, |p| p.1)
    }

    /// Point and tangent angle (degrees) at arc length `d`.
    fn point_at(&self, d: f32) -> Option<(Point, f32)> {
        let i = self.points.partition_point(|p| p.1 < d).max(1);
        let (a, la) = *self.points.get(i - 1)?;
        let (b, lb) = *self.points.get(i).or(self.points.last())?;
        let seg = lb - la;
        let k = if seg > 0.0 {
            ((d - la) / seg).clamp_safe(0.0, 1.0)
        } else {
            0.0
        };
        let dir = b - a;
        Some((a.lerp(b, k), dir.y.atan2(dir.x).to_degrees()))
    }
}

/// Characters CSS Text 3 treats as word separators for `word-spacing`.
fn is_word_separator(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\u{a0}' | '\u{1361}' | '\u{10100}' | '\u{10101}' | '\u{1039f}' | '\u{1091f}'
    )
}

/// A grapheme cluster: half-open char and byte ranges into the laid-out
/// text. Its first character carries its positioning.
#[derive(Clone, Copy, Debug)]
struct Cluster {
    chars: (usize, usize),
    bytes: (usize, usize),
    /// Bidi embedding level of the first character.
    level: u8,
}

/// Splits the laid-out text into grapheme clusters at the outliner's
/// boundaries and wherever the run (style) changes. The boundaries are
/// untrusted: only the first `text.len() + 2` are read, and those out of
/// range, inside a `char`, duplicated or unsorted are sorted out, so a
/// hostile host costs O(n log n) at most.
fn text_clusters(outliner: &dyn GlyphOutliner, text: &str, chars: &[TextChar], levels: &[u8]) -> Vec<Cluster> {
    let mut bounds: Vec<usize> = outliner
        .grapheme_boundaries(text)
        .into_iter()
        .take(text.len().saturating_add(2))
        .filter(|&b| b > 0 && b < text.len() && text.is_char_boundary(b))
        .collect();
    bounds.sort_unstable();
    bounds.dedup();
    let mut bounds = bounds.into_iter().peekable();
    let mut out: Vec<Cluster> = Vec::new();
    let mut prev_run = None;
    for (i, ((off, ch), c)) in text.char_indices().zip(chars).enumerate() {
        while bounds.next_if(|&b| b < off).is_some() {}
        let at_bound = bounds.next_if_eq(&off).is_some();
        let end = off + ch.len_utf8();
        match out.last_mut() {
            Some(last) if !at_bound && prev_run == Some(c.run) => {
                last.chars.1 = i + 1;
                last.bytes.1 = end;
            }
            _ => out.push(Cluster {
                chars: (i, i + 1),
                bytes: (off, end),
                level: levels.get(i).copied().unwrap_or(0),
            }),
        }
        prev_run = Some(c.run);
    }
    out
}

/// Shared state for laying out the clusters of one `<text>` element.
struct LayoutCtx<'a> {
    runs: &'a [TextRun],
    chars: &'a [TextChar],
    text: &'a str,
    shape: &'a ShapeFn<'a>,
    /// Base direction of the paragraph (the `<text>` element's).
    rtl: bool,
    /// Vertical writing mode: the inline axis is +y.
    vertical: bool,
}

impl LayoutCtx<'_> {
    /// The cluster's first character, which carries its positioning (SVG 2
    /// ignores the values given to the rest of a typographic character).
    fn first(&self, c: &Cluster) -> TextChar {
        self.chars[c.chars.0]
    }

    /// The text from the start of `a` to the end of `b`.
    fn cluster_text(&self, a: &Cluster, b: &Cluster) -> &str {
        self.text.get(a.bytes.0..b.bytes.1).unwrap_or("")
    }

    /// Lays out one text chunk (clusters up to the next absolute position)
    /// from `pen`, applies its `text-anchor` and returns the end pen.
    ///
    /// Clusters are grouped into shaping runs in logical order (one style,
    /// one bidi level, no individual positioning or spacing), then the runs
    /// are reordered visually (UAX #9 rule L2). A run has a single level,
    /// so it stays contiguous and is handed to the shaper whole, in logical
    /// order, with its direction.
    fn layout_chunk(&self, clusters: &[Cluster], pen: (f32, f32), out: &mut TextOut) -> (f32, f32) {
        let Some(head) = clusters.first() else { return pen };
        let anchor = self.runs[self.first(head).run].style.anchor;
        let mut groups: Vec<(usize, usize, u8)> = Vec::new();
        let mut k = 0;
        while let Some(c) = clusters.get(k) {
            let first = self.first(c);
            let st = &self.runs[first.run].style;
            let spaced = st.letter_spacing != 0.0 || st.word_spacing != 0.0;
            let mut m = k + 1;
            if first.rotate == 0.0 && !spaced {
                m += clusters[m..]
                    .iter()
                    .take_while(|n| {
                        let f = self.first(n);
                        f.run == first.run && n.level == c.level && f.is_plain()
                    })
                    .count();
            }
            groups.push((k, m, c.level));
            k = m;
        }
        reorder_by_levels(&mut groups, |g| g.2);
        let (mut x, mut y) = pen;
        let mark = (out.glyphs.len(), out.lines.len());
        out.index.clear();
        for (k, m, level) in groups {
            let group = &clusters[k..m];
            let (Some(c), Some(last)) = (group.first(), group.last()) else {
                continue;
            };
            let first = self.first(c);
            let st = &self.runs[first.run].style;
            x += first.dx;
            y += first.dy;
            let (orientation, sideways) = match (self.vertical, st.orientation) {
                (false, _) => (TextOrientation::Horizontal, false),
                (true, GlyphOrientation::Sideways) => (TextOrientation::Horizontal, true),
                (true, GlyphOrientation::Upright) => (TextOrientation::Upright, false),
                (true, GlyphOrientation::Mixed) => (TextOrientation::Mixed, false),
            };
            if let Some((path, adv)) = (self.shape)(self.cluster_text(c, last), st, level % 2 == 1, orientation) {
                // A positive baseline shift moves toward the over side: up
                // in horizontal text, right in vertical text.
                let mut t = if self.vertical {
                    Transform::translate(x + st.baseline_shift, y)
                } else {
                    Transform::translate(x, y - st.baseline_shift)
                };
                if sideways {
                    // Turn the horizontal run clockwise and centre it on the
                    // vertical line (the central baseline).
                    t = t * Transform::rotate(90.0) * Transform::translate(0.0, VERTICAL_CENTRAL * st.font_size);
                }
                if first.rotate != 0.0 {
                    t = t * Transform::rotate(first.rotate);
                }
                out.glyphs.push((path.transform(&t), st.clone()));
                let separators = group.iter().filter(|g| is_word_separator(self.first(g).ch)).count();
                let step = adv + st.letter_spacing * group.len() as f32 + st.word_spacing * separators as f32;
                out.decorate(st, t, step, self.vertical && !sideways);
                if self.vertical {
                    y += step;
                } else {
                    x += step;
                }
            }
        }
        let (width, axis) = if self.vertical {
            (y - pen.1, (0.0, 1.0))
        } else {
            (x - pen.0, (1.0, 0.0))
        };
        let shift = anchor_shift(anchor, self.rtl, width);
        if shift != 0.0 {
            let t = Transform::translate(shift * axis.0, shift * axis.1);
            for (path, _) in &mut out.glyphs[mark.0..] {
                *path = path.transform(&t);
            }
            for line in &mut out.lines[mark.1..] {
                line.path = line.path.transform(&t);
            }
        }
        (x, y)
    }
}

/// Shift that applies `text-anchor` to a chunk `width` wide laid out
/// rightward from its start; in right-to-left text the start is the
/// right end.
fn anchor_shift(anchor: Anchor, rtl: bool, width: f32) -> f32 {
    match (anchor, rtl) {
        (Anchor::Start, false) | (Anchor::End, true) => 0.0,
        (Anchor::Middle, _) => -width / 2.0,
        (Anchor::End, false) | (Anchor::Start, true) => -width,
    }
}

/// Laid-out text: glyph outlines and decoration lines.
#[derive(Default)]
struct TextOut {
    glyphs: Vec<(Path, Style)>,
    /// One path per (chunk, declaring element, line kind), so a line is
    /// one shape across the runs it spans.
    lines: Vec<DecorationLine>,
    /// Positions in `lines` for the current chunk.
    index: HashMap<(NodeId, u8), usize>,
    /// Decoration rectangles so far, capped by [`MAX_DECORATION_RECTS`].
    rects: usize,
}

/// Decoration rectangles per `<text>` element (one per line, run and
/// declaring element). Nested decorated tspans multiply them, so the rest
/// are dropped past this bound.
const MAX_DECORATION_RECTS: usize = 1 << 16;

struct DecorationLine {
    line: u8,
    path: Path,
    style: Style,
}

/// Decoration line thickness and centre offsets from the alphabetic
/// baseline (y down) in em. svg-flat has no font metrics, so these are
/// typical values; vertical runs put underlines left of the line and
/// overlines right of it, at half an em.
const DECORATION_THICKNESS: f32 = 1.0 / 16.0;
const UNDERLINE_OFFSET: f32 = 2.0 / 16.0;
const OVERLINE_OFFSET: f32 = -14.0 / 16.0;
const LINE_THROUGH_OFFSET: f32 = -5.0 / 16.0;

impl TextOut {
    /// Adds the decoration lines of `st` for a run placed with `frame`
    /// (glyph space to user space) that occupies `length` along its inline
    /// axis: +x, or +y for upright vertical runs.
    fn decorate(&mut self, st: &Style, frame: Transform, length: f32, upright: bool) {
        for d in st.decorations.iter() {
            let fs = d.style.font_size;
            let half = fs * DECORATION_THICKNESS / 2.0;
            // The declaring element's baseline, relative to this run's.
            let shift = d.style.baseline_shift - st.baseline_shift;
            for (bit, offset, side) in [
                (UNDERLINE, UNDERLINE_OFFSET, -0.5),
                (OVERLINE, OVERLINE_OFFSET, 0.5),
                (LINE_THROUGH, LINE_THROUGH_OFFSET, 0.0),
            ] {
                if d.lines & bit == 0 || self.rects >= MAX_DECORATION_RECTS {
                    continue;
                }
                self.rects += 1;
                let rect = if upright {
                    let c = side * fs + shift;
                    Path::rect(c - half, 0.0, 2.0 * half, length, 0.0, 0.0)
                } else {
                    let c = offset * fs - shift;
                    Path::rect(0.0, c - half, length, 2.0 * half, 0.0, 0.0)
                };
                let path = rect.transform(&frame);
                if let Some(&i) = self.index.get(&(d.node, bit))
                    && let Some(line) = self.lines.get_mut(i)
                {
                    line.path.extend(&path);
                } else {
                    self.index.insert((d.node, bit), self.lines.len());
                    self.lines.push(DecorationLine {
                        line: bit,
                        path,
                        style: d.style.clone(),
                    });
                }
            }
        }
    }
}

/// Distance from the alphabetic to the central baseline, in em: sideways
/// runs in vertical text are shifted by it to centre on the line.
const VERTICAL_CENTRAL: f32 = 0.35;

/// Highest bidi embedding level (UAX #9 `max_depth` + 1); host levels
/// above it are clamped.
const MAX_BIDI_LEVEL: u8 = 125;

/// Bidi controls per `<text>` element; `unicode-bidi` on further elements
/// is ignored (each element adds at most four).
const MAX_BIDI_CONTROLS: usize = 1 << 16;

/// The controls that open and close an element's `unicode-bidi` scope.
fn bidi_controls(bidi: UnicodeBidi, rtl: bool) -> (&'static [char], &'static [char]) {
    const PDF: char = '\u{202c}';
    const PDI: char = '\u{2069}';
    match (bidi, rtl) {
        (UnicodeBidi::Normal, _) => (&[], &[]),
        (UnicodeBidi::Embed, false) => (&['\u{202a}'], &[PDF]),
        (UnicodeBidi::Embed, true) => (&['\u{202b}'], &[PDF]),
        (UnicodeBidi::Override, false) => (&['\u{202d}'], &[PDF]),
        (UnicodeBidi::Override, true) => (&['\u{202e}'], &[PDF]),
        (UnicodeBidi::Isolate, false) => (&['\u{2066}'], &[PDI]),
        (UnicodeBidi::Isolate, true) => (&['\u{2067}'], &[PDI]),
        (UnicodeBidi::IsolateOverride, false) => (&['\u{2066}', '\u{202d}'], &[PDF, PDI]),
        (UnicodeBidi::IsolateOverride, true) => (&['\u{2067}', '\u{202e}'], &[PDF, PDI]),
        (UnicodeBidi::Plaintext, _) => (&['\u{2068}'], &[PDI]),
    }
}

/// Asks the host for the paragraph's embedding levels, one per character
/// of `text` (`n` characters). `controls` are inserted before the
/// character at their index (past the end: at the end) and their levels
/// dropped. An answer of the wrong length is ignored (all left-to-right),
/// and levels are clamped to [`MAX_BIDI_LEVEL`].
fn paragraph_levels(
    outliner: &dyn GlyphOutliner,
    text: &str,
    n: usize,
    controls: &[(usize, char)],
    rtl: bool,
) -> Vec<u8> {
    let mut paragraph = String::with_capacity(text.len() + controls.len() * 3);
    let mut is_control = Vec::with_capacity(n + controls.len());
    let mut pending = controls.iter().peekable();
    for (i, ch) in text.chars().enumerate() {
        while let Some(&(_, c)) = pending.next_if(|(at, _)| *at <= i) {
            paragraph.push(c);
            is_control.push(true);
        }
        paragraph.push(ch);
        is_control.push(false);
    }
    for &(_, c) in pending {
        paragraph.push(c);
        is_control.push(true);
    }
    let levels = outliner.bidi_levels(&paragraph, rtl);
    if levels.len() != is_control.len() {
        return vec![0; n];
    }
    levels
        .iter()
        .zip(&is_control)
        .filter(|(_, control)| !**control)
        .map(|(&level, _)| level.min(MAX_BIDI_LEVEL))
        .collect()
}

/// Reorders `items` from logical to visual order by their levels (UAX #9
/// rule L2): from the highest level down to the lowest odd level, reverse
/// every maximal sequence at that level or higher. At most
/// [`MAX_BIDI_LEVEL`] linear passes.
fn reorder_by_levels<T>(items: &mut [T], level: impl Fn(&T) -> u8) {
    let (Some(max), Some(min)) = (items.iter().map(&level).max(), items.iter().map(&level).min()) else {
        return;
    };
    for k in ((min | 1)..=max).rev() {
        let mut i = 0;
        while i < items.len() {
            let run = items[i..].iter().take_while(|t| level(t) >= k).count();
            if run > 0 {
                items[i..i + run].reverse();
                i += run;
            } else {
                i += 1;
            }
        }
    }
}
