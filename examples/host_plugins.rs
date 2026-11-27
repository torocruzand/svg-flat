//! Plugs a text outliner and an image decoder into svg-flat, the two
//! extension points for what the crate deliberately does not bundle.
//!
//! ```sh
//! cargo run --release --example host_plugins -- output.png
//! ```
//!
//! Both plugins are dependency-free mocks so the example builds with the
//! library alone: `BoxFont` draws every character as a box, and `RawRgba`
//! decodes a made-up `image/x-raw-rgba` format. The `svg_flat::integration`
//! docs show the same traits implemented with `rustybuzz` + `ttf-parser`
//! and the `image` crate.

#![allow(clippy::print_stderr, reason = "example reporting to the user")]

use svg_flat::{
    Color, GlyphOutliner, ImageDecoder, Path, Pixmap, RenderOptions, SvgDocument, TextOrientation, TextOutline,
    TextRequest,
};

/// A monospace "font" of boxes: 0.6 em advance, 0.7 em cap height.
struct BoxFont;

impl GlyphOutliner for BoxFont {
    fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
        let em = req.font_size;
        // Bold text gets wider boxes, italic text is skewed (y is down).
        let stem = if req.font_weight >= 600 { 0.55 } else { 0.45 } * em;
        let skew = if req.italic { -0.2 } else { 0.0 };
        let vertical = !matches!(req.orientation, TextOrientation::Horizontal);
        let mut path = Path::new();
        let mut pen = 0.0;
        for ch in req.text.chars() {
            if !ch.is_whitespace() {
                let glyph = if vertical {
                    // Centred on x = 0, advancing down.
                    Path::rect(-stem / 2.0, pen + 0.1 * em, stem, 0.8 * em, 0.0, 0.0)
                } else {
                    Path::rect(pen + 0.05 * em, -0.7 * em, stem, 0.7 * em, 0.0, 0.0)
                };
                path.extend(&glyph.transform(&svg_flat::Transform::skew_x(skew * 45.0)));
            }
            pen += if vertical { em } else { 0.6 * em };
        }
        Some(TextOutline::new(path, pen))
    }
    // `grapheme_boundaries` and `bidi_levels` keep their defaults (every
    // `char` is a cluster, all text is left-to-right). A real host returns
    // its shaper's answers: see the `GlyphOutliner` docs.
}

/// Decodes `image/x-raw-rgba`: one byte width, one byte height, then RGBA.
struct RawRgba;

impl ImageDecoder for RawRgba {
    fn decode(&self, mime: &str, data: &[u8]) -> Option<Pixmap> {
        if mime != "image/x-raw-rgba" {
            return None; // unknown formats are skipped
        }
        let [w, h, pixels @ ..] = data else { return None };
        // A real decoder must check the declared size before allocating.
        Pixmap::from_rgba(u32::from(*w), u32::from(*h), pixels.to_vec())
    }
}

/// A 2 × 2 checkerboard (red, white / white, blue) as a `data:` URI.
const CHECKER: &str = "data:image/x-raw-rgba;base64,AgL/AAD///////////8AAP//";

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "plugins.png".into());
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="120" viewBox="0 0 320 120">
            <rect width="320" height="120" fill="#f4f4f8"/>
            <text x="16" y="44" font-size="28" fill="#223">Hello</text>
            <text x="16" y="92" font-size="28" font-weight="bold" font-style="italic" fill="#a33">svg</text>
            <text x="200" y="12" font-size="16" writing-mode="vertical-rl" fill="#363">ABC</text>
            <image x="232" y="16" width="72" height="72" image-rendering="pixelated" href="{CHECKER}"/>
        </svg>"##
    );
    let doc = SvgDocument::parse(&svg).unwrap_or_else(|e| {
        eprintln!("invalid SVG: {e}");
        std::process::exit(1);
    });
    let opts = RenderOptions::default()
        .glyph_outliner(Some(&BoxFont))
        .image_decoder(Some(&RawRgba));
    match doc.render_rgba_with_options(640, 240, Color::BLACK, &opts) {
        Ok(pixmap) => {
            std::fs::write(&out, pixmap.encode_png()).unwrap_or_else(|e| {
                eprintln!("cannot write {out}: {e}");
                std::process::exit(1);
            });
            eprintln!("wrote {out}");
        }
        Err(e) => {
            eprintln!("render failed: {e}");
            std::process::exit(1);
        }
    }
}
