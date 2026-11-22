//! CSS Color Level 4 functions: `hwb()`, `lab()`, `lch()`, `oklab()`,
//! `oklch()` and `color()` (`srgb`, `srgb-linear`, `display-p3`, `xyz`,
//! `xyz-d50`, `xyz-d65`). Out-of-gamut results are clamped to sRGB.

use crate::lexer::{Lexer, Progress, is_ws};
use crate::num::ClampSafe as _;
use crate::style::Color;

/// One numeric component: value and unit (`""`, `"%"`, or an angle unit).
#[derive(Clone, Copy, Debug)]
struct Comp {
    value: f32,
    percent: bool,
    /// Angle in degrees when an angle unit was given.
    degrees: Option<f32>,
}

/// Splits arguments into three components plus an optional alpha
/// (`a b c [/ alpha]`, commas tolerated). `none` counts as 0.
fn components(args: &str) -> Option<(Vec<Comp>, Option<Comp>)> {
    let mut lex = Lexer::new(args);
    let mut comps = Vec::new();
    let mut alpha = None;
    let mut after_slash = false;
    let mut progress = Progress::default();
    loop {
        if !progress.advanced(lex.pos) || comps.len() > args.len() {
            return None;
        }
        lex.skip_ws();
        match lex.peek() {
            None => break,
            Some(b',') => {
                lex.bump();
                continue;
            }
            Some(b'/') => {
                lex.bump();
                after_slash = true;
                continue;
            }
            _ => {}
        }
        let comp = if lex.rest().starts_with("none") {
            for _ in 0..4 {
                lex.bump();
            }
            Comp {
                value: 0.0,
                percent: false,
                degrees: None,
            }
        } else {
            let value = lex.number()?;
            let unit = if lex.peek() == Some(b'%') {
                lex.bump();
                "%"
            } else {
                lex.ident()
            };
            let degrees = match unit {
                "deg" => Some(value),
                "rad" => Some(value.to_degrees()),
                "grad" => Some(value * 0.9),
                "turn" => Some(value * 360.0),
                "" | "%" => None,
                _ => return None,
            };
            Comp {
                value,
                percent: unit == "%",
                degrees,
            }
        };
        if let Some(b) = lex.peek()
            && !(is_ws(b) || matches!(b, b',' | b'/'))
        {
            return None;
        }
        if after_slash {
            if alpha.is_some() {
                return None;
            }
            alpha = Some(comp);
        } else {
            comps.push(comp);
            if comps.len() > 3 {
                return None;
            }
        }
    }
    (comps.len() == 3).then_some((comps, alpha))
}

/// Resolves a component: percentages map to `pct_scale`, plain numbers stay.
fn num(c: Comp, pct_scale: f32) -> f32 {
    if c.percent {
        c.value / 100.0 * pct_scale
    } else {
        c.value
    }
}

fn hue(c: Comp) -> f32 {
    c.degrees.unwrap_or(c.value).rem_euclid(360.0)
}

fn alpha_u8(a: Option<Comp>) -> u8 {
    let v = a.map_or(1.0, |c| num(c, 1.0));
    (v.clamp_safe(0.0, 1.0) * 255.0).round() as u8
}

fn gamma_encode(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn gamma_decode(c: f32) -> f32 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn mul(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2])
}

const D50_TO_D65: [[f32; 3]; 3] = [
    [0.955_473_4, -0.023_098_54, 0.063_259_31],
    [-0.028_369_71, 1.009_995_5, 0.021_041_4],
    [0.012_314_002, -0.020_507_697, 1.330_366],
];
const XYZ_D65_TO_LINEAR_SRGB: [[f32; 3]; 3] = [
    [3.240_97, -1.537_383_2, -0.498_610_76],
    [-0.969_243_6, 1.875_967_5, 0.041_555_06],
    [0.055_630_08, -0.203_976_96, 1.056_971_5],
];
const LINEAR_P3_TO_XYZ_D65: [[f32; 3]; 3] = [
    [0.486_570_95, 0.265_667_7, 0.198_217_29],
    [0.228_974_56, 0.691_738_5, 0.079_286_91],
    [0.0, 0.045_113_38, 1.043_944_4],
];

fn from_linear_srgb(rgb: [f32; 3], alpha: u8) -> Option<Color> {
    let [r, g, b] = rgb.map(|c| (gamma_encode(c.clamp_safe(0.0, 1.0)) * 255.0).round());
    if !(r.is_finite() && g.is_finite() && b.is_finite()) {
        return None;
    }
    Some(Color::rgba(r as u8, g as u8, b as u8, alpha))
}

fn lab_to_xyz_d50(l: f32, a: f32, b: f32) -> [f32; 3] {
    const KAPPA: f32 = 24389.0 / 27.0;
    const EPS: f32 = 216.0 / 24389.0;
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let xr = if fx.powi(3) > EPS {
        fx.powi(3)
    } else {
        (116.0 * fx - 16.0) / KAPPA
    };
    let yr = if l > KAPPA * EPS { fy.powi(3) } else { l / KAPPA };
    let zr = if fz.powi(3) > EPS {
        fz.powi(3)
    } else {
        (116.0 * fz - 16.0) / KAPPA
    };
    [xr * 0.964_22, yr, zr * 0.825_21]
}

fn oklab_to_linear_srgb(l: f32, a: f32, b: f32) -> [f32; 3] {
    let l_ = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m_ = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s_ = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    [
        4.076_741_7 * l_ - 3.307_711_6 * m_ + 0.230_969_94 * s_,
        -1.268_438 * l_ + 2.609_757_4 * m_ - 0.341_319_38 * s_,
        -0.004_196_086 * l_ - 0.703_418_6 * m_ + 1.707_614_7 * s_,
    ]
}

/// An OKLab color clipped to sRGB; transparent black if any component is
/// not finite or the conversion overflows.
pub(crate) fn oklab(l: f32, a: f32, b: f32, alpha: f32) -> Color {
    if !(l.is_finite() && a.is_finite() && b.is_finite() && alpha.is_finite()) {
        return Color::rgba(0, 0, 0, 0);
    }
    let alpha = (alpha.clamp_safe(0.0, 1.0) * 255.0).round() as u8;
    from_linear_srgb(oklab_to_linear_srgb(l, a, b), alpha).unwrap_or(Color::rgba(0, 0, 0, 0))
}

/// An OKLCh color (hue in degrees) clipped to sRGB; see [`oklab`].
pub(crate) fn oklch(l: f32, c: f32, h: f32, alpha: f32) -> Color {
    if !(c.is_finite() && h.is_finite()) {
        return Color::rgba(0, 0, 0, 0);
    }
    let (c, h) = (c.max(0.0), h.rem_euclid(360.0).to_radians());
    oklab(l, c * h.cos(), c * h.sin(), alpha)
}

/// Parses the arguments of a Color 4 function.
pub(crate) fn parse_function(name: &str, args: &str) -> Option<Color> {
    if name == "color" {
        return parse_color_space(args);
    }
    let (c, alpha) = components(args)?;
    let a = alpha_u8(alpha);
    match name {
        "hwb" => {
            let (h, mut w, mut bl) = (hue(c[0]), num(c[1], 1.0), num(c[2], 1.0));
            w = w.clamp_safe(0.0, 1.0);
            bl = bl.clamp_safe(0.0, 1.0);
            if w + bl >= 1.0 {
                let g = (w / (w + bl) * 255.0).round() as u8;
                return Some(Color::rgba(g, g, g, a));
            }
            let pure = crate::style::parse_color(&format!("hsl({h} 100% 50%)"))?;
            let f = |v: u8| ((v as f32 / 255.0 * (1.0 - w - bl) + w) * 255.0).round() as u8;
            Some(Color::rgba(f(pure.r), f(pure.g), f(pure.b), a))
        }
        "lab" => {
            let xyz = lab_to_xyz_d50(num(c[0], 100.0), num(c[1], 125.0), num(c[2], 125.0));
            from_linear_srgb(mul(&XYZ_D65_TO_LINEAR_SRGB, mul(&D50_TO_D65, xyz)), a)
        }
        "lch" => {
            let (l, ch, h) = (num(c[0], 100.0), num(c[1], 150.0).max(0.0), hue(c[2]).to_radians());
            let xyz = lab_to_xyz_d50(l, ch * h.cos(), ch * h.sin());
            from_linear_srgb(mul(&XYZ_D65_TO_LINEAR_SRGB, mul(&D50_TO_D65, xyz)), a)
        }
        "oklab" => from_linear_srgb(oklab_to_linear_srgb(num(c[0], 1.0), num(c[1], 0.4), num(c[2], 0.4)), a),
        "oklch" => {
            let (l, ch, h) = (num(c[0], 1.0), num(c[1], 0.4).max(0.0), hue(c[2]).to_radians());
            from_linear_srgb(oklab_to_linear_srgb(l, ch * h.cos(), ch * h.sin()), a)
        }
        _ => None,
    }
}

fn parse_color_space(args: &str) -> Option<Color> {
    let args = args.trim_start();
    let end = args.find(|c: char| c.is_ascii_whitespace())?;
    let (space, rest) = (&args[..end], &args[end..]);
    let (c, alpha) = components(rest)?;
    let a = alpha_u8(alpha);
    let v = [num(c[0], 1.0), num(c[1], 1.0), num(c[2], 1.0)];
    let linear = match space {
        "srgb" => v.map(gamma_decode),
        "srgb-linear" => v,
        "display-p3" => mul(&XYZ_D65_TO_LINEAR_SRGB, mul(&LINEAR_P3_TO_XYZ_D65, v.map(gamma_decode))),
        "xyz" | "xyz-d65" => mul(&XYZ_D65_TO_LINEAR_SRGB, v),
        "xyz-d50" => mul(&XYZ_D65_TO_LINEAR_SRGB, mul(&D50_TO_D65, v)),
        _ => return None,
    };
    from_linear_srgb(linear, a)
}

#[cfg(test)]
mod tests {
    use crate::style::{Color, parse_color};

    fn near(a: Color, b: Color) -> bool {
        a.r.abs_diff(b.r) <= 2 && a.g.abs_diff(b.g) <= 2 && a.b.abs_diff(b.b) <= 2 && a.a.abs_diff(b.a) <= 1
    }

    #[test]
    fn color4_functions() {
        let red = Color::rgb(255, 0, 0);
        assert!(near(parse_color("hwb(0 0% 0%)").unwrap(), red));
        assert!(near(parse_color("hwb(0 50% 50%)").unwrap(), Color::rgb(128, 128, 128)));
        assert!(near(
            parse_color("hwb(120deg 0% 0% / 0.5)").unwrap(),
            Color::rgba(0, 255, 0, 128)
        ));
        // Reference values from CSS Color 4.
        assert!(near(parse_color("lab(54.29 80.82 69.88)").unwrap(), red));
        assert!(near(parse_color("lch(54.29 106.84 40.85)").unwrap(), red));
        assert!(near(parse_color("oklab(0.628 0.2249 0.1258)").unwrap(), red));
        assert!(near(parse_color("oklch(62.8% 0.2577 29.23)").unwrap(), red));
        assert!(near(parse_color("oklch(1 0 none)").unwrap(), Color::rgb(255, 255, 255)));
        assert_eq!(
            Color::oklab(0.628, 0.2249, 0.1258, 1.0),
            parse_color("oklab(0.628 0.2249 0.1258)").unwrap()
        );
        assert_eq!(
            Color::oklch(0.628, 0.2577, 29.23, 0.5),
            parse_color("oklch(62.8% 0.2577 29.23 / 0.5)").unwrap()
        );
        assert!(near(Color::oklch(0.628, 0.2577, 29.23 + 3600.0, 1.0), red));
        assert_eq!(Color::oklch(2.0, 0.0, 0.0, 7.0), Color::rgb(255, 255, 255), "clipped");
        let clear = Color::rgba(0, 0, 0, 0);
        for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(Color::oklab(v, 0.0, 0.0, 1.0), clear);
            assert_eq!(Color::oklab(0.5, v, 0.0, 1.0), clear);
            assert_eq!(Color::oklab(0.5, 0.0, 0.0, v), clear);
            assert_eq!(Color::oklch(0.5, v, 0.0, 1.0), clear);
            assert_eq!(Color::oklch(0.5, 0.1, v, 1.0), clear);
        }
        assert_eq!(Color::oklab(1e30, 1e30, -1e30, 1.0), clear, "overflow is not a color");
        assert!(near(parse_color("color(srgb 1 0 0)").unwrap(), red));
        assert!(near(
            parse_color("color(srgb-linear 0.2140 0.2140 0.2140)").unwrap(),
            Color::rgb(128, 128, 128)
        ));
        assert!(near(
            parse_color("color(display-p3 1 1 1 / 50%)").unwrap(),
            Color::rgba(255, 255, 255, 128)
        ));
        assert!(parse_color("lab(1 2)").is_none());
        assert!(parse_color("color(rec2020 1 0 0)").is_none());
        assert!(parse_color("oklch(1 2 3 4)").is_none());
        assert!(parse_color("lab(NaN 0 0)").is_none());
    }
}
