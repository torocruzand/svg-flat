//! Colors, paints, lengths and CSS declaration / stylesheet parsing.

use crate::lexer::{Lexer, Progress};
use crate::num::ClampSafe as _;
use std::sync::Arc;

/// A straight (non-premultiplied) 8-bit sRGB color with alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Color {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Alpha (255 = opaque).
    pub a: u8,
}

impl Color {
    /// Opaque black.
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    /// Opaque white.
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    /// Fully transparent black.
    pub const TRANSPARENT: Color = Color::rgba(0, 0, 0, 0);

    /// An opaque color.
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Color { r, g, b, a: 255 }
    }

    /// A color with alpha.
    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Color { r, g, b, a }
    }

    /// A color from OKLab coordinates: lightness `l` in `0..=1`, `a` and
    /// `b` roughly in `-0.4..=0.4`, `alpha` in `0..=1` (as CSS `oklab()`).
    /// Colors outside sRGB are clipped per channel; a non-finite component
    /// (or one so large the conversion overflows) gives transparent black,
    /// so hostile input never draws.
    #[must_use]
    pub fn oklab(l: f32, a: f32, b: f32, alpha: f32) -> Color {
        crate::color4::oklab(l, a, b, alpha)
    }

    /// A color from OKLCh coordinates: lightness `l` in `0..=1`, chroma `c`
    /// (about `0..=0.4`), hue `h` in degrees, `alpha` in `0..=1` (as CSS
    /// `oklch()`). Clipping and non-finite input as for [`oklab`](Self::oklab).
    #[must_use]
    pub fn oklch(l: f32, c: f32, h: f32, alpha: f32) -> Color {
        crate::color4::oklch(l, c, h, alpha)
    }

    /// Returns the color with its alpha multiplied by `opacity` (0..=1).
    #[must_use]
    pub fn with_opacity(self, opacity: f32) -> Color {
        let o = if opacity.is_finite() {
            opacity.clamp_safe(0.0, 1.0)
        } else {
            1.0
        };
        Color {
            a: (self.a as f32 * o).round() as u8,
            ..self
        }
    }

    /// Parses a CSS/SVG color (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`,
    /// `rgb()`, `rgba()`, `hsl()`, `hsla()`, named colors, `transparent`).
    ///
    /// `currentColor` is not a concrete color and returns `None` here; it is
    /// handled by the paint resolver.
    ///
    /// ```
    /// use svg_flat::Color;
    ///
    /// assert_eq!(Color::parse("#f80"), Some(Color::rgb(255, 136, 0)));
    /// assert_eq!(Color::parse("rgb(0 0 255 / 50%)"), Some(Color::rgba(0, 0, 255, 128)));
    /// assert_eq!(Color::parse("rebeccapurple"), Some(Color::rgb(102, 51, 153)));
    /// assert_eq!(Color::parse("currentColor"), None);
    /// ```
    #[must_use]
    pub fn parse(s: &str) -> Option<Color> {
        parse_color(s)
    }

    fn from_u32(v: u32) -> Color {
        Color::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses a CSS color. See [`Color::parse`].
pub(crate) fn parse_color(s: &str) -> Option<Color> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        let h = hex.as_bytes();
        let mut v = [0u8; 8];
        for (i, b) in h.iter().enumerate() {
            if i >= 8 {
                return None;
            }
            v[i] = hex_val(*b)?;
        }
        return match h.len() {
            3 => Some(Color::rgb(v[0] * 17, v[1] * 17, v[2] * 17)),
            4 => Some(Color::rgba(v[0] * 17, v[1] * 17, v[2] * 17, v[3] * 17)),
            6 => Some(Color::rgb(v[0] * 16 + v[1], v[2] * 16 + v[3], v[4] * 16 + v[5])),
            8 => Some(Color::rgba(
                v[0] * 16 + v[1],
                v[2] * 16 + v[3],
                v[4] * 16 + v[5],
                v[6] * 16 + v[7],
            )),
            _ => None,
        };
    }
    let lower = s.to_ascii_lowercase();
    if let Some(open) = lower.find('(') {
        if !lower.ends_with(')') {
            return None;
        }
        let name = lower[..open].trim();
        let args = &lower[open + 1..lower.len() - 1];
        return match name {
            "rgb" | "rgba" => parse_rgb_args(args),
            "hsl" | "hsla" => parse_hsl_args(args),
            "hwb" | "lab" | "lch" | "oklab" | "oklch" | "color" => crate::color4::parse_function(name, args),
            _ => None,
        };
    }
    if lower == "transparent" {
        return Some(Color::TRANSPARENT);
    }
    NAMED_COLORS
        .binary_search_by(|(n, _)| n.cmp(&lower.as_str()))
        .ok()
        .map(|i| Color::from_u32(NAMED_COLORS[i].1))
}

/// A numeric CSS component with an optional `%`.
struct Component {
    value: f32,
    percent: bool,
}

/// Splits CSS function arguments (comma or space separated, with optional
/// `/ alpha`). Returns `None` on malformed input.
fn split_components(args: &str) -> Option<Vec<Component>> {
    let mut lex = Lexer::new(args);
    let mut out = Vec::new();
    let mut progress = Progress::default();
    loop {
        if !progress.advanced(lex.pos) || out.len() > args.len() {
            return None;
        }
        lex.skip_ws();
        if lex.at_end() {
            break;
        }
        if lex.peek() == Some(b'/') || lex.peek() == Some(b',') {
            lex.bump();
            continue;
        }
        let value = lex.number()?;
        let mut percent = false;
        if lex.peek() == Some(b'%') {
            lex.bump();
            percent = true;
        } else {
            // Allow unit-less angles like `deg`.
            let unit = lex.ident();
            if !unit.is_empty() && unit != "deg" {
                return None;
            }
        }
        out.push(Component { value, percent });
    }
    Some(out)
}

fn alpha_component(c: Option<&Component>) -> u8 {
    match c {
        None => 255,
        Some(c) => {
            let a = if c.percent { c.value / 100.0 } else { c.value };
            (a.clamp_safe(0.0, 1.0) * 255.0).round() as u8
        }
    }
}

fn parse_rgb_args(args: &str) -> Option<Color> {
    let c = split_components(args)?;
    if c.len() != 3 && c.len() != 4 {
        return None;
    }
    let ch = |c: &Component| -> u8 {
        let v = if c.percent { c.value * 2.55 } else { c.value };
        v.clamp_safe(0.0, 255.0).round() as u8
    };
    Some(Color::rgba(ch(&c[0]), ch(&c[1]), ch(&c[2]), alpha_component(c.get(3))))
}

fn parse_hsl_args(args: &str) -> Option<Color> {
    let c = split_components(args)?;
    if c.len() != 3 && c.len() != 4 {
        return None;
    }
    let h = c[0].value.rem_euclid(360.0) / 360.0;
    let s = (c[1].value / 100.0).clamp_safe(0.0, 1.0);
    let l = (c[2].value / 100.0).clamp_safe(0.0, 1.0);
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue = |mut t: f32| -> f32 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    let to8 = |v: f32| (v.clamp_safe(0.0, 1.0) * 255.0).round() as u8;
    Some(Color::rgba(
        to8(hue(h + 1.0 / 3.0)),
        to8(hue(h)),
        to8(hue(h - 1.0 / 3.0)),
        alpha_component(c.get(3)),
    ))
}

/// A specified (not yet resolved) SVG paint.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecPaint {
    None,
    Color(Color),
    CurrentColor,
    /// `url(#id)` with an optional fallback.
    Url(Arc<str>, Option<Box<SpecPaint>>),
    /// SVG 2 `context-fill`: the fill of the context element (the `<use>`
    /// or the shape a marker is drawn on). Substituted during the cascade.
    ContextFill,
    /// SVG 2 `context-stroke`.
    ContextStroke,
}

/// Extracts the target of `url(...)`, stripping quotes. Returns the raw
/// target (e.g. `#id` or an external reference) and the remaining text.
pub(crate) fn parse_url(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    let rest = s.strip_prefix("url(")?;
    let close = rest.find(')')?;
    let inner = rest[..close].trim().trim_matches(|c| c == '"' || c == '\'').trim();
    Some((inner, &rest[close + 1..]))
}

impl SpecPaint {
    pub(crate) fn parse(s: &str) -> Option<SpecPaint> {
        let s = s.trim();
        if s == "none" {
            return Some(SpecPaint::None);
        }
        if s.eq_ignore_ascii_case("currentcolor") {
            return Some(SpecPaint::CurrentColor);
        }
        if s == "context-fill" {
            return Some(SpecPaint::ContextFill);
        }
        if s == "context-stroke" {
            return Some(SpecPaint::ContextStroke);
        }
        if let Some((target, rest)) = parse_url(s) {
            let fallback = {
                let r = rest.trim();
                if r.is_empty() {
                    None
                } else {
                    SpecPaint::parse(r).map(Box::new)
                }
            };
            return Some(SpecPaint::Url(Arc::from(target), fallback));
        }
        parse_color(s).map(SpecPaint::Color)
    }
}

/// Fill rule used to decide what is "inside" a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum FillRule {
    /// Non-zero winding rule.
    #[default]
    NonZero,
    /// Even-odd rule.
    EvenOdd,
}

impl FillRule {
    pub(crate) fn parse(s: &str) -> Option<FillRule> {
        match s.trim() {
            "nonzero" => Some(FillRule::NonZero),
            "evenodd" => Some(FillRule::EvenOdd),
            _ => None,
        }
    }
}

/// Length units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Unit {
    None,
    Px,
    Em,
    Ex,
    In,
    Cm,
    Mm,
    Pt,
    Pc,
    Percent,
}

/// A CSS/SVG length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Length {
    pub value: f32,
    pub unit: Unit,
}

impl Length {
    pub(crate) const fn new(value: f32, unit: Unit) -> Self {
        Length { value, unit }
    }

    pub(crate) fn parse(s: &str) -> Option<Length> {
        let mut lex = Lexer::new(s);
        lex.skip_ws();
        let l = parse_length_lex(&mut lex)?;
        lex.skip_ws();
        if lex.at_end() { Some(l) } else { None }
    }

    /// Resolves to user units. `reference` is used for percentages.
    pub(crate) fn resolve(&self, font_size: f32, reference: f32) -> f32 {
        let v = self.value;
        match self.unit {
            Unit::None | Unit::Px => v,
            Unit::Em => v * font_size,
            Unit::Ex => v * font_size / 2.0,
            Unit::In => v * 96.0,
            Unit::Cm => v * 96.0 / 2.54,
            Unit::Mm => v * 96.0 / 25.4,
            Unit::Pt => v * 4.0 / 3.0,
            Unit::Pc => v * 16.0,
            Unit::Percent => v / 100.0 * reference,
        }
    }
}

pub(crate) fn parse_length_lex(lex: &mut Lexer<'_>) -> Option<Length> {
    let value = lex.number()?;
    if lex.peek() == Some(b'%') {
        lex.bump();
        return Some(Length::new(value, Unit::Percent));
    }
    let save = lex.pos;
    let unit = match lex.ident() {
        "" => Unit::None,
        "px" => Unit::Px,
        "em" => Unit::Em,
        "ex" => Unit::Ex,
        "in" => Unit::In,
        "cm" => Unit::Cm,
        "mm" => Unit::Mm,
        "pt" => Unit::Pt,
        "pc" => Unit::Pc,
        _ => {
            lex.pos = save;
            return None;
        }
    };
    Some(Length::new(value, unit))
}

/// Parses a list of lengths (e.g. `stroke-dasharray`).
pub(crate) fn parse_length_list(s: &str) -> Option<Vec<Length>> {
    let mut lex = Lexer::new(s);
    let mut out = Vec::new();
    let mut progress = Progress::default();
    lex.skip_ws();
    while !lex.at_end() {
        if !progress.advanced(lex.pos) || out.len() >= s.len() {
            return None;
        }
        out.push(parse_length_lex(&mut lex)?);
        lex.skip_ws_comma();
    }
    Some(out)
}

/// Parses `prop: value; prop2: value2` declarations (inline `style` or
/// a CSS rule body). Comments and `!important` are stripped.
pub(crate) fn parse_declarations(s: &str) -> Vec<(String, String, bool)> {
    let cleaned = strip_css_comments(s);
    let mut out = Vec::new();
    for decl in cleaned.split(';') {
        if let Some(colon) = decl.find(':') {
            let name = decl[..colon].trim().to_ascii_lowercase();
            let mut value = decl[colon + 1..].trim();
            let mut important = false;
            if let Some(bang) = value.rfind('!')
                && value[bang + 1..].trim().eq_ignore_ascii_case("important")
            {
                value = value[..bang].trim();
                important = true;
            }
            if !name.is_empty() && !value.is_empty() {
                out.push((name, value.to_string(), important));
            }
        }
    }
    out
}

pub(crate) fn strip_css_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Keeps only presentation properties, split into normal and
/// `!important` declarations, with later duplicates replacing earlier ones
/// (so each list holds at most one entry per property). The `font`
/// shorthand is expanded.
pub(crate) fn filter_declarations(decls: Vec<(String, String, bool)>) -> (Vec<Decl>, Vec<Decl>) {
    let mut normal: Vec<Decl> = Vec::new();
    let mut important: Vec<Decl> = Vec::new();
    let mut push = |name: &str, value: &str, imp: bool| {
        let Some(name) = presentation_name(name) else { return };
        if value.len() > MAX_PROPERTY_LEN {
            return;
        }
        let list = if imp { &mut important } else { &mut normal };
        let value: Arc<str> = Arc::from(value);
        match list.iter_mut().find(|(n, _)| *n == name) {
            Some(slot) => slot.1 = value,
            None => list.push((name, value)),
        }
    };
    for (name, value, imp) in decls {
        if name == "font" {
            if value.len() <= MAX_PROPERTY_LEN
                && let Some(parts) = expand_font_shorthand(&value)
            {
                for (n, v) in parts {
                    push(n, &v, imp);
                }
            }
        } else {
            push(&name, &value, imp);
        }
    }
    (normal, important)
}

/// Expands `font: [style] [variant] [weight] [stretch] size[/line-height] family`.
fn expand_font_shorthand(value: &str) -> Option<Vec<(&'static str, String)>> {
    let mut style = "normal";
    let mut weight = String::from("normal");
    let mut words = value.split_ascii_whitespace();
    let mut size = None;
    for w in words.by_ref() {
        match w {
            "normal" | "small-caps" | "condensed" | "expanded" | "semi-condensed" | "semi-expanded" => {}
            "italic" | "oblique" => style = if w == "italic" { "italic" } else { "oblique" },
            "bold" | "bolder" | "lighter" => weight = w.to_string(),
            _ if w.bytes().all(|b| b.is_ascii_digit()) => weight = w.to_string(),
            _ => {
                // The first other token is the size (optionally /line-height).
                size = Some(w.split('/').next().unwrap_or(w).to_string());
                break;
            }
        }
    }
    let size = size?;
    let family: Vec<&str> = words.collect();
    let family = family.join(" ");
    if family.is_empty() {
        return None;
    }
    Some(vec![
        ("font-style", style.to_string()),
        ("font-weight", weight),
        ("font-size", size),
        ("font-family", family),
    ])
}

/// Presentation values longer than this are ignored (no legitimate value
/// comes close; it bounds per-element parsing of cascaded values).
pub(crate) const MAX_PROPERTY_LEN: usize = 16 * 1024;

/// A cascaded declaration: a presentation property name (from
/// [`PRESENTATION_ATTRS`]) and a shared value. Values are reference counted
/// so cascading a long value onto many elements never copies it.
pub(crate) type Decl = (&'static str, Arc<str>);

/// Maps a property name to its static presentation-attribute name.
pub(crate) fn presentation_name(name: &str) -> Option<&'static str> {
    PRESENTATION_ATTRS
        .binary_search(&name)
        .ok()
        .map(|i| PRESENTATION_ATTRS[i])
}

/// Properties that SVG 2 defines only as CSS properties: they apply from
/// `style` attributes and stylesheets but are ignored as XML attributes.
pub(crate) const CSS_ONLY_PROPERTIES: &[&str] = &["isolation", "marker", "mix-blend-mode", "text-orientation"];

/// Names of the CSS properties SVG treats as presentation attributes.
pub(crate) const PRESENTATION_ATTRS: &[&str] = &[
    "baseline-shift",
    "clip-path",
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "direction",
    "display",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flood-color",
    "flood-opacity",
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "glyph-orientation-vertical",
    "image-rendering",
    "isolation",
    "letter-spacing",
    "lighting-color",
    "marker",
    "marker-end",
    "marker-mid",
    "marker-start",
    "mask",
    "mask-type",
    "mix-blend-mode",
    "opacity",
    "paint-order",
    "shape-rendering",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text-anchor",
    "text-decoration",
    "text-orientation",
    "transform",
    "transform-origin",
    "unicode-bidi",
    "vector-effect",
    "visibility",
    "word-spacing",
    "writing-mode",
];

/// All 148 CSS / SVG named colors, sorted by name.
pub(crate) const NAMED_COLORS: &[(&str, u32)] = &[
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aqua", 0x00ffff),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("black", 0x000000),
    ("blanchedalmond", 0xffebcd),
    ("blue", 0x0000ff),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc),
    ("crimson", 0xdc143c),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xa9a9a9),
    ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b),
    ("darkolivegreen", 0x556b2f),
    ("darkorange", 0xff8c00),
    ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000),
    ("darksalmon", 0xe9967a),
    ("darkseagreen", 0x8fbc8f),
    ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f),
    ("darkslategrey", 0x2f4f4f),
    ("darkturquoise", 0x00ced1),
    ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0),
    ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("gray", 0x808080),
    ("green", 0x008000),
    ("greenyellow", 0xadff2f),
    ("grey", 0x808080),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5),
    ("lawngreen", 0x7cfc00),
    ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080),
    ("lightcyan", 0xe0ffff),
    ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightgrey", 0xd3d3d3),
    ("lightpink", 0xffb6c1),
    ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa),
    ("lightskyblue", 0x87cefa),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("lime", 0x00ff00),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("magenta", 0xff00ff),
    ("maroon", 0x800000),
    ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd),
    ("mediumorchid", 0xba55d3),
    ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee),
    ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc),
    ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1),
    ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead),
    ("navy", 0x000080),
    ("oldlace", 0xfdf5e6),
    ("olive", 0x808000),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa),
    ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee),
    ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5),
    ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("powderblue", 0xb0e0e6),
    ("purple", 0x800080),
    ("rebeccapurple", 0x663399),
    ("red", 0xff0000),
    ("rosybrown", 0xbc8f8f),
    ("royalblue", 0x4169e1),
    ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072),
    ("sandybrown", 0xf4a460),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d),
    ("silver", 0xc0c0c0),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("teal", 0x008080),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("wheat", 0xf5deb3),
    ("white", 0xffffff),
    ("whitesmoke", 0xf5f5f5),
    ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_attrs_sorted() {
        // `presentation_name` relies on binary search.
        for w in PRESENTATION_ATTRS.windows(2) {
            assert!(w[0] < w[1], "{} !< {}", w[0], w[1]);
        }
    }

    #[test]
    fn named_colors_table() {
        assert_eq!(NAMED_COLORS.len(), 148);
        for w in NAMED_COLORS.windows(2) {
            assert!(w[0].0 < w[1].0, "{} !< {}", w[0].0, w[1].0);
        }
        for (name, _) in NAMED_COLORS {
            assert!(parse_color(name).is_some());
        }
        assert_eq!(parse_color("RebeccaPurple"), Some(Color::rgb(0x66, 0x33, 0x99)));
    }

    #[test]
    fn hex_and_functions() {
        assert_eq!(parse_color("#f00"), Some(Color::rgb(255, 0, 0)));
        assert_eq!(parse_color("#f008"), Some(Color::rgba(255, 0, 0, 0x88)));
        assert_eq!(parse_color("#00ff00"), Some(Color::rgb(0, 255, 0)));
        assert_eq!(parse_color("#0000ff80"), Some(Color::rgba(0, 0, 255, 0x80)));
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("#ggg"), None);
        assert_eq!(parse_color("rgb(255, 128, 0)"), Some(Color::rgb(255, 128, 0)));
        assert_eq!(parse_color("rgba(255,0,0,0.5)"), Some(Color::rgba(255, 0, 0, 128)));
        assert_eq!(parse_color("rgb(100%, 0%, 50%)"), Some(Color::rgb(255, 0, 128)));
        assert_eq!(parse_color("rgb(255 0 0 / 25%)"), Some(Color::rgba(255, 0, 0, 64)));
        assert_eq!(parse_color("hsl(120, 100%, 50%)"), Some(Color::rgb(0, 255, 0)));
        assert_eq!(parse_color("rgb(1,2)"), None);
        assert_eq!(parse_color("transparent"), Some(Color::TRANSPARENT));
        assert_eq!(parse_color("notacolor"), None);
    }

    #[test]
    fn paints() {
        assert_eq!(SpecPaint::parse("none"), Some(SpecPaint::None));
        assert_eq!(SpecPaint::parse("currentColor"), Some(SpecPaint::CurrentColor));
        assert_eq!(SpecPaint::parse("context-fill"), Some(SpecPaint::ContextFill));
        assert_eq!(SpecPaint::parse(" context-stroke "), Some(SpecPaint::ContextStroke));
        assert_eq!(
            SpecPaint::parse("url(#g) red"),
            Some(SpecPaint::Url(
                "#g".into(),
                Some(Box::new(SpecPaint::Color(Color::rgb(255, 0, 0))))
            ))
        );
        assert_eq!(SpecPaint::parse("url('#a')"), Some(SpecPaint::Url("#a".into(), None)));
    }

    #[test]
    fn lengths() {
        assert_eq!(Length::parse("10px").unwrap().resolve(16.0, 0.0), 10.0);
        assert_eq!(Length::parse("1in").unwrap().resolve(16.0, 0.0), 96.0);
        assert_eq!(Length::parse("2em").unwrap().resolve(10.0, 0.0), 20.0);
        assert_eq!(Length::parse("50%").unwrap().resolve(16.0, 300.0), 150.0);
        assert!(Length::parse("10 px").is_none());
        assert!(Length::parse("10foo").is_none());
        assert_eq!(parse_length_list("5, 10 15").unwrap().len(), 3);
    }

    #[test]
    fn declarations_importance_and_font() {
        let d = parse_declarations("fill: red; /* c */ stroke : blue !important;; bad; opacity: 1 ! IMPORTANT");
        assert_eq!(
            d,
            vec![
                ("fill".into(), "red".into(), false),
                ("stroke".into(), "blue".into(), true),
                ("opacity".into(), "1".into(), true)
            ]
        );
        let (normal, important) =
            filter_declarations(parse_declarations("font: italic bold 12px/30px Georgia, serif; x: y"));
        assert!(important.is_empty());
        let get = |n: &str| normal.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string());
        assert_eq!(get("font-style").as_deref(), Some("italic"));
        assert_eq!(get("font-weight").as_deref(), Some("bold"));
        assert_eq!(get("font-size").as_deref(), Some("12px"));
        assert_eq!(get("font-family").as_deref(), Some("Georgia, serif"));
    }
}
