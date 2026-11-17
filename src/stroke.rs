//! Stroke expansion: dashing, joins and caps.
//!
//! Strokes are expanded into a set of positively oriented polygons whose
//! union (under the non-zero fill rule) is the stroke outline. Every
//! segment contributes a quad, every join and cap a small polygon; because
//! all polygons share the same orientation, overlaps never cancel out.

use crate::geometry::{signed_area, Point, Polyline};
use crate::path::Path;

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
    pub dash_array: Vec<f32>,
    /// Dash offset.
    pub dash_offset: f32,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        StrokeStyle {
            width: 1.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
            dash_array: Vec::new(),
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
pub fn dash_polylines(polys: &[Polyline], dash_array: &[f32], dash_offset: f32) -> Vec<Polyline> {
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
        let mut on = idx % 2 == 0;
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
        if out.last().map_or(true, |l: &Point| l.distance(p) > 1e-5) {
            out.push(p);
        }
    }
    out
}

fn push_poly(out: &mut Vec<Vec<Point>>, mut poly: Vec<Point>) {
    let area = signed_area(&poly);
    if area.abs() < 1e-12 {
        return;
    }
    if area < 0.0 {
        poly.reverse();
    }
    out.push(poly);
}

fn circle_segments(r: f32, tolerance: f32) -> usize {
    // Use a finer tolerance than for curves: caps and joins are small and
    // their area error is very visible.
    let tol = (tolerance * 0.25).max(1e-4);
    if r <= tol {
        return 16;
    }
    let step = 2.0 * (1.0 - tol / r).clamp(-1.0, 1.0).acos();
    ((std::f32::consts::TAU / step).ceil() as usize).clamp(16, 512)
}

fn circle(c: Point, r: f32, tolerance: f32) -> Vec<Point> {
    let n = circle_segments(r, tolerance);
    (0..n)
        .map(|i| {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            Point::new(c.x + r * a.cos(), c.y + r * a.sin())
        })
        .collect()
}

/// Expands polylines into stroke outline polygons (fill with non-zero).
pub fn stroke_polylines(polys: &[Polyline], style: &StrokeStyle, tolerance: f32) -> Vec<Vec<Point>> {
    let mut out = Vec::new();
    let hw = style.width * 0.5;
    if !hw.is_finite() || hw <= 0.0 {
        return out;
    }
    let dashed;
    let polys = if style.dash_array.is_empty() {
        polys
    } else {
        dashed = dash_polylines(polys, &style.dash_array, style.dash_offset);
        &dashed[..]
    };
    let miter_limit = style.miter_limit.max(1.0);
    for poly in polys {
        let mut pts = dedupe(&poly.points);
        let mut closed = poly.closed;
        if closed && pts.len() > 1 && pts[0].distance(pts[pts.len() - 1]) <= 1e-5 {
            pts.pop();
        }
        if pts.len() < 2 {
            closed = false;
        }
        if pts.is_empty() {
            continue;
        }
        if pts.len() == 1 {
            // Zero-length subpath: only caps are drawn.
            let p = pts[0];
            match style.cap {
                LineCap::Round => push_poly(&mut out, circle(p, hw, tolerance)),
                LineCap::Square => push_poly(
                    &mut out,
                    vec![
                        Point::new(p.x - hw, p.y - hw),
                        Point::new(p.x + hw, p.y - hw),
                        Point::new(p.x + hw, p.y + hw),
                        Point::new(p.x - hw, p.y + hw),
                    ],
                ),
                LineCap::Butt => {}
            }
            continue;
        }
        let n = pts.len();
        let seg_count = if closed { n } else { n - 1 };
        let dirs: Vec<Point> = (0..seg_count)
            .map(|i| (pts[(i + 1) % n] - pts[i]).normalize().unwrap_or(Point::new(1.0, 0.0)))
            .collect();

        for i in 0..seg_count {
            let d = dirs[i];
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
            push_poly(&mut out, vec![a + nrm, b + nrm, b - nrm, a - nrm]);
        }

        // Joins.
        let join_range: Vec<usize> = if closed { (0..n).collect() } else { (1..n - 1).collect() };
        for i in join_range {
            let d_in = dirs[(i + seg_count - 1) % seg_count];
            let d_out = dirs[i % seg_count];
            add_join(&mut out, pts[i], d_in, d_out, hw, style.join, miter_limit, tolerance);
        }

        if !closed && style.cap == LineCap::Round {
            push_poly(&mut out, circle(pts[0], hw, tolerance));
            push_poly(&mut out, circle(pts[n - 1], hw, tolerance));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn add_join(
    out: &mut Vec<Vec<Point>>,
    p: Point,
    d_in: Point,
    d_out: Point,
    hw: f32,
    join: LineJoin,
    miter_limit: f32,
    tolerance: f32,
) {
    let cross = d_in.cross(d_out);
    let dot = d_in.dot(d_out).clamp(-1.0, 1.0);
    if cross.abs() < 1e-6 && dot > 0.0 {
        return; // collinear, the segment quads already meet
    }
    // The outer side is opposite to the turning direction.
    let s = if cross > 0.0 { -1.0 } else { 1.0 };
    let o_in = p + d_in.perp() * (hw * s);
    let o_out = p + d_out.perp() * (hw * s);
    let bevel = vec![p, o_in, o_out];
    match join {
        LineJoin::Bevel => push_poly(out, bevel),
        LineJoin::Round => {
            // For tiny angles a bevel is indistinguishable from an arc.
            let cos_half = ((1.0 + dot) * 0.5).max(0.0).sqrt();
            if hw * (1.0 - cos_half) < tolerance * 0.5 {
                push_poly(out, bevel);
            } else {
                push_poly(out, circle(p, hw, tolerance));
            }
        }
        LineJoin::Miter => {
            let cos_half = ((1.0 + dot) * 0.5).sqrt();
            if cos_half < 1e-6 {
                push_poly(out, bevel);
                return;
            }
            let ratio = 1.0 / cos_half;
            if ratio <= miter_limit {
                match ((o_in - p) + (o_out - p)).normalize() {
                    Some(m) => {
                        let tip = p + m * (hw * ratio);
                        push_poly(out, vec![p, o_in, tip, o_out]);
                    }
                    None => push_poly(out, bevel),
                }
            } else {
                push_poly(out, bevel);
            }
        }
    }
}

/// Expands a path's stroke into a fill path (to be filled with the
/// non-zero rule). Useful for renderers without native stroking.
pub fn stroke_to_path(path: &Path, style: &StrokeStyle, tolerance: f32) -> Path {
    let polys = path.flatten(tolerance);
    let outlines = stroke_polylines(&polys, style, tolerance);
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
    out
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
                let polys = stroke_polylines(std::slice::from_ref(&l), &style, 0.1);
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
        assert!(stroke_polylines(std::slice::from_ref(&dot), &style(LineCap::Butt), 0.1).is_empty());
        assert_eq!(
            stroke_polylines(std::slice::from_ref(&dot), &style(LineCap::Round), 0.1).len(),
            1
        );
        let sq = stroke_polylines(&[dot], &style(LineCap::Square), 0.1);
        assert!((signed_area(&sq[0]) - 16.0).abs() < 1e-4);
    }

    #[test]
    fn miter_limit_falls_back_to_bevel() {
        // A very sharp angle exceeds the default miter limit of 4.
        let l = line(&[(0.0, 0.0), (10.0, 0.0), (0.0, 0.5)], false);
        let style = StrokeStyle {
            width: 2.0,
            ..Default::default()
        };
        let polys = stroke_polylines(&[l], &style, 0.1);
        // 2 segment quads + 1 bevel triangle.
        assert_eq!(polys.len(), 3);
        assert_eq!(polys[2].len(), 3);
    }
}
