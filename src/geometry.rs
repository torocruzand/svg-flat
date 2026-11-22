//! Basic geometry primitives and adaptive Bézier flattening.

use core::ops::{Add, Mul, Neg, Sub};

/// A 2D point or vector.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Point {
    /// X coordinate.
    pub x: f32,
    /// Y coordinate.
    pub y: f32,
}

impl Point {
    /// Creates a new point.
    #[inline]
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Point { x, y }
    }

    /// Linear interpolation between `self` and `o`.
    #[inline]
    #[must_use]
    pub fn lerp(self, o: Point, t: f32) -> Point {
        Point::new(self.x + (o.x - self.x) * t, self.y + (o.y - self.y) * t)
    }

    /// Dot product.
    #[inline]
    #[must_use]
    pub fn dot(self, o: Point) -> f32 {
        self.x * o.x + self.y * o.y
    }

    /// 2D cross product (z component).
    #[inline]
    #[must_use]
    pub fn cross(self, o: Point) -> f32 {
        self.x * o.y - self.y * o.x
    }

    /// Vector length.
    #[inline]
    #[must_use]
    pub fn length(self) -> f32 {
        self.x.hypot(self.y)
    }

    /// Distance to another point.
    #[inline]
    #[must_use]
    pub fn distance(self, o: Point) -> f32 {
        (o - self).length()
    }

    /// Unit vector in the same direction, or `None` for (near) zero vectors.
    #[inline]
    #[must_use]
    pub fn normalize(self) -> Option<Point> {
        let l = self.length();
        if l > 1e-12 && l.is_finite() {
            Some(Point::new(self.x / l, self.y / l))
        } else {
            None
        }
    }

    /// The vector rotated by +90° (`(-y, x)`).
    #[inline]
    #[must_use]
    pub fn perp(self) -> Point {
        Point::new(-self.y, self.x)
    }

    /// Returns `true` if both coordinates are finite.
    #[inline]
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

impl Add for Point {
    type Output = Point;
    #[inline]
    fn add(self, o: Point) -> Point {
        Point::new(self.x + o.x, self.y + o.y)
    }
}

impl Sub for Point {
    type Output = Point;
    #[inline]
    fn sub(self, o: Point) -> Point {
        Point::new(self.x - o.x, self.y - o.y)
    }
}

impl Mul<f32> for Point {
    type Output = Point;
    #[inline]
    fn mul(self, s: f32) -> Point {
        Point::new(self.x * s, self.y * s)
    }
}

impl Neg for Point {
    type Output = Point;
    #[inline]
    fn neg(self) -> Point {
        Point::new(-self.x, -self.y)
    }
}

/// An axis-aligned rectangle given by its min and max corners.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// Minimum x.
    pub x0: f32,
    /// Minimum y.
    pub y0: f32,
    /// Maximum x.
    pub x1: f32,
    /// Maximum y.
    pub y1: f32,
}

impl Rect {
    /// Creates a rectangle from origin and size.
    #[must_use]
    pub fn from_xywh(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect {
            x0: x,
            y0: y,
            x1: x + w,
            y1: y + h,
        }
    }

    /// A degenerate rectangle containing a single point.
    #[must_use]
    pub fn from_point(p: Point) -> Self {
        Rect {
            x0: p.x,
            y0: p.y,
            x1: p.x,
            y1: p.y,
        }
    }

    /// Width.
    #[must_use]
    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }

    /// Height.
    #[must_use]
    pub fn height(&self) -> f32 {
        self.y1 - self.y0
    }

    /// Grows the rectangle to include `p`.
    pub fn include(&mut self, p: Point) {
        self.x0 = self.x0.min(p.x);
        self.y0 = self.y0.min(p.y);
        self.x1 = self.x1.max(p.x);
        self.y1 = self.y1.max(p.y);
    }

    /// Returns `true` if the rectangles overlap (touching edges count).
    #[must_use]
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x0 <= o.x1 && o.x0 <= self.x1 && self.y0 <= o.y1 && o.y0 <= self.y1
    }

    /// The overlapping region, or `None` if the rectangles are disjoint.
    #[must_use]
    pub fn intersection(&self, o: &Rect) -> Option<Rect> {
        let r = Rect {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        };
        (r.x0 < r.x1 && r.y0 < r.y1).then_some(r)
    }

    /// The rectangle grown by `d` on every side.
    #[must_use]
    pub fn outset(&self, d: f32) -> Rect {
        Rect {
            x0: self.x0 - d,
            y0: self.y0 - d,
            x1: self.x1 + d,
            y1: self.y1 + d,
        }
    }

    /// The smallest rectangle containing both rectangles.
    #[must_use]
    pub fn union(&self, o: &Rect) -> Rect {
        Rect {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    /// Bounding box of this rectangle after applying a transform.
    #[must_use]
    pub fn transform(&self, t: &crate::Transform) -> Rect {
        let pts = [
            Point::new(self.x0, self.y0),
            Point::new(self.x1, self.y0),
            Point::new(self.x1, self.y1),
            Point::new(self.x0, self.y1),
        ];
        let mut r = Rect::from_point(t.apply(pts[0]));
        for p in &pts[1..] {
            r.include(t.apply(*p));
        }
        r
    }
}

/// A flattened sequence of points; `closed` marks an implicit segment from
/// the last point back to the first.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Polyline {
    /// Vertices.
    pub points: Vec<Point>,
    /// Whether the polyline is closed.
    pub closed: bool,
}

/// Maximum subdivision depth for adaptive flattening (2^16 segments max).
const MAX_DEPTH: u32 = 16;

/// Flattens a cubic Bézier into line segments, pushing every point after
/// `p0` (ending with `p3`) onto `out`.
///
/// Uses adaptive De Casteljau subdivision with a flatness criterion that
/// bounds the distance between the curve and its chord by `tolerance`.
#[cfg(test)]
pub(crate) fn flatten_cubic(p0: Point, p1: Point, p2: Point, p3: Point, tolerance: f32, out: &mut Vec<Point>) {
    flatten_cubic_culled(p0, p1, p2, p3, tolerance, None, out);
}

/// Like [`flatten_cubic`], but sub-curves whose control polygon lies
/// entirely outside `cull` are replaced by their chord.
///
/// This is exact for filling and stroking clipped to `cull` (expanded by the
/// stroke extent): the chord lies inside the convex hull of the control
/// points, so the region between a culled sub-curve and its chord never
/// intersects `cull`. It bounds the work for curves with huge off-screen
/// excursions, which would otherwise be subdivided to full depth.
pub(crate) fn flatten_cubic_culled(
    p0: Point,
    p1: Point,
    p2: Point,
    p3: Point,
    tolerance: f32,
    cull: Option<Rect>,
    out: &mut Vec<Point>,
) {
    if !(p0.is_finite() && p1.is_finite() && p2.is_finite() && p3.is_finite()) {
        if p3.is_finite() {
            out.push(p3);
        }
        return;
    }
    let tol = if tolerance.is_finite() {
        tolerance.max(1e-4)
    } else {
        0.25
    };
    // 16 * tol^2 threshold on the squared "deviation" (Willcocks' test).
    let threshold = 16.0 * tol * tol;
    subdivide_cubic([p0, p1, p2, p3], threshold, MAX_DEPTH, cull.as_ref(), out);
}

fn hull_bounds(p: &[Point; 4]) -> Rect {
    let mut r = Rect::from_point(p[0]);
    r.include(p[1]);
    r.include(p[2]);
    r.include(p[3]);
    r
}

fn subdivide_cubic(p: [Point; 4], threshold: f32, depth: u32, cull: Option<&Rect>, out: &mut Vec<Point>) {
    let [p0, p1, p2, p3] = p;
    if let Some(c) = cull
        && !hull_bounds(&p).intersects(c)
    {
        out.push(p3);
        return;
    }
    let ux = 3.0 * p1.x - 2.0 * p0.x - p3.x;
    let uy = 3.0 * p1.y - 2.0 * p0.y - p3.y;
    let vx = 3.0 * p2.x - 2.0 * p3.x - p0.x;
    let vy = 3.0 * p2.y - 2.0 * p3.y - p0.y;
    let dev = (ux * ux).max(vx * vx) + (uy * uy).max(vy * vy);
    if depth == 0 || dev <= threshold || !dev.is_finite() {
        out.push(p3);
        return;
    }
    let p01 = p0.lerp(p1, 0.5);
    let p12 = p1.lerp(p2, 0.5);
    let p23 = p2.lerp(p3, 0.5);
    let p012 = p01.lerp(p12, 0.5);
    let p123 = p12.lerp(p23, 0.5);
    let mid = p012.lerp(p123, 0.5);
    subdivide_cubic([p0, p01, p012, mid], threshold, depth - 1, cull, out);
    subdivide_cubic([mid, p123, p23, p3], threshold, depth - 1, cull, out);
}

/// Returns the two cubic control points equivalent to a quadratic curve.
#[inline]
pub(crate) fn quad_to_cubic(p0: Point, p1: Point, p2: Point) -> (Point, Point) {
    (p0 + (p1 - p0) * (2.0 / 3.0), p2 + (p1 - p2) * (2.0 / 3.0))
}

/// Evaluates a cubic Bézier at `t`.
#[inline]
pub(crate) fn eval_cubic(p0: Point, p1: Point, p2: Point, p3: Point, t: f32) -> Point {
    let mt = 1.0 - t;
    p0 * (mt * mt * mt) + p1 * (3.0 * mt * mt * t) + p2 * (3.0 * mt * t * t) + p3 * (t * t * t)
}

/// Parameters in `(0, 1)` where the cubic has an axis-aligned extremum.
pub(crate) fn cubic_extrema(p0: Point, p1: Point, p2: Point, p3: Point) -> Vec<f32> {
    let mut ts = Vec::with_capacity(4);
    for (a0, a1, a2, a3) in [(p0.x, p1.x, p2.x, p3.x), (p0.y, p1.y, p2.y, p3.y)] {
        // Derivative / 3: a t^2 + b t + c
        let a = -a0 + 3.0 * a1 - 3.0 * a2 + a3;
        let b = 2.0 * (a0 - 2.0 * a1 + a2);
        let c = a1 - a0;
        if a.abs() < 1e-9 {
            if b.abs() > 1e-9 {
                ts.push(-c / b);
            }
        } else {
            let disc = b * b - 4.0 * a * c;
            if disc >= 0.0 {
                let sq = disc.sqrt();
                ts.push((-b + sq) / (2.0 * a));
                ts.push((-b - sq) / (2.0 * a));
            }
        }
    }
    ts.retain(|t| *t > 0.0 && *t < 1.0);
    ts
}

/// Signed area of a closed polygon (positive for clockwise in y-down space).
pub(crate) fn signed_area(points: &[Point]) -> f32 {
    let n = points.len();
    if n < 3 {
        return 0.0;
    }
    let mut a = 0.0f64;
    for i in 0..n {
        let p = points[i];
        let q = points[(i + 1) % n];
        a += p.x as f64 * q.y as f64 - q.x as f64 * p.y as f64;
    }
    (a * 0.5) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_tolerance_respected() {
        let (p0, p1, p2, p3) = (
            Point::new(0.0, 0.0),
            Point::new(0.0, 100.0),
            Point::new(100.0, 100.0),
            Point::new(100.0, 0.0),
        );
        // Fine tolerances make many segments; Miri checks the coarsest only.
        let tolerances: &[f32] = if cfg!(miri) { &[1.0] } else { &[1.0, 0.25, 0.05] };
        for &tol in tolerances {
            let mut out = vec![p0];
            flatten_cubic(p0, p1, p2, p3, tol, &mut out);
            assert_eq!(*out.last().unwrap(), p3);
            // Every chord midpoint must be close to the true curve.
            for w in out.windows(2) {
                let mid = w[0].lerp(w[1], 0.5);
                let mut best = f32::MAX;
                for i in 0..=2000 {
                    let c = eval_cubic(p0, p1, p2, p3, i as f32 / 2000.0);
                    best = best.min(c.distance(mid));
                }
                assert!(best <= tol * 1.01 + 0.05, "tol {tol} dev {best}");
            }
        }
    }

    #[test]
    fn culling_bounds_offscreen_work() {
        // A curve with a gigantic off-screen excursion.
        let (p0, p1, p2, p3) = (
            Point::new(0.0, 0.0),
            Point::new(0.0, -1e7),
            Point::new(1e7, 0.0),
            Point::new(10.0, 10.0),
        );
        let mut full = Vec::new();
        flatten_cubic(p0, p1, p2, p3, 0.1, &mut full);
        let mut culled = Vec::new();
        let view = Rect::from_xywh(0.0, 0.0, 512.0, 512.0);
        flatten_cubic_culled(p0, p1, p2, p3, 0.1, Some(view), &mut culled);
        assert!(culled.len() * 50 < full.len(), "{} vs {}", culled.len(), full.len());
        assert_eq!(*culled.last().unwrap(), p3);
        // Fully visible curves are unaffected.
        let mut a = Vec::new();
        let mut b = Vec::new();
        let q = [
            Point::new(1.0, 1.0),
            Point::new(1.0, 300.0),
            Point::new(300.0, 300.0),
            Point::new(300.0, 1.0),
        ];
        flatten_cubic(q[0], q[1], q[2], q[3], 0.1, &mut a);
        flatten_cubic_culled(q[0], q[1], q[2], q[3], 0.1, Some(view), &mut b);
        assert_eq!(a, b);
    }

    #[test]
    fn straight_cubic_is_one_segment() {
        let mut out = Vec::new();
        flatten_cubic(
            Point::new(0.0, 0.0),
            Point::new(1.0, 0.0),
            Point::new(2.0, 0.0),
            Point::new(3.0, 0.0),
            0.1,
            &mut out,
        );
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn nan_safe() {
        let mut out = Vec::new();
        flatten_cubic(
            Point::new(f32::NAN, 0.0),
            Point::new(1.0, f32::INFINITY),
            Point::new(2.0, 0.0),
            Point::new(3.0, 0.0),
            0.1,
            &mut out,
        );
        assert_eq!(out, vec![Point::new(3.0, 0.0)]);
    }

    #[test]
    fn area() {
        let sq = [
            Point::new(0.0, 0.0),
            Point::new(2.0, 0.0),
            Point::new(2.0, 2.0),
            Point::new(0.0, 2.0),
        ];
        assert_eq!(signed_area(&sq), 4.0);
    }
}
