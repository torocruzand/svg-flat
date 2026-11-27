//! Vector paths and the SVG 1.1 / 2.0 path data (`d` attribute) parser.

use crate::geometry::{Point, Polyline, Rect, cubic_extrema, eval_cubic, flatten_cubic_culled, quad_to_cubic};
use crate::lexer::{Lexer, Progress, is_ws};
use crate::num::ClampSafe as _;
use crate::transform::Transform;
use core::fmt;

/// A single path segment in absolute coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathSegment {
    /// Starts a new subpath.
    MoveTo(Point),
    /// Straight line to a point.
    LineTo(Point),
    /// Quadratic Bézier: control point, end point.
    QuadTo(Point, Point),
    /// Cubic Bézier: two control points, end point.
    CubicTo(Point, Point, Point),
    /// Closes the current subpath.
    Close,
}

/// A vector path made of absolute segments.
///
/// Elliptical arcs are converted to cubic Béziers at parse time, so a path
/// only ever contains move/line/quad/cubic/close segments, which maps
/// directly onto GPU path APIs such as `vello`/`kurbo`.
///
/// ```
/// use svg_flat::{Path, PathSegment, Point, Transform};
///
/// let mut triangle = Path::new();
/// triangle.move_to(Point::new(0.0, 0.0));
/// triangle.line_to(Point::new(10.0, 0.0));
/// triangle.line_to(Point::new(0.0, 10.0));
/// triangle.close();
/// assert_eq!(triangle, Path::parse("M0 0 H10 L0 10 Z")?);
///
/// let moved = triangle.transform(&Transform::translate(5.0, 5.0));
/// assert_eq!(moved.segments()[0], PathSegment::MoveTo(Point::new(5.0, 5.0)));
/// # Ok::<(), svg_flat::PathError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Path {
    segments: Vec<PathSegment>,
    start: Point,
    current: Point,
}

/// Error produced by the strict path data parser.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PathError {
    /// Byte offset of the offending input.
    pub position: usize,
    /// Human-readable description.
    pub message: &'static str,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid path data at byte {}: {}", self.position, self.message)
    }
}

impl std::error::Error for PathError {}

const KAPPA: f32 = 0.552_284_8;

impl Path {
    /// Creates an empty path.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The path segments.
    #[must_use]
    pub fn segments(&self) -> &[PathSegment] {
        &self.segments
    }

    /// Returns `true` if the path has no drawing segments.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.segments.iter().any(|s| !matches!(s, PathSegment::MoveTo(_)))
    }

    fn ensure_subpath(&mut self) {
        if matches!(self.segments.last(), None | Some(PathSegment::Close)) {
            let p = self.current;
            self.segments.push(PathSegment::MoveTo(p));
            self.start = p;
        }
    }

    /// Begins a new subpath at `p`.
    pub fn move_to(&mut self, p: Point) {
        if let Some(PathSegment::MoveTo(last)) = self.segments.last_mut() {
            *last = p;
        } else {
            self.segments.push(PathSegment::MoveTo(p));
        }
        self.start = p;
        self.current = p;
    }

    /// Adds a line to `p`.
    pub fn line_to(&mut self, p: Point) {
        self.ensure_subpath();
        self.segments.push(PathSegment::LineTo(p));
        self.current = p;
    }

    /// Adds a quadratic Bézier.
    pub fn quad_to(&mut self, c: Point, p: Point) {
        self.ensure_subpath();
        self.segments.push(PathSegment::QuadTo(c, p));
        self.current = p;
    }

    /// Adds a cubic Bézier.
    pub fn cubic_to(&mut self, c1: Point, c2: Point, p: Point) {
        self.ensure_subpath();
        self.segments.push(PathSegment::CubicTo(c1, c2, p));
        self.current = p;
    }

    /// Closes the current subpath.
    pub fn close(&mut self) {
        if matches!(self.segments.last(), None | Some(PathSegment::Close)) {
            return;
        }
        self.segments.push(PathSegment::Close);
        self.current = self.start;
    }

    /// The current point (end of the last segment).
    #[must_use]
    pub fn current_point(&self) -> Point {
        self.current
    }

    /// Adds an SVG elliptical arc from the current point to `p`
    /// (converted into at most four cubic Béziers per full turn).
    pub fn arc_to(&mut self, rx: f32, ry: f32, x_axis_rotation: f32, large_arc: bool, sweep: bool, p: Point) {
        let p0 = self.current;
        arc_to_cubics(self, p0, rx, ry, x_axis_rotation, large_arc, sweep, p);
    }

    /// Appends all segments of another path.
    pub fn extend(&mut self, other: &Path) {
        for s in &other.segments {
            match *s {
                PathSegment::MoveTo(p) => self.move_to(p),
                PathSegment::LineTo(p) => self.line_to(p),
                PathSegment::QuadTo(c, p) => self.quad_to(c, p),
                PathSegment::CubicTo(c1, c2, p) => self.cubic_to(c1, c2, p),
                PathSegment::Close => self.close(),
            }
        }
    }

    /// Parses SVG path data leniently: on error, the path parsed up to the
    /// error is returned (this is the behaviour mandated by the SVG spec).
    ///
    /// ```
    /// use svg_flat::Path;
    ///
    /// // The dangling `L 20` is an error: everything before it is kept.
    /// let path = Path::parse_lenient("M 0 0 L 10 10 L 20");
    /// assert_eq!(path.segments().len(), 2);
    /// assert!(Path::parse("M 0 0 L 10 10 L 20").is_err());
    /// ```
    #[must_use]
    pub fn parse_lenient(d: &str) -> Path {
        parse_inner(d).0
    }

    /// Parses SVG path data strictly, failing on any syntax error.
    ///
    /// # Errors
    ///
    /// Returns a [`PathError`] with the byte offset of the first syntax
    /// error. Use [`parse_lenient`](Self::parse_lenient) to keep the path
    /// up to the error instead, as SVG renderers must.
    pub fn parse(d: &str) -> Result<Path, PathError> {
        match parse_inner(d) {
            (p, None) => Ok(p),
            (_, Some(e)) => Err(e),
        }
    }

    /// An axis-aligned rectangle with optional rounded corners.
    #[must_use]
    pub fn rect(x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) -> Path {
        let mut p = Path::new();
        // Not `clamp`: it panics when the bound is negative or NaN.
        let rx = rx.min(w / 2.0).max(0.0);
        let ry = ry.min(h / 2.0).max(0.0);
        if rx <= 0.0 || ry <= 0.0 {
            p.move_to(Point::new(x, y));
            p.line_to(Point::new(x + w, y));
            p.line_to(Point::new(x + w, y + h));
            p.line_to(Point::new(x, y + h));
            p.close();
            return p;
        }
        let (kx, ky) = (rx * KAPPA, ry * KAPPA);
        let (x1, y1) = (x + w, y + h);
        p.move_to(Point::new(x + rx, y));
        p.line_to(Point::new(x1 - rx, y));
        p.cubic_to(
            Point::new(x1 - rx + kx, y),
            Point::new(x1, y + ry - ky),
            Point::new(x1, y + ry),
        );
        p.line_to(Point::new(x1, y1 - ry));
        p.cubic_to(
            Point::new(x1, y1 - ry + ky),
            Point::new(x1 - rx + kx, y1),
            Point::new(x1 - rx, y1),
        );
        p.line_to(Point::new(x + rx, y1));
        p.cubic_to(
            Point::new(x + rx - kx, y1),
            Point::new(x, y1 - ry + ky),
            Point::new(x, y1 - ry),
        );
        p.line_to(Point::new(x, y + ry));
        p.cubic_to(
            Point::new(x, y + ry - ky),
            Point::new(x + rx - kx, y),
            Point::new(x + rx, y),
        );
        p.close();
        p
    }

    /// An ellipse.
    #[must_use]
    pub fn ellipse(cx: f32, cy: f32, rx: f32, ry: f32) -> Path {
        let mut p = Path::new();
        let (kx, ky) = (rx * KAPPA, ry * KAPPA);
        p.move_to(Point::new(cx + rx, cy));
        p.cubic_to(
            Point::new(cx + rx, cy + ky),
            Point::new(cx + kx, cy + ry),
            Point::new(cx, cy + ry),
        );
        p.cubic_to(
            Point::new(cx - kx, cy + ry),
            Point::new(cx - rx, cy + ky),
            Point::new(cx - rx, cy),
        );
        p.cubic_to(
            Point::new(cx - rx, cy - ky),
            Point::new(cx - kx, cy - ry),
            Point::new(cx, cy - ry),
        );
        p.cubic_to(
            Point::new(cx + kx, cy - ry),
            Point::new(cx + rx, cy - ky),
            Point::new(cx + rx, cy),
        );
        p.close();
        p
    }

    /// A circle.
    #[must_use]
    pub fn circle(cx: f32, cy: f32, r: f32) -> Path {
        Path::ellipse(cx, cy, r, r)
    }

    /// Returns a copy of the path with every point transformed.
    #[must_use]
    pub fn transform(&self, t: &Transform) -> Path {
        if t.is_identity() {
            return self.clone();
        }
        let segments = self
            .segments
            .iter()
            .map(|s| match *s {
                PathSegment::MoveTo(p) => PathSegment::MoveTo(t.apply(p)),
                PathSegment::LineTo(p) => PathSegment::LineTo(t.apply(p)),
                PathSegment::QuadTo(c, p) => PathSegment::QuadTo(t.apply(c), t.apply(p)),
                PathSegment::CubicTo(a, b, p) => PathSegment::CubicTo(t.apply(a), t.apply(b), t.apply(p)),
                PathSegment::Close => PathSegment::Close,
            })
            .collect();
        Path {
            segments,
            start: t.apply(self.start),
            current: t.apply(self.current),
        }
    }

    /// Tight axis-aligned bounds of the path geometry (control points are
    /// not included unless they lie on the curve), or `None` if empty.
    #[must_use]
    pub fn bounds(&self) -> Option<Rect> {
        let mut r: Option<Rect> = None;
        let mut add = |p: Point| {
            if !p.is_finite() {
                return;
            }
            match &mut r {
                Some(r) => r.include(p),
                None => r = Some(Rect::from_point(p)),
            }
        };
        let mut cur = Point::default();
        let mut start = Point::default();
        for s in &self.segments {
            match *s {
                PathSegment::MoveTo(p) => {
                    cur = p;
                    start = p;
                }
                PathSegment::LineTo(p) => {
                    add(cur);
                    add(p);
                    cur = p;
                }
                PathSegment::QuadTo(c, p) => {
                    let (c1, c2) = quad_to_cubic(cur, c, p);
                    add(cur);
                    add(p);
                    for t in cubic_extrema(cur, c1, c2, p) {
                        add(eval_cubic(cur, c1, c2, p, t));
                    }
                    cur = p;
                }
                PathSegment::CubicTo(c1, c2, p) => {
                    add(cur);
                    add(p);
                    for t in cubic_extrema(cur, c1, c2, p) {
                        add(eval_cubic(cur, c1, c2, p, t));
                    }
                    cur = p;
                }
                PathSegment::Close => {
                    add(cur);
                    cur = start;
                }
            }
        }
        r
    }

    /// Flattens the path into polylines whose deviation from the true
    /// curves is at most `tolerance` (in the path's coordinate units).
    #[must_use]
    pub fn flatten(&self, tolerance: f32) -> Vec<Polyline> {
        self.flatten_culled(tolerance, None)
    }

    /// Like [`flatten`](Self::flatten), but curve portions whose control
    /// polygon lies entirely outside `cull` are replaced by their chords.
    ///
    /// This is exact for filling and stroking clipped to `cull` (expanded
    /// by the stroke extent): a chord lies inside the convex hull of its
    /// control points, so the area between a culled curve and its chord
    /// never meets `cull`. It bounds the work for curves with huge
    /// off-screen excursions.
    ///
    /// The result is unbounded for hand-built paths (each curve adds up to
    /// 2¹⁶ points); use [`flatten_culled_limited`](Self::flatten_culled_limited)
    /// to cap it.
    #[must_use]
    pub fn flatten_culled(&self, tolerance: f32, cull: Option<Rect>) -> Vec<Polyline> {
        self.flatten_culled_limited(tolerance, cull, usize::MAX)
            .unwrap_or_default()
    }

    /// Like [`flatten_culled`](Self::flatten_culled), but stops and returns
    /// `None` as soon as the polylines hold more than `max_points` points,
    /// so the memory spent on an oversized path stays near the budget.
    #[must_use]
    pub fn flatten_culled_limited(
        &self,
        tolerance: f32,
        cull: Option<Rect>,
        max_points: usize,
    ) -> Option<Vec<Polyline>> {
        let mut out = Vec::new();
        // Points in `out` (the current polyline is counted separately).
        let mut done = 0usize;
        let mut cur_poly: Vec<Point> = Vec::new();
        let mut cur = Point::default();
        let mut start = Point::default();
        let flush = |poly: &mut Vec<Point>, closed: bool, out: &mut Vec<Polyline>, done: &mut usize| {
            if !poly.is_empty() {
                *done += poly.len();
                out.push(Polyline {
                    points: core::mem::take(poly),
                    closed,
                });
            }
        };
        for s in &self.segments {
            match *s {
                PathSegment::MoveTo(p) => {
                    flush(&mut cur_poly, false, &mut out, &mut done);
                    cur = p;
                    start = p;
                    cur_poly.push(p);
                }
                PathSegment::LineTo(p) => {
                    if cur_poly.is_empty() {
                        cur_poly.push(cur);
                    }
                    cur_poly.push(p);
                    cur = p;
                }
                PathSegment::QuadTo(c, p) => {
                    if cur_poly.is_empty() {
                        cur_poly.push(cur);
                    }
                    let (c1, c2) = quad_to_cubic(cur, c, p);
                    flatten_cubic_culled(cur, c1, c2, p, tolerance, cull, &mut cur_poly);
                    cur = p;
                }
                PathSegment::CubicTo(c1, c2, p) => {
                    if cur_poly.is_empty() {
                        cur_poly.push(cur);
                    }
                    flatten_cubic_culled(cur, c1, c2, p, tolerance, cull, &mut cur_poly);
                    cur = p;
                }
                PathSegment::Close => {
                    if cur_poly.is_empty() {
                        cur_poly.push(start);
                    }
                    flush(&mut cur_poly, true, &mut out, &mut done);
                    cur = start;
                }
            }
            if done.saturating_add(cur_poly.len()) > max_points {
                return None;
            }
        }
        flush(&mut cur_poly, false, &mut out, &mut done);
        Some(out)
    }
}

impl Path {
    /// Flattens the path mapped by `t` into reusable buffers: the points of
    /// every polyline go to `points` (cleared first) and the end offset of
    /// each polyline to `ends`. Gives the same points as
    /// `self.transform(t).flatten_culled(..)` without allocating per frame.
    /// Returns `false` (stopping early) once more than `max_points` points
    /// were produced.
    #[must_use]
    pub(crate) fn flatten_transformed_into(
        &self,
        t: &Transform,
        tolerance: f32,
        cull: Option<Rect>,
        max_points: usize,
        points: &mut Vec<Point>,
        ends: &mut Vec<usize>,
    ) -> bool {
        points.clear();
        ends.clear();
        let identity = t.is_identity();
        let map = |p: Point| if identity { p } else { t.apply(p) };
        let flush = |points: &Vec<Point>, ends: &mut Vec<usize>| {
            if ends.last().copied().unwrap_or(0) < points.len() {
                ends.push(points.len());
            }
        };
        let open = |points: &Vec<Point>, ends: &Vec<usize>| ends.last().copied().unwrap_or(0) == points.len();
        let (mut cur, mut start) = (Point::default(), Point::default());
        for s in &self.segments {
            match *s {
                PathSegment::MoveTo(p) => {
                    flush(points, ends);
                    cur = map(p);
                    start = cur;
                    points.push(cur);
                }
                PathSegment::LineTo(p) => {
                    if open(points, ends) {
                        points.push(cur);
                    }
                    cur = map(p);
                    points.push(cur);
                }
                PathSegment::QuadTo(c, p) => {
                    if open(points, ends) {
                        points.push(cur);
                    }
                    let (c, p) = (map(c), map(p));
                    let (c1, c2) = quad_to_cubic(cur, c, p);
                    flatten_cubic_culled(cur, c1, c2, p, tolerance, cull, points);
                    cur = p;
                }
                PathSegment::CubicTo(c1, c2, p) => {
                    if open(points, ends) {
                        points.push(cur);
                    }
                    let (c1, c2, p) = (map(c1), map(c2), map(p));
                    flatten_cubic_culled(cur, c1, c2, p, tolerance, cull, points);
                    cur = p;
                }
                PathSegment::Close => {
                    if open(points, ends) {
                        points.push(start);
                    }
                    flush(points, ends);
                    cur = start;
                }
            }
            if points.len() > max_points {
                return false;
            }
        }
        flush(points, ends);
        true
    }
}

/// Converts an SVG endpoint-parameterised arc into cubic Béziers appended to `path`.
#[expect(clippy::too_many_arguments, reason = "mirrors the SVG arc command's parameters")]
fn arc_to_cubics(path: &mut Path, p0: Point, rx: f32, ry: f32, phi_deg: f32, large: bool, sweep: bool, p1: Point) {
    use std::f64::consts::PI;
    if p0 == p1 {
        return;
    }
    let (mut rx, mut ry) = ((rx as f64).abs(), (ry as f64).abs());
    if rx < 1e-12 || ry < 1e-12 || !rx.is_finite() || !ry.is_finite() {
        path.line_to(p1);
        return;
    }
    let phi = (phi_deg as f64).to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let (x0, y0, x1, y1) = (p0.x as f64, p0.y as f64, p1.x as f64, p1.y as f64);
    let dx2 = (x0 - x1) / 2.0;
    let dy2 = (y0 - y1) / 2.0;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
    let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
    let mut coef = if den > 0.0 { (num / den).max(0.0).sqrt() } else { 0.0 };
    if large == sweep {
        coef = -coef;
    }
    let cxp = coef * rx * y1p / ry;
    let cyp = -coef * ry * x1p / rx;
    let cx = cos_phi * cxp - sin_phi * cyp + (x0 + x1) / 2.0;
    let cy = sin_phi * cxp + cos_phi * cyp + (y0 + y1) / 2.0;

    let angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let dot = ux * vx + uy * vy;
        let len = (ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt();
        let mut a = (dot / len).clamp_safe(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 {
            a = -a;
        }
        a
    };
    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let theta1 = angle(1.0, 0.0, ux, uy);
    let mut dtheta = angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= 2.0 * PI;
    } else if sweep && dtheta < 0.0 {
        dtheta += 2.0 * PI;
    }
    if !dtheta.is_finite() || !theta1.is_finite() {
        path.line_to(p1);
        return;
    }
    let n = ((dtheta.abs() / (PI / 2.0)) - 1e-7).ceil().max(1.0) as usize;
    let d = dtheta / n as f64;
    let k = 4.0 / 3.0 * (d / 4.0).tan();
    let map = |ux: f64, uy: f64| -> Point {
        Point::new(
            (cx + rx * cos_phi * ux - ry * sin_phi * uy) as f32,
            (cy + rx * sin_phi * ux + ry * cos_phi * uy) as f32,
        )
    };
    for i in 0..n {
        let t1 = theta1 + d * i as f64;
        let t2 = t1 + d;
        let (s1, c1) = t1.sin_cos();
        let (s2, c2) = t2.sin_cos();
        let cp1 = map(c1 - k * s1, s1 + k * c1);
        let cp2 = map(c2 + k * s2, s2 - k * c2);
        let end = if i + 1 == n { p1 } else { map(c2, s2) };
        path.cubic_to(cp1, cp2, end);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum LastCtrl {
    None,
    Cubic(Point),
    Quad(Point),
}

fn parse_inner(d: &str) -> (Path, Option<PathError>) {
    let mut lex = Lexer::new(d);
    let mut path = Path::new();
    let mut cur = Point::default();
    let mut start = Point::default();
    let mut last = LastCtrl::None;
    let mut cmd: Option<u8> = None;
    let err = |pos: usize, message: &'static str| PathError { position: pos, message };

    lex.skip_ws();
    if lex.at_end() {
        return (path, None);
    }
    let mut progress = Progress::default();
    loop {
        if !progress.advanced(lex.pos) {
            return (path, Some(err(lex.pos, "path parser made no progress")));
        }
        lex.skip_ws();
        if lex.at_end() {
            break;
        }
        let pos = lex.pos;
        let b = lex.peek().unwrap_or(0);
        if b.is_ascii_alphabetic() {
            if cmd.is_none() && !matches!(b, b'M' | b'm') {
                return (path, Some(err(pos, "path data must begin with a moveto command")));
            }
            lex.bump();
            cmd = Some(b);
        } else {
            match cmd {
                None => return (path, Some(err(pos, "path data must begin with a moveto command"))),
                Some(b'M') => cmd = Some(b'L'),
                Some(b'm') => cmd = Some(b'l'),
                Some(b'Z' | b'z') => return (path, Some(err(pos, "unexpected number after closepath"))),
                _ => {}
            }
        }
        let c = cmd.unwrap_or(b'M');
        let rel = c.is_ascii_lowercase();
        let base = if rel { cur } else { Point::default() };

        macro_rules! num {
            () => {{
                lex.skip_ws_comma();
                match lex.number() {
                    Some(v) => v,
                    None => return (path, Some(err(lex.pos, "expected number"))),
                }
            }};
        }
        macro_rules! flag {
            () => {{
                lex.skip_ws_comma();
                match lex.flag() {
                    Some(v) => v,
                    None => return (path, Some(err(lex.pos, "expected arc flag (0 or 1)"))),
                }
            }};
        }

        match c.to_ascii_uppercase() {
            b'M' => {
                let x = num!();
                let y = num!();
                cur = Point::new(base.x + x, base.y + y);
                start = cur;
                path.move_to(cur);
                last = LastCtrl::None;
            }
            b'L' => {
                let x = num!();
                let y = num!();
                cur = Point::new(base.x + x, base.y + y);
                path.line_to(cur);
                last = LastCtrl::None;
            }
            b'H' => {
                let x = num!();
                cur = Point::new(base.x + x, cur.y);
                path.line_to(cur);
                last = LastCtrl::None;
            }
            b'V' => {
                let y = num!();
                cur = Point::new(cur.x, base.y + y);
                path.line_to(cur);
                last = LastCtrl::None;
            }
            b'C' => {
                let (x1, y1, x2, y2, x, y) = (num!(), num!(), num!(), num!(), num!(), num!());
                let c1 = Point::new(base.x + x1, base.y + y1);
                let c2 = Point::new(base.x + x2, base.y + y2);
                cur = Point::new(base.x + x, base.y + y);
                path.cubic_to(c1, c2, cur);
                last = LastCtrl::Cubic(c2);
            }
            b'S' => {
                let (x2, y2, x, y) = (num!(), num!(), num!(), num!());
                let c1 = match last {
                    LastCtrl::Cubic(p) => cur + (cur - p),
                    _ => cur,
                };
                let c2 = Point::new(base.x + x2, base.y + y2);
                cur = Point::new(base.x + x, base.y + y);
                path.cubic_to(c1, c2, cur);
                last = LastCtrl::Cubic(c2);
            }
            b'Q' => {
                let (x1, y1, x, y) = (num!(), num!(), num!(), num!());
                let c1 = Point::new(base.x + x1, base.y + y1);
                cur = Point::new(base.x + x, base.y + y);
                path.quad_to(c1, cur);
                last = LastCtrl::Quad(c1);
            }
            b'T' => {
                let (x, y) = (num!(), num!());
                let c1 = match last {
                    LastCtrl::Quad(p) => cur + (cur - p),
                    _ => cur,
                };
                cur = Point::new(base.x + x, base.y + y);
                path.quad_to(c1, cur);
                last = LastCtrl::Quad(c1);
            }
            b'A' => {
                let rx = num!();
                let ry = num!();
                let rot = num!();
                let large = flag!();
                let sweep = flag!();
                let x = num!();
                let y = num!();
                let end = Point::new(base.x + x, base.y + y);
                arc_to_cubics(&mut path, cur, rx, ry, rot, large, sweep, end);
                cur = end;
                last = LastCtrl::None;
            }
            b'Z' => {
                path.close();
                cur = start;
                last = LastCtrl::None;
            }
            _ => return (path, Some(err(pos, "unknown path command"))),
        }
        // Allow a separating comma between argument groups.
        lex.skip_ws();
        if lex.peek() == Some(b',') {
            lex.bump();
            if matches!(lex.peek(), Some(b) if is_ws(b)) {
                lex.skip_ws();
            }
        }
    }
    (path, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_commands() {
        let p = Path::parse("M10 10 L20 10 H30 V20 h-5 v5 l-5,0 z").unwrap();
        assert_eq!(p.segments()[0], PathSegment::MoveTo(Point::new(10.0, 10.0)));
        assert_eq!(p.segments()[2], PathSegment::LineTo(Point::new(30.0, 10.0)));
        assert_eq!(p.segments()[4], PathSegment::LineTo(Point::new(25.0, 20.0)));
        assert_eq!(*p.segments().last().unwrap(), PathSegment::Close);
    }

    #[test]
    fn implicit_lineto_and_compact_numbers() {
        let p = Path::parse("m1 1 2 2 3-3").unwrap();
        assert_eq!(
            p.segments(),
            &[
                PathSegment::MoveTo(Point::new(1.0, 1.0)),
                PathSegment::LineTo(Point::new(3.0, 3.0)),
                PathSegment::LineTo(Point::new(6.0, 0.0)),
            ]
        );
        let p = Path::parse("M.5.5L1-1").unwrap();
        assert_eq!(p.segments()[0], PathSegment::MoveTo(Point::new(0.5, 0.5)));
        assert_eq!(p.segments()[1], PathSegment::LineTo(Point::new(1.0, -1.0)));
    }

    #[test]
    fn smooth_curves_reflect() {
        let p = Path::parse("M0 0 C 0 10 10 10 10 0 S 20 -10 20 0").unwrap();
        match p.segments()[2] {
            PathSegment::CubicTo(c1, _, _) => assert_eq!(c1, Point::new(10.0, -10.0)),
            _ => panic!(),
        }
        let p = Path::parse("M0 0 Q 5 10 10 0 T 20 0").unwrap();
        match p.segments()[2] {
            PathSegment::QuadTo(c, _) => assert_eq!(c, Point::new(15.0, -10.0)),
            _ => panic!(),
        }
    }

    #[test]
    fn arc_compact_flags() {
        // Flags may be written without separators.
        let p = Path::parse("M0 0a5 5 0 1010 0").unwrap();
        let b = p.bounds().unwrap();
        assert!((b.x0 - 0.0).abs() < 1e-3 && (b.x1 - 10.0).abs() < 1e-3);
        assert!((b.y1 - 5.0).abs() < 1e-3 || (b.y0 + 5.0).abs() < 1e-3);
    }

    #[test]
    fn limited_flattening_stops_at_the_budget() {
        // Fewer curves under Miri; the assertions scale with the count.
        let curves = if cfg!(miri) { 100 } else { 1000 };
        let mut p = Path::new();
        p.move_to(Point::new(10.0, 10.0));
        for _ in 0..curves {
            p.cubic_to(
                Point::new(1010.0, 10.0),
                Point::new(-990.0, 1010.0),
                Point::new(10.0, 10.0),
            );
        }
        let full = p.flatten(0.1);
        let n: usize = full.iter().map(|q| q.points.len()).sum();
        assert!(n > 10 * curves, "{n}");
        assert_eq!(p.flatten_culled_limited(0.1, None, n), Some(full));
        assert_eq!(p.flatten_culled_limited(0.1, None, n - 1), None);
        assert_eq!(p.flatten_culled_limited(0.1, None, 0), None);
        let (mut pts, mut ends) = (Vec::new(), Vec::new());
        assert!(p.flatten_transformed_into(&Transform::IDENTITY, 0.1, None, n, &mut pts, &mut ends));
        assert_eq!(pts.len(), n);
        assert!(!p.flatten_transformed_into(&Transform::IDENTITY, 0.1, None, curves, &mut pts, &mut ends));
        // Stopped within one curve's worth of points past the budget.
        assert!(pts.len() < curves + n / curves + 1, "{}", pts.len());
    }

    #[test]
    fn arc_full_circle_bounds() {
        let p = Path::parse("M 0 50 A 50 50 0 1 1 100 50 A 50 50 0 1 1 0 50 Z").unwrap();
        let b = p.bounds().unwrap();
        assert!((b.x0).abs() < 0.01 && (b.x1 - 100.0).abs() < 0.01);
        assert!((b.y0).abs() < 0.01 && (b.y1 - 100.0).abs() < 0.01);
    }

    #[test]
    fn arc_radius_scaling_and_degenerate() {
        // Radii too small are scaled up: this is a half circle of radius 5.
        let p = Path::parse("M0 0 A1 1 0 0 1 10 0").unwrap();
        let b = p.bounds().unwrap();
        assert!((b.height() - 5.0).abs() < 0.01);
        // Zero radius => straight line.
        let p = Path::parse("M0 0 A0 5 0 0 1 10 0").unwrap();
        assert_eq!(p.segments()[1], PathSegment::LineTo(Point::new(10.0, 0.0)));
    }

    #[test]
    fn errors_are_lenient_and_strict() {
        assert!(Path::parse("L 10 10").is_err());
        assert!(Path::parse("M 10").is_err());
        assert!(Path::parse("M 0 0 L 10 10 X").is_err());
        let p = Path::parse_lenient("M 0 0 L 10 10 L 20");
        assert_eq!(p.segments().len(), 2);
        assert!(Path::parse("M0 0 A 1 1 0 2 0 5 5").is_err());
        assert!(Path::parse("").unwrap().is_empty());
    }

    #[test]
    fn subpath_after_close() {
        let p = Path::parse("M10 10 L20 10 L20 20 Z L 0 0").unwrap();
        assert_eq!(p.segments()[4], PathSegment::MoveTo(Point::new(10.0, 10.0)));
        let polys = p.flatten(0.1);
        assert_eq!(polys.len(), 2);
        assert!(polys[0].closed);
        assert!(!polys[1].closed);
    }

    #[test]
    fn rect_and_ellipse_bounds() {
        let r = Path::rect(1.0, 2.0, 10.0, 20.0, 3.0, 3.0).bounds().unwrap();
        assert!((r.x0 - 1.0).abs() < 1e-4 && (r.y1 - 22.0).abs() < 1e-4);
        let e = Path::ellipse(0.0, 0.0, 5.0, 3.0).bounds().unwrap();
        assert!((e.x1 - 5.0).abs() < 1e-4 && (e.y0 + 3.0).abs() < 1e-4);
    }
}
