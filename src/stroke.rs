//! Stroke expansion: dashing, joins and caps.
//!
//! Strokes are expanded into a set of positively oriented polygons whose
//! union (under the non-zero fill rule) is the stroke outline. Every
//! segment contributes a quad, every join and cap a small polygon; because
//! all polygons share the same orientation, overlaps never cancel out.

use crate::geometry::{Point, Polyline, signed_area};
use crate::num::ClampSafe as _;
use crate::path::Path;
use std::sync::Arc;

/// Shape used at the ends of open subpaths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum LineCap {
    /// Flat end exactly at the endpoint.
    #[default]
    Butt,
    /// Semicircular end.
    Round,
    /// Square end extending half the stroke width beyond the endpoint.
    Square,
}

/// Shape used where two segments meet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum LineJoin {
    /// Sharp corner, falling back to bevel beyond the miter limit.
    #[default]
    Miter,
    /// Rounded corner.
    Round,
    /// Cut-off corner.
    Bevel,
}

/// Stroke parameters (in user units).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct StrokeStyle {
    /// Stroke width.
    pub width: f32,
    /// Cap style.
    pub cap: LineCap,
    /// Join style.
    pub join: LineJoin,
    /// Miter limit (ratio of miter length to stroke width, ≥ 1).
    pub miter_limit: f32,
    /// Dash pattern (empty = solid). Already normalised to an even count.
    pub dash_array: Arc<[f32]>,
    /// Dash offset.
    pub dash_offset: f32,
}

impl StrokeStyle {
    /// A solid stroke of `width` with default caps, joins and miter limit.
    #[must_use]
    pub fn new(width: f32) -> Self {
        StrokeStyle {
            width,
            ..StrokeStyle::default()
        }
    }
}

setters!(StrokeStyle {
    width: f32,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    dash_array: Arc<[f32]>,
    dash_offset: f32,
});

impl Default for StrokeStyle {
    fn default() -> Self {
        StrokeStyle {
            width: 1.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
            dash_array: Arc::from([]),
            dash_offset: 0.0,
        }
    }
}

/// Upper bound on dash segments generated for a single path (DoS guard).
const MAX_DASHES: usize = 1 << 20;

/// Splits polylines into dashes.
///
/// Returns the input unchanged when the pattern is empty, contains negative
/// values, or sums to zero. Odd-length patterns are repeated to make them even.
pub(crate) fn dash_polylines(polys: &[Polyline], dash_array: &[f32], dash_offset: f32) -> Vec<Polyline> {
    if dash_array.is_empty() || dash_array.iter().any(|d| !d.is_finite() || *d < 0.0) {
        return polys.to_vec();
    }
    let mut pattern: Vec<f32> = dash_array.to_vec();
    if pattern.len() % 2 == 1 {
        pattern.extend_from_slice(dash_array);
    }
    let total: f32 = pattern.iter().sum();
    if total <= 1e-6 || !total.is_finite() {
        return polys.to_vec();
    }
    let total_len: f32 = polys
        .iter()
        .map(|p| {
            let mut l: f32 = p.points.windows(2).map(|w| w[0].distance(w[1])).sum();
            if p.closed && p.points.len() > 1 {
                l += p.points[p.points.len() - 1].distance(p.points[0]);
            }
            l
        })
        .sum();
    if total_len / total * pattern.len() as f32 > MAX_DASHES as f32 {
        return polys.to_vec();
    }

    let mut out = Vec::new();
    for poly in polys {
        let mut pts = poly.points.clone();
        if poly.closed && pts.len() > 1 {
            pts.push(pts[0]);
        }
        if pts.len() < 2 {
            continue;
        }
        // Initial dash state from the offset.
        let mut idx = 0usize;
        let mut pos = dash_offset.rem_euclid(total);
        let mut guard = 0;
        while pos >= pattern[idx] && guard < pattern.len() * 2 {
            pos -= pattern[idx];
            idx = (idx + 1) % pattern.len();
            guard += 1;
        }
        let mut remaining = pattern[idx] - pos;
        let mut on = idx.is_multiple_of(2);
        let first_out = out.len();
        let started_on = on;
        let mut current: Vec<Point> = if on { vec![pts[0]] } else { Vec::new() };

        for w in pts.windows(2) {
            let (a, b) = (w[0], w[1]);
            let seg_len = a.distance(b);
            let mut t0 = 0.0f32;
            let mut seg_rem = seg_len;
            while seg_rem > 0.0 {
                if remaining >= seg_rem {
                    remaining -= seg_rem;
                    if on {
                        current.push(b);
                    }
                    seg_rem = 0.0;
                } else {
                    t0 += remaining;
                    seg_rem -= remaining;
                    let p = a.lerp(b, if seg_len > 0.0 { t0 / seg_len } else { 1.0 });
                    if on {
                        current.push(p);
                        out.push(Polyline {
                            points: core::mem::take(&mut current),
                            closed: false,
                        });
                    } else {
                        current = vec![p];
                    }
                    on = !on;
                    idx = (idx + 1) % pattern.len();
                    remaining = pattern[idx];
                    if out.len() > MAX_DASHES {
                        return out;
                    }
                }
            }
        }
        if on && !current.is_empty() {
            // Merge the trailing dash with the leading one on closed paths.
            if poly.closed && started_on && out.len() > first_out {
                let first = out.remove(first_out);
                current.extend_from_slice(&first.points[1..]);
            }
            out.push(Polyline {
                points: current,
                closed: false,
            });
        }
    }
    out
}

fn dedupe(points: &[Point]) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::with_capacity(points.len());
    for &p in points {
        if !p.is_finite() {
            continue;
        }
        if out.last().is_none_or(|l: &Point| l.distance(p) > 1e-5) {
            out.push(p);
        }
    }
    out
}

/// A reasonable outline point budget for [`stroke_polylines`] and
/// [`stroke_to_path`] (16M points ≈ 128 MiB).
pub const DEFAULT_MAX_STROKE_POINTS: usize = 1 << 24;

/// Maximum number of segments used for a full circle (caps) or a 180° arc
/// (round joins). Bounds per-vertex work regardless of stroke width.
const MAX_CIRCLE_SEGMENTS: usize = 256;

/// Collects positively oriented outline polygons under a point budget.
struct Sink {
    out: Vec<Vec<Point>>,
    points: usize,
    max_points: usize,
}

impl Sink {
    /// Adds a polygon; returns `false` once the budget is exhausted.
    fn push(&mut self, mut poly: Vec<Point>) -> bool {
        let area = signed_area(&poly);
        if !area.is_finite() || area.abs() < 1e-12 {
            return true;
        }
        self.points += poly.len();
        if self.points > self.max_points {
            return false;
        }
        if area < 0.0 {
            poly.reverse();
        }
        self.out.push(poly);
        true
    }
}

/// Angular step that keeps an arc of radius `r` within `tolerance`.
fn arc_step(r: f32, tolerance: f32) -> f32 {
    // Caps and joins are small and their area error is very visible, so use
    // a finer tolerance than for curves.
    let tol = (tolerance * 0.25).max(1e-4);
    if r <= tol {
        return std::f32::consts::TAU / 16.0;
    }
    let step = 2.0 * (1.0 - tol / r).clamp_safe(-1.0, 1.0).acos();
    step.max(std::f32::consts::TAU / MAX_CIRCLE_SEGMENTS as f32)
}

fn circle(c: Point, r: f32, tolerance: f32) -> Vec<Point> {
    let n = ((std::f32::consts::TAU / arc_step(r, tolerance)).ceil() as usize).clamp(16, MAX_CIRCLE_SEGMENTS);
    Vec::from_fn(n, |i| {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        Point::new(c.x + r * a.cos(), c.y + r * a.sin())
    })
}

/// Expands polylines into stroke outline polygons (to be filled with the
/// non-zero rule), applying the style's dash pattern first.
///
/// Returns `None` if the outline would need more than `max_points` points
/// ([`DEFAULT_MAX_STROKE_POINTS`] is a reasonable budget). `tolerance` is
/// the maximum deviation of round joins and caps from true arcs.
#[must_use]
pub fn stroke_polylines(
    polys: &[Polyline],
    style: &StrokeStyle,
    tolerance: f32,
    max_points: usize,
) -> Option<Vec<Vec<Point>>> {
    let mut sink = Sink {
        out: Vec::new(),
        points: 0,
        max_points,
    };
    let hw = style.width * 0.5;
    if !hw.is_finite() || hw <= 0.0 {
        return Some(sink.out);
    }
    let tolerance = if tolerance.is_finite() && tolerance > 0.0 {
        tolerance
    } else {
        0.1
    };
    let dashed;
    let polys = if style.dash_array.is_empty() {
        polys
    } else {
        dashed = dash_polylines(polys, &style.dash_array, style.dash_offset);
        &dashed[..]
    };
    let miter_limit = if style.miter_limit.is_finite() {
        style.miter_limit.max(1.0)
    } else {
        4.0
    };
    for poly in polys {
        let mut pts = dedupe(&poly.points);
        let mut closed = poly.closed;
        if closed && pts.len() > 1 && pts[0].distance(pts[pts.len() - 1]) <= 1e-5 {
            pts.pop();
        }
        if pts.len() < 2 {
            closed = false;
        }
        let Some(&first) = pts.first() else { continue };
        if pts.len() == 1 {
            // Zero-length subpath: only caps are drawn.
            let p = first;
            let ok = match style.cap {
                LineCap::Round => sink.push(circle(p, hw, tolerance)),
                LineCap::Square => sink.push(vec![
                    Point::new(p.x - hw, p.y - hw),
                    Point::new(p.x + hw, p.y - hw),
                    Point::new(p.x + hw, p.y + hw),
                    Point::new(p.x - hw, p.y + hw),
                ]),
                LineCap::Butt => true,
            };
            if !ok {
                return None;
            }
            continue;
        }
        let n = pts.len();
        let seg_count = if closed { n } else { n - 1 };
        let dirs: Vec<Point> = (0..seg_count)
            .map(|i| (pts[(i + 1) % n] - pts[i]).normalize().unwrap_or(Point::new(1.0, 0.0)))
            .collect();

        for (i, &d) in dirs.iter().enumerate() {
            let nrm = d.perp() * hw;
            let mut a = pts[i];
            let mut b = pts[(i + 1) % n];
            if !closed && style.cap == LineCap::Square {
                if i == 0 {
                    a = a - d * hw;
                }
                if i == seg_count - 1 {
                    b = b + d * hw;
                }
            }
            if !sink.push(vec![a + nrm, b + nrm, b - nrm, a - nrm]) {
                return None;
            }
        }

        let join_range = if closed { 0..n } else { 1..n - 1 };
        for i in join_range {
            let d_in = dirs[(i + seg_count - 1) % seg_count];
            let d_out = dirs[i % seg_count];
            if !add_join(&mut sink, pts[i], d_in, d_out, hw, style.join, miter_limit, tolerance) {
                return None;
            }
        }

        if !closed
            && style.cap == LineCap::Round
            && !(sink.push(circle(pts[0], hw, tolerance)) && sink.push(circle(pts[n - 1], hw, tolerance)))
        {
            return None;
        }
    }
    Some(sink.out)
}

#[expect(clippy::too_many_arguments, reason = "internal helper with plain geometric inputs")]
fn add_join(
    sink: &mut Sink,
    p: Point,
    d_in: Point,
    d_out: Point,
    hw: f32,
    join: LineJoin,
    miter_limit: f32,
    tolerance: f32,
) -> bool {
    let cross = d_in.cross(d_out);
    let dot = d_in.dot(d_out).clamp_safe(-1.0, 1.0);
    if cross.abs() < 1e-6 && dot > 0.0 {
        return true; // collinear, the segment quads already meet
    }
    // The outer side is opposite to the turning direction.
    let s = if cross > 0.0 { -1.0 } else { 1.0 };
    let o_in = p + d_in.perp() * (hw * s);
    let o_out = p + d_out.perp() * (hw * s);
    let bevel = vec![p, o_in, o_out];
    match join {
        LineJoin::Bevel => sink.push(bevel),
        LineJoin::Round => {
            // For tiny angles a bevel is indistinguishable from an arc.
            let cos_half = ((1.0 + dot) * 0.5).max(0.0).sqrt();
            if hw * (1.0 - cos_half) < tolerance * 0.5 {
                return sink.push(bevel);
            }
            // A wedge (pie slice) on the outer side, not a full circle: the
            // point count scales with the turning angle.
            let u = o_in - p;
            let v = o_out - p;
            let a0 = u.y.atan2(u.x);
            let mut sweep = u.cross(v).atan2(u.dot(v));
            // For (near) 180° turn-backs pick the half facing forward.
            let mid = a0 + sweep * 0.5;
            if Point::new(mid.cos(), mid.sin()).dot(d_in) < 0.0 && cross.abs() < 1e-3 {
                sweep = -sweep;
            }
            let steps = ((sweep.abs() / arc_step(hw, tolerance)).ceil() as usize).clamp(1, MAX_CIRCLE_SEGMENTS / 2);
            let mut wedge = Vec::with_capacity(steps + 2);
            wedge.push(p);
            for i in 0..=steps {
                let a = a0 + sweep * (i as f32 / steps as f32);
                wedge.push(Point::new(p.x + hw * a.cos(), p.y + hw * a.sin()));
            }
            sink.push(wedge)
        }
        LineJoin::Miter => {
            let cos_half = ((1.0 + dot) * 0.5).sqrt();
            if cos_half < 1e-6 {
                return sink.push(bevel);
            }
            let ratio = 1.0 / cos_half;
            if ratio <= miter_limit
                && let Some(m) = ((o_in - p) + (o_out - p)).normalize()
            {
                let tip = p + m * (hw * ratio);
                return sink.push(vec![p, o_in, tip, o_out]);
            }
            sink.push(bevel)
        }
    }
}

/// Expands a path's stroke into a fill path (to be filled with the
/// non-zero rule). Useful for renderers without native stroking.
///
/// Returns `None` if the outline would need more than `max_points` points
/// ([`DEFAULT_MAX_STROKE_POINTS`] is a reasonable budget).
///
/// ```
/// use svg_flat::{Path, Point, StrokeStyle, stroke};
///
/// let mut line = Path::new();
/// line.move_to(Point::new(0.0, 0.0));
/// line.line_to(Point::new(10.0, 0.0));
/// let outline = stroke::stroke_to_path(&line, &StrokeStyle::new(2.0), 0.1, stroke::DEFAULT_MAX_STROKE_POINTS)
///     .expect("within budget");
/// let bounds = outline.bounds().expect("non-empty");
/// assert_eq!((bounds.y0, bounds.y1), (-1.0, 1.0));
/// ```
#[must_use]
pub fn stroke_to_path(path: &Path, style: &StrokeStyle, tolerance: f32, max_points: usize) -> Option<Path> {
    // An outline has at least as many points as the polylines it strokes
    // (dashing aside), so a path flattening far past the budget fails early.
    let polys = path.flatten_culled_limited(tolerance, None, max_points.saturating_mul(2))?;
    let outlines = stroke_polylines(&polys, style, tolerance, max_points)?;
    let mut out = Path::new();
    for poly in outlines {
        let mut it = poly.into_iter();
        if let Some(first) = it.next() {
            out.move_to(first);
            for p in it {
                out.line_to(p);
            }
            out.close();
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(points: &[(f32, f32)], closed: bool) -> Polyline {
        Polyline {
            points: points.iter().map(|&(x, y)| Point::new(x, y)).collect(),
            closed,
        }
    }

    #[test]
    fn dashes() {
        let l = line(&[(0.0, 0.0), (10.0, 0.0)], false);
        let d = dash_polylines(std::slice::from_ref(&l), &[2.0, 3.0], 0.0);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].points, vec![Point::new(0.0, 0.0), Point::new(2.0, 0.0)]);
        assert_eq!(d[1].points, vec![Point::new(5.0, 0.0), Point::new(7.0, 0.0)]);
        // Offset shifts the pattern.
        let d = dash_polylines(std::slice::from_ref(&l), &[2.0, 3.0], 1.0);
        assert_eq!(d[0].points, vec![Point::new(0.0, 0.0), Point::new(1.0, 0.0)]);
        // Odd pattern repeats: [1] == [1, 1].
        let d = dash_polylines(std::slice::from_ref(&l), &[1.0], 0.0);
        assert_eq!(d.len(), 5);
        // Negative / zero patterns are ignored.
        assert_eq!(dash_polylines(std::slice::from_ref(&l), &[0.0, 0.0], 0.0).len(), 1);
        assert_eq!(dash_polylines(&[l], &[-1.0, 2.0], 0.0).len(), 1);
    }

    #[test]
    fn closed_dash_merges() {
        let sq = line(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], true);
        let d = dash_polylines(&[sq], &[25.0, 5.0], 10.0);
        // On [0,15], off [15,20], on [20,40]: the trailing dash wraps around
        // the start and merges with the leading one into a single dash.
        assert_eq!(d.len(), 1);
        let len: f32 = d[0].points.windows(2).map(|w| w[0].distance(w[1])).sum();
        assert!((len - 35.0).abs() < 1e-4);
    }

    #[test]
    fn stroke_orientation_positive() {
        let l = line(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)], false);
        for join in [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel] {
            for cap in [LineCap::Butt, LineCap::Round, LineCap::Square] {
                let style = StrokeStyle {
                    width: 2.0,
                    join,
                    cap,
                    ..Default::default()
                };
                let polys = stroke_polylines(std::slice::from_ref(&l), &style, 0.1, DEFAULT_MAX_STROKE_POINTS)
                    .unwrap_or_default();
                assert!(!polys.is_empty());
                for p in &polys {
                    assert!(signed_area(p) > 0.0);
                }
            }
        }
    }

    #[test]
    fn zero_length_caps() {
        let dot = line(&[(5.0, 5.0), (5.0, 5.0)], false);
        let style = |cap| StrokeStyle {
            width: 4.0,
            cap,
            ..Default::default()
        };
        assert!(
            stroke_polylines(
                std::slice::from_ref(&dot),
                &style(LineCap::Butt),
                0.1,
                DEFAULT_MAX_STROKE_POINTS
            )
            .unwrap_or_default()
            .is_empty()
        );
        assert_eq!(
            stroke_polylines(
                std::slice::from_ref(&dot),
                &style(LineCap::Round),
                0.1,
                DEFAULT_MAX_STROKE_POINTS
            )
            .unwrap_or_default()
            .len(),
            1
        );
        let sq = stroke_polylines(&[dot], &style(LineCap::Square), 0.1, DEFAULT_MAX_STROKE_POINTS).unwrap_or_default();
        assert!((signed_area(&sq[0]) - 16.0).abs() < 1e-4);
    }

    #[test]
    fn round_join_is_a_wedge_and_budget_is_enforced() {
        let l = line(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)], false);
        let style = StrokeStyle {
            width: 4.0,
            join: LineJoin::Round,
            ..Default::default()
        };
        let polys =
            stroke_polylines(std::slice::from_ref(&l), &style, 0.1, DEFAULT_MAX_STROKE_POINTS).unwrap_or_default();
        // 2 segment quads + 1 wedge (quarter turn => far fewer points than a circle).
        assert_eq!(polys.len(), 3);
        assert!(polys[2].len() < 40);
        // Area of quads (2 * 10 * 4) plus a quarter disc of radius 2.
        let area: f32 = polys.iter().map(|p| signed_area(p)).sum();
        assert!((area - (80.0 + std::f32::consts::PI)).abs() < 0.1, "{area}");
        assert!(stroke_polylines(&[l], &style, 0.1, 8).is_none());
    }

    #[test]
    fn turn_back_round_join_faces_forward() {
        let l = line(&[(0.0, 0.0), (10.0, 0.0), (0.0, 0.0)], false);
        let style = StrokeStyle {
            width: 2.0,
            join: LineJoin::Round,
            ..Default::default()
        };
        let polys = stroke_polylines(&[l], &style, 0.05, DEFAULT_MAX_STROKE_POINTS).unwrap_or_default();
        let wedge = polys.iter().find(|p| p.len() > 4).unwrap();
        assert!(wedge.iter().any(|p| p.x > 10.9), "wedge must cover the far end");
    }

    #[test]
    fn miter_limit_falls_back_to_bevel() {
        // A very sharp angle exceeds the default miter limit of 4.
        let l = line(&[(0.0, 0.0), (10.0, 0.0), (0.0, 0.5)], false);
        let style = StrokeStyle {
            width: 2.0,
            ..Default::default()
        };
        let polys = stroke_polylines(&[l], &style, 0.1, DEFAULT_MAX_STROKE_POINTS).unwrap_or_default();
        // 2 segment quads + 1 bevel triangle.
        assert_eq!(polys.len(), 3);
        assert_eq!(polys[2].len(), 3);
    }
}
