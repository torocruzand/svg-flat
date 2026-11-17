//! Colors, paints, lengths and CSS declaration / stylesheet parsing.

use crate::lexer::{Lexer, is_ws};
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
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Color { r, g, b, a: 255 }
    }

    /// A color with alpha.
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Color { r, g, b, a }
    }

    /// Returns the color with its alpha multiplied by `opacity` (0..=1).
    pub fn with_opacity(self, opacity: f32) -> Color {
        let o = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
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
pub fn parse_color(s: &str) -> Option<Color> {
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
    loop {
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
            (a.clamp(0.0, 1.0) * 255.0).round() as u8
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
        v.clamp(0.0, 255.0).round() as u8
    };
    Some(Color::rgba(ch(&c[0]), ch(&c[1]), ch(&c[2]), alpha_component(c.get(3))))
}

fn parse_hsl_args(args: &str) -> Option<Color> {
    let c = split_components(args)?;
    if c.len() != 3 && c.len() != 4 {
        return None;
    }
    let h = c[0].value.rem_euclid(360.0) / 360.0;
    let s = (c[1].value / 100.0).clamp(0.0, 1.0);
    let l = (c[2].value / 100.0).clamp(0.0, 1.0);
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
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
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
    lex.skip_ws();
    while !lex.at_end() {
        out.push(parse_length_lex(&mut lex)?);
        lex.skip_ws_comma();
    }
    Some(out)
}

/// Parses `prop: value; prop2: value2` declarations (inline `style` or
/// a CSS rule body). Comments and `!important` are stripped.
pub(crate) fn parse_declarations(s: &str) -> Vec<(String, String)> {
    let cleaned = strip_css_comments(s);
    let mut out = Vec::new();
    for decl in cleaned.split(';') {
        if let Some(colon) = decl.find(':') {
            let name = decl[..colon].trim().to_ascii_lowercase();
            let mut value = decl[colon + 1..].trim();
            if let Some(v) = value.strip_suffix("!important") {
                value = v.trim();
            }
            if !name.is_empty() && !value.is_empty() {
                out.push((name, value.to_string()));
            }
        }
    }
    out
}

fn strip_css_comments(s: &str) -> String {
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

/// A simple compound CSS selector: `tag`, `*`, `.class`, `#id`, or a
/// combination like `path.icon#a`. Combinators and pseudo-classes are not
/// supported (rules using them are skipped).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Selector {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
}

impl Selector {
    fn parse(s: &str) -> Option<Selector> {
        let s = s.trim();
        if s.is_empty()
            || s.bytes()
                .any(|b| is_ws(b) || matches!(b, b'>' | b'+' | b'~' | b':' | b'[' | b'('))
        {
            return None;
        }
        let mut sel = Selector {
            tag: None,
            id: None,
            classes: Vec::new(),
        };
        let mut i = 0;
        let b = s.as_bytes();
        let read_name = |i: &mut usize| -> &str {
            let start = *i;
            while *i < b.len() && !matches!(b[*i], b'.' | b'#') {
                *i += 1;
            }
            &s[start..*i]
        };
        if b[0] == b'*' {
            i = 1;
        } else if b[0] != b'.' && b[0] != b'#' {
            let name = read_name(&mut i);
            sel.tag = Some(name.to_string());
        }
        while i < b.len() {
            let kind = b[i];
            i += 1;
            let name = read_name(&mut i);
            if name.is_empty() {
                return None;
            }
            match kind {
                b'.' => sel.classes.push(name.to_string()),
                b'#' => sel.id = Some(name.to_string()),
                _ => return None,
            }
        }
        Some(sel)
    }

    /// Specificity as (ids, classes, tags).
    pub(crate) fn specificity(&self) -> (u32, u32, u32) {
        (
            self.id.is_some() as u32,
            self.classes.len() as u32,
            self.tag.is_some() as u32,
        )
    }

    /// Like [`matches`](Self::matches) with the element's classes given as
    /// a sorted, deduplicated list (O(log n) per selector class).
    pub(crate) fn matches_sorted(&self, tag: &str, id: Option<&str>, classes: &[&str]) -> bool {
        if self.tag.as_deref().is_some_and(|t| t != tag) {
            return false;
        }
        if self.id.as_deref().is_some_and(|i| id != Some(i)) {
            return false;
        }
        self.classes.iter().all(|c| classes.binary_search(&c.as_str()).is_ok())
    }

    #[cfg(test)]
    pub(crate) fn matches(&self, tag: &str, id: Option<&str>, classes: &str) -> bool {
        if let Some(t) = &self.tag
            && t != tag
        {
            return false;
        }
        if let Some(i) = &self.id
            && id != Some(i.as_str())
        {
            return false;
        }
        self.classes
            .iter()
            .all(|c| classes.split_ascii_whitespace().any(|x| x == c))
    }
}

/// A CSS rule with a single selector (selector lists are split).
#[derive(Clone, Debug)]
pub(crate) struct CssRule {
    pub selector: Selector,
    /// Declarations (presentation properties only, last one wins), shared
    /// by every selector of a selector list.
    pub declarations: Arc<[Decl]>,
    pub order: usize,
}

/// Keeps only presentation properties, with later duplicates replacing
/// earlier ones (so a block holds at most one entry per property).
pub(crate) fn filter_declarations(decls: Vec<(String, String)>) -> Vec<Decl> {
    let mut out: Vec<Decl> = Vec::new();
    for (name, value) in decls {
        let Some(name) = presentation_name(&name) else { continue };
        if value.len() > MAX_PROPERTY_LEN {
            continue;
        }
        let value: Arc<str> = Arc::from(value.as_str());
        match out.iter_mut().find(|(n, _)| *n == name) {
            Some(slot) => slot.1 = value,
            None => out.push((name, value)),
        }
    }
    out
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

/// Parses a stylesheet into simple rules. At-rules are skipped.
pub(crate) fn parse_stylesheet(css: &str, out: &mut Vec<CssRule>) {
    let css = strip_css_comments(css);
    let mut rest = css.as_str();
    while let Some(open) = rest.find('{') {
        let prelude = rest[..open].trim();
        // Find the matching close brace (nested blocks for at-rules).
        let mut depth = 0usize;
        let mut close = None;
        for (i, ch) in rest[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            break;
        };
        let body = &rest[open + 1..close];
        if !prelude.starts_with('@') {
            let decls: Arc<[Decl]> = filter_declarations(parse_declarations(body)).into();
            if !decls.is_empty() {
                for sel in prelude.split(',') {
                    if let Some(selector) = Selector::parse(sel) {
                        let order = out.len();
                        out.push(CssRule {
                            selector,
                            declarations: Arc::clone(&decls),
                            order,
                        });
                    }
                }
            }
        }
        rest = &rest[close + 1..];
    }
}

/// Names of the CSS properties SVG treats as presentation attributes.
pub(crate) const PRESENTATION_ATTRS: &[&str] = &[
    "clip-path",
    "clip-rule",
    "color",
    "display",
    "fill",
    "fill-opacity",
    "fill-rule",
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "isolation",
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
    "vector-effect",
    "visibility",
];

/// All 148 CSS / SVG named colors, sorted by name.
pub const NAMED_COLORS: &[(&str, u32)] = &[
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
    fn declarations_and_css() {
        let d = parse_declarations("fill: red; /* c */ stroke : blue !important;; bad");
        assert_eq!(d, vec![("fill".into(), "red".into()), ("stroke".into(), "blue".into())]);
        let mut rules = Vec::new();
        parse_stylesheet(
            ".a, path#x { fill: red } @media print { .a { fill: blue } } g > p { x: y }",
            &mut rules,
        );
        assert_eq!(rules.len(), 2);
        assert!(rules[0].selector.matches("rect", None, "b a"));
        assert!(rules[1].selector.matches("path", Some("x"), ""));
        assert!(!rules[1].selector.matches("rect", Some("x"), ""));
        assert_eq!(rules[1].selector.specificity(), (1, 0, 1));
    }
}
