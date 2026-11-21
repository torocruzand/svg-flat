//! Text layout: turns `<text>` content into positioned glyph outlines
//! through the host's [`GlyphOutliner`](super::GlyphOutliner).

use super::*;

impl Builder<'_, '_> {
    /// Lays out a `<text>` element into positioned outlines (paths in the
    /// text element's user space, each with the style of its run).
    ///
    /// Consecutive characters without individual positioning, rotation or
    /// spacing are shaped as one run (keeping kerning and ligatures); the
    /// others are shaped one character at a time.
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
        self.collect_text(id, style, vp, None, preserve, &mut layout, 0);
        if !preserve {
            while layout.chars.last().is_some_and(|c| c.ch == ' ') {
                layout.chars.pop();
            }
        }
        let TextCollect { runs, chars, .. } = layout;
        let shape = |text: &str, st: &Style| -> Option<(Path, f32)> {
            let req = TextRequest {
                text,
                font_family: &st.font_family,
                font_size: st.font_size,
                font_weight: st.font_weight,
                italic: st.italic,
            };
            let o = outliner.outline(&req)?;
            Some((o.path, if o.advance.is_finite() { o.advance } else { 0.0 }))
        };

        let mut out = Vec::new();
        let mut chunk: Vec<(Path, usize)> = Vec::new();
        let mut chunk_start = 0.0f32;
        let (mut pen_x, mut pen_y) = (0.0f32, 0.0f32);
        let flush = |chunk: &mut Vec<(Path, usize)>, width: f32, out: &mut Vec<(Path, Style)>| {
            let Some(&(_, first_run)) = chunk.first() else { return };
            let shift = match runs[first_run].style.anchor {
                Anchor::Start => 0.0,
                Anchor::Middle => -width / 2.0,
                Anchor::End => -width,
            };
            for (path, run) in chunk.drain(..) {
                out.push((
                    path.transform(&Transform::translate(shift, 0.0)),
                    runs[run].style.clone(),
                ));
            }
        };
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let run = &runs[c.run];
            if let Some(tp) = run.path {
                // All characters of this textPath run are placed along the path.
                let mut j = i;
                while j < chars.len() && chars[j].run == c.run {
                    j += 1;
                }
                flush(&mut chunk, pen_x - chunk_start, &mut out);
                if let Some((end_x, end_y)) = self.place_on_path(tp, &chars[i..j], run, vp, &shape, &mut out) {
                    pen_x = end_x;
                    pen_y = end_y;
                }
                chunk_start = pen_x;
                i = j;
                continue;
            }
            if c.x.is_some() || c.y.is_some() {
                flush(&mut chunk, pen_x - chunk_start, &mut out);
                pen_x = c.x.unwrap_or(pen_x);
                pen_y = c.y.unwrap_or(pen_y);
                chunk_start = pen_x;
            }
            pen_x += c.dx;
            pen_y += c.dy;
            let st = &run.style;
            let spaced = st.letter_spacing != 0.0 || st.word_spacing != 0.0;
            let mut j = i + 1;
            if c.rotate == 0.0 && !spaced {
                while j < chars.len() && chars[j].run == c.run && chars[j].is_plain() {
                    j += 1;
                }
            }
            let text: String = chars[i..j].iter().map(|c| c.ch).collect();
            if let Some((path, adv)) = shape(&text, st) {
                let mut t = Transform::translate(pen_x, pen_y);
                if c.rotate != 0.0 {
                    t = t * Transform::rotate(c.rotate);
                }
                chunk.push((path.transform(&t), c.run));
                let spaces = text.chars().filter(|ch| *ch == ' ').count() as f32;
                pen_x += adv + st.letter_spacing * (j - i) as f32 + st.word_spacing * spaces;
            }
            i = j;
        }
        flush(&mut chunk, pen_x - chunk_start, &mut out);
        out
    }

    /// Places a run of characters along a `<textPath>`. Returns the final
    /// pen position, or `None` if the path is missing.
    fn place_on_path(
        &self,
        text_path: NodeId,
        chars: &[TextChar],
        run: &TextRun,
        vp: Viewport,
        shape: &ShapeFn<'_>,
        out: &mut Vec<(Path, Style)>,
    ) -> Option<(f32, f32)> {
        let doc = self.doc;
        let geometry = match doc.attr(text_path, "path") {
            Some(d) => Path::from_svg(d),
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
        // Shape every character first (needed for text-anchor).
        let glyphs: Vec<(Option<(Path, f32)>, &TextChar)> =
            chars.iter().map(|c| (shape(&c.ch.to_string(), st), c)).collect();
        let width: f32 = glyphs
            .iter()
            .map(|(g, c)| {
                g.as_ref().map_or(0.0, |g| g.1) + st.letter_spacing + if c.ch == ' ' { st.word_spacing } else { 0.0 }
            })
            .sum();
        let mut along = start
            + match st.anchor {
                Anchor::Start => 0.0,
                Anchor::Middle => -width / 2.0,
                Anchor::End => -width,
            };
        let mut offset_y = 0.0f32;
        let mut last = None;
        for (g, c) in glyphs {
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
                    * Transform::translate(-adv / 2.0, offset_y);
                out.push((path.transform(&t), st.clone()));
                last = Some(t.apply(Point::new(adv, 0.0)));
            }
            along += adv + st.letter_spacing + if c.ch == ' ' { st.word_spacing } else { 0.0 };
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
            start: acc.chars.len(),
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
                    let i = acc.chars.len();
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
                }
            } else if matches!(doc.name(c), "tspan" | "textPath") {
                if doc.prop(c, "display") == Some("none") || !self.conditions_pass(c) {
                    continue;
                }
                let st = self.cascade(style, c, vp);
                let p = if doc.name(c) == "textPath" { Some(c) } else { path };
                let keep = preserve || doc.attr(c, "xml:space") == Some("preserve");
                self.collect_text(c, &st, vp, p, keep, acc, depth + 1);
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
type ShapeFn<'a> = dyn Fn(&str, &Style) -> Option<(Path, f32)> + 'a;

/// Maximum characters laid out per `<text>` element.
const MAX_TEXT_CHARS: usize = 1 << 20;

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

/// Positioning lists of one element, indexed from its first character.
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
        for poly in path.flatten(tolerance) {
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
            ((d - la) / seg).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dir = b - a;
        Some((a.lerp(b, k), dir.y.atan2(dir.x).to_degrees()))
    }
}
