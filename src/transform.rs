//! 2D affine transforms and the SVG `transform` attribute parser.

use crate::geometry::{Point, Rect};
use crate::lexer::{Lexer, Progress};
use core::ops::Mul;

/// A 2D affine transform.
///
/// Maps a point `(x, y)` to `(a*x + c*y + e, b*x + d*y + f)`, i.e. the SVG
/// `matrix(a b c d e f)` convention.
///
/// Components are `f64` (like `kurbo::Affine`) so that composing a large
/// translation with a scale — e.g. a `viewBox` at map coordinates around
/// 1e7 — does not lose precision; points stay `f32`.
///
/// Multiplication composes like matrices: `(A * B).apply(p) == A.apply(B.apply(p))`.
///
/// ```
/// use svg_flat::{Point, Transform};
///
/// let t = Transform::translate(10.0, 0.0) * Transform::scale(2.0, 2.0);
/// assert_eq!(t.apply(Point::new(1.0, 1.0)), Point::new(12.0, 2.0));
/// assert_eq!(Transform::parse("translate(10) scale(2)"), Some(t));
/// assert_eq!(t.invert().map(|i| i.apply(Point::new(12.0, 2.0))), Some(Point::new(1.0, 1.0)));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    /// Horizontal scale / x-axis x component.
    pub a: f64,
    /// x-axis y component.
    pub b: f64,
    /// y-axis x component.
    pub c: f64,
    /// Vertical scale / y-axis y component.
    pub d: f64,
    /// Horizontal translation.
    pub e: f64,
    /// Vertical translation.
    pub f: f64,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    /// The identity transform.
    pub const IDENTITY: Transform = Transform {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    /// Creates a transform from its six matrix components.
    pub fn new(
        a: impl Into<f64>,
        b: impl Into<f64>,
        c: impl Into<f64>,
        d: impl Into<f64>,
        e: impl Into<f64>,
        f: impl Into<f64>,
    ) -> Self {
        Transform {
            a: a.into(),
            b: b.into(),
            c: c.into(),
            d: d.into(),
            e: e.into(),
            f: f.into(),
        }
    }

    /// A translation.
    pub fn translate(tx: impl Into<f64>, ty: impl Into<f64>) -> Self {
        Transform::new(1.0, 0.0, 0.0, 1.0, tx, ty)
    }

    /// A (possibly non-uniform) scale.
    pub fn scale(sx: impl Into<f64>, sy: impl Into<f64>) -> Self {
        Transform::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    /// A rotation by `degrees` (clockwise in the y-down SVG coordinate system).
    pub fn rotate(degrees: impl Into<f64>) -> Self {
        let (s, c) = degrees.into().to_radians().sin_cos();
        Transform::new(c, s, -s, c, 0.0, 0.0)
    }

    /// A rotation by `degrees` around the point `(cx, cy)`.
    pub fn rotate_around(degrees: impl Into<f64>, cx: impl Into<f64>, cy: impl Into<f64>) -> Self {
        let (cx, cy) = (cx.into(), cy.into());
        Transform::translate(cx, cy) * Transform::rotate(degrees) * Transform::translate(-cx, -cy)
    }

    /// A horizontal skew by `degrees`.
    pub fn skew_x(degrees: impl Into<f64>) -> Self {
        Transform::new(1.0, 0.0, degrees.into().to_radians().tan(), 1.0, 0.0, 0.0)
    }

    /// A vertical skew by `degrees`.
    pub fn skew_y(degrees: impl Into<f64>) -> Self {
        Transform::new(1.0, degrees.into().to_radians().tan(), 0.0, 1.0, 0.0, 0.0)
    }

    /// Maps the unit square onto `rect` (used for `objectBoundingBox` units).
    #[must_use]
    pub fn from_bbox(rect: Rect) -> Self {
        Transform::new(rect.width(), 0.0, 0.0, rect.height(), rect.x0, rect.y0)
    }

    /// Applies the transform to a point (computed in `f64`).
    #[inline]
    #[must_use]
    pub fn apply(&self, p: Point) -> Point {
        let (x, y) = (p.x as f64, p.y as f64);
        Point::new(
            (self.a * x + self.c * y + self.e) as f32,
            (self.b * x + self.d * y + self.f) as f32,
        )
    }

    /// Applies only the linear part (no translation) to a vector.
    #[inline]
    #[must_use]
    pub fn apply_vector(&self, v: Point) -> Point {
        let (x, y) = (v.x as f64, v.y as f64);
        Point::new((self.a * x + self.c * y) as f32, (self.b * x + self.d * y) as f32)
    }

    /// The determinant of the linear part.
    #[must_use]
    pub fn determinant(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    /// Returns `true` if this is (numerically) the identity.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }

    /// Returns `true` if all components are finite and the transform is invertible.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        [self.a, self.b, self.c, self.d, self.e, self.f]
            .iter()
            .all(|v| v.is_finite())
            && self.determinant().abs() > 1e-12
    }

    /// The inverse transform, or `None` if the transform is singular.
    #[must_use]
    pub fn invert(&self) -> Option<Transform> {
        let det = self.determinant();
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv = 1.0 / det;
        let Transform { a, b, c, d, e, f } = *self;
        let t = Transform::new(
            d * inv,
            -b * inv,
            -c * inv,
            a * inv,
            (c * f - d * e) * inv,
            (b * e - a * f) * inv,
        );
        [t.a, t.b, t.c, t.d, t.e, t.f]
            .iter()
            .all(|v| v.is_finite())
            .then_some(t)
    }

    /// An upper bound of how much the transform scales lengths
    /// (the largest axis scale). Used to convert device-space flattening
    /// tolerances into user space.
    #[must_use]
    pub fn max_scale(&self) -> f32 {
        let sx = (self.a * self.a + self.b * self.b).sqrt();
        let sy = (self.c * self.c + self.d * self.d).sqrt();
        sx.max(sy) as f32
    }

    /// Parses an SVG `transform` attribute value. Returns `None` if the
    /// value is malformed (per SVG, a malformed attribute is ignored).
    ///
    /// Both SVG syntax (`rotate(45 10 10)`) and CSS syntax
    /// (`rotate(45deg) translateX(10px)`, angle units `deg`/`rad`/`grad`/
    /// `turn`, the `none` keyword) are accepted.
    #[must_use]
    pub fn parse(s: &str) -> Option<Transform> {
        if s.trim() == "none" {
            return Some(Transform::IDENTITY);
        }
        let mut lex = Lexer::new(s);
        let mut result = Transform::IDENTITY;
        let mut progress = Progress::default();
        loop {
            if !progress.advanced(lex.pos) {
                return None;
            }
            lex.skip_ws_comma();
            if lex.at_end() {
                break;
            }
            let name = lex.ident();
            if name.is_empty() {
                return None;
            }
            lex.skip_ws();
            if lex.peek() != Some(b'(') {
                return None;
            }
            lex.bump();
            let mut args = [0f32; 6];
            let mut n = 0;
            lex.skip_ws();
            let mut args_progress = Progress::default();
            while lex.peek() != Some(b')') {
                if !args_progress.advanced(lex.pos) {
                    return None;
                }
                let v = lex.number()?;
                // CSS units: angles become degrees, `px` is a plain number.
                let factor = match lex.ident() {
                    "" | "px" | "deg" => 1.0,
                    "rad" => 180.0 / std::f32::consts::PI,
                    "grad" => 0.9,
                    "turn" => 360.0,
                    _ => return None,
                };
                if n >= 6 {
                    return None;
                }
                args[n] = v * factor;
                n += 1;
                lex.skip_ws_comma();
            }
            lex.bump();
            let t = match (name, n) {
                ("matrix", 6) => Transform::new(args[0], args[1], args[2], args[3], args[4], args[5]),
                ("translate", 1) => Transform::translate(args[0], 0.0),
                ("translate", 2) => Transform::translate(args[0], args[1]),
                ("scale", 1) => Transform::scale(args[0], args[0]),
                ("scale", 2) => Transform::scale(args[0], args[1]),
                ("rotate", 1) => Transform::rotate(args[0]),
                ("rotate", 3) => Transform::rotate_around(args[0], args[1], args[2]),
                ("skewX", 1) => Transform::skew_x(args[0]),
                ("skewY", 1) => Transform::skew_y(args[0]),
                ("translateX", 1) => Transform::translate(args[0], 0.0),
                ("translateY", 1) => Transform::translate(0.0, args[0]),
                ("scaleX", 1) => Transform::scale(args[0], 1.0),
                ("scaleY", 1) => Transform::scale(1.0, args[0]),
                ("skew", 1) => Transform::skew_x(args[0]),
                ("skew", 2) => Transform::skew_x(args[0]) * Transform::skew_y(args[1]),
                _ => return None,
            };
            result = result * t;
        }
        Some(result)
    }
}

impl Mul for Transform {
    type Output = Transform;

    fn mul(self, r: Transform) -> Transform {
        Transform {
            a: self.a * r.a + self.c * r.b,
            b: self.b * r.a + self.d * r.b,
            c: self.a * r.c + self.c * r.d,
            d: self.b * r.c + self.d * r.d,
            e: self.a * r.e + self.c * r.f + self.e,
            f: self.b * r.e + self.d * r.f + self.f,
        }
    }
}

/// An SVG `viewBox`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewBox {
    /// Minimum x.
    pub x: f32,
    /// Minimum y.
    pub y: f32,
    /// Width (> 0).
    pub width: f32,
    /// Height (> 0).
    pub height: f32,
}

impl ViewBox {
    /// Parses `min-x min-y width height`; width and height must be positive.
    #[must_use]
    pub fn parse(s: &str) -> Option<ViewBox> {
        let v = crate::lexer::parse_number_list(s);
        if v.len() != 4 || v[2] <= 0.0 || v[3] <= 0.0 {
            return None;
        }
        Some(ViewBox {
            x: v[0],
            y: v[1],
            width: v[2],
            height: v[3],
        })
    }
}

/// Alignment part of `preserveAspectRatio`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Align {
    /// Non-uniform scaling to fill the viewport.
    None,
    /// `xMinYMin`: align the left edge and the top edge of the view box with the viewport.
    XMinYMin,
    /// `xMidYMin`: align the horizontal center and the top edge of the view box with the viewport.
    XMidYMin,
    /// `xMaxYMin`: align the right edge and the top edge of the view box with the viewport.
    XMaxYMin,
    /// `xMinYMid`: align the left edge and the vertical middle of the view box with the viewport.
    XMinYMid,
    /// `xMidYMid` (the default): align the horizontal center and the
    /// vertical middle of the view box with the viewport.
    #[default]
    XMidYMid,
    /// `xMaxYMid`: align the right edge and the vertical middle of the view box with the viewport.
    XMaxYMid,
    /// `xMinYMax`: align the left edge and the bottom edge of the view box with the viewport.
    XMinYMax,
    /// `xMidYMax`: align the horizontal center and the bottom edge of the view box with the viewport.
    XMidYMax,
    /// `xMaxYMax`: align the right edge and the bottom edge of the view box with the viewport.
    XMaxYMax,
}

/// A parsed `preserveAspectRatio` value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct AspectRatio {
    /// Alignment.
    pub align: Align,
    /// `slice` (cover) instead of `meet` (contain).
    pub slice: bool,
}

impl AspectRatio {
    /// Parses a `preserveAspectRatio` value; malformed input yields the default (`xMidYMid meet`).
    #[must_use]
    pub fn parse(s: &str) -> AspectRatio {
        let mut it = s.split_ascii_whitespace();
        let mut first = it.next();
        if first == Some("defer") {
            first = it.next();
        }
        let align = match first {
            Some("none") => Align::None,
            Some("xMinYMin") => Align::XMinYMin,
            Some("xMidYMin") => Align::XMidYMin,
            Some("xMaxYMin") => Align::XMaxYMin,
            Some("xMinYMid") => Align::XMinYMid,
            Some("xMidYMid") => Align::XMidYMid,
            Some("xMaxYMid") => Align::XMaxYMid,
            Some("xMinYMax") => Align::XMinYMax,
            Some("xMidYMax") => Align::XMidYMax,
            Some("xMaxYMax") => Align::XMaxYMax,
            _ => return AspectRatio::default(),
        };
        let slice = it.next() == Some("slice");
        AspectRatio { align, slice }
    }
}

/// Computes the transform mapping `vb` into a `width` × `height` viewport.
#[must_use]
pub fn view_box_transform(vb: &ViewBox, ar: AspectRatio, width: f32, height: f32) -> Transform {
    let sx = width / vb.width;
    let sy = height / vb.height;
    if ar.align == Align::None {
        return Transform::scale(sx, sy) * Transform::translate(-vb.x, -vb.y);
    }
    let s = if ar.slice { sx.max(sy) } else { sx.min(sy) };
    let (fx, fy) = match ar.align {
        Align::None | Align::XMinYMin => (0.0, 0.0),
        Align::XMidYMin => (0.5, 0.0),
        Align::XMaxYMin => (1.0, 0.0),
        Align::XMinYMid => (0.0, 0.5),
        Align::XMidYMid => (0.5, 0.5),
        Align::XMaxYMid => (1.0, 0.5),
        Align::XMinYMax => (0.0, 1.0),
        Align::XMidYMax => (0.5, 1.0),
        Align::XMaxYMax => (1.0, 1.0),
    };
    let tx = (width - vb.width * s) * fx;
    let ty = (height - vb.height * s) * fy;
    Transform::translate(tx, ty) * Transform::scale(s, s) * Transform::translate(-vb.x, -vb.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Point, b: Point) -> bool {
        (a.x - b.x).abs() < 1e-4 && (a.y - b.y).abs() < 1e-4
    }

    #[test]
    fn parse_and_apply() {
        let t = Transform::parse("translate(10, 20) scale(2)").unwrap();
        assert!(close(t.apply(Point::new(1.0, 1.0)), Point::new(12.0, 22.0)));
        let r = Transform::parse("rotate(90)").unwrap();
        assert!(close(r.apply(Point::new(1.0, 0.0)), Point::new(0.0, 1.0)));
        let r = Transform::parse("rotate(180 5 5)").unwrap();
        assert!(close(r.apply(Point::new(0.0, 0.0)), Point::new(10.0, 10.0)));
        let m = Transform::parse("matrix(1,0,0,1,3,4)").unwrap();
        assert!(close(m.apply(Point::new(0.0, 0.0)), Point::new(3.0, 4.0)));
        let s = Transform::parse("skewX(45)").unwrap();
        assert!(close(s.apply(Point::new(0.0, 1.0)), Point::new(1.0, 1.0)));
        let s = Transform::parse("skewY(45)").unwrap();
        assert!(close(s.apply(Point::new(1.0, 0.0)), Point::new(1.0, 1.0)));
        assert_eq!(Transform::parse(""), Some(Transform::IDENTITY));
        assert_eq!(Transform::parse("none"), Some(Transform::IDENTITY));
        // CSS syntax and units.
        let t = Transform::parse("translateX(10px) rotate(0.25turn)").unwrap();
        assert!(close(t.apply(Point::new(1.0, 0.0)), Point::new(10.0, 1.0)));
        let t = Transform::parse("rotate(3.14159265rad)").unwrap();
        assert!(close(t.apply(Point::new(1.0, 0.0)), Point::new(-1.0, 0.0)));
        assert!(Transform::parse("rotate(1em)").is_none());
    }

    #[test]
    fn malformed() {
        assert!(Transform::parse("translate(1").is_none());
        assert!(Transform::parse("bogus(1)").is_none());
        assert!(Transform::parse("scale(1,2,3)").is_none());
        assert!(Transform::parse("matrix(1 2 3 4 5 6 7)").is_none());
    }

    #[test]
    fn view_box_mapping() {
        let vb = ViewBox::parse("0 0 10 20").unwrap();
        let t = view_box_transform(&vb, AspectRatio::default(), 100.0, 100.0);
        // meet: scale 5, centered horizontally (25px margin).
        assert!(close(t.apply(Point::new(0.0, 0.0)), Point::new(25.0, 0.0)));
        assert!(close(t.apply(Point::new(10.0, 20.0)), Point::new(75.0, 100.0)));
        let t = view_box_transform(&vb, AspectRatio::parse("xMinYMin slice"), 100.0, 100.0);
        assert!(close(t.apply(Point::new(10.0, 20.0)), Point::new(100.0, 200.0)));
        let t = view_box_transform(&vb, AspectRatio::parse("none"), 100.0, 100.0);
        assert!(close(t.apply(Point::new(10.0, 20.0)), Point::new(100.0, 100.0)));
        assert!(ViewBox::parse("0 0 -1 5").is_none());
    }

    #[test]
    fn inverse() {
        let t = Transform::parse("translate(3 4) rotate(30) scale(2 3) skewX(10)").unwrap();
        let i = t.invert().unwrap();
        let p = Point::new(7.0, -2.0);
        assert!(close(i.apply(t.apply(p)), p));
        assert!(Transform::scale(0.0, 1.0).invert().is_none());
    }
}
