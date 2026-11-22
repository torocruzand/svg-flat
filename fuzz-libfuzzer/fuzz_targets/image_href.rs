//! `<image>` sources: data-URI parsing (base64, percent-encoding), the
//! PNG path, nested SVG images and the host `ImageDecoder` hook (svg-flat
//! does not decode JPEG itself; a stub decoder stands in for the host).
#![no_main]
mod common;

use libfuzzer_sys::fuzz_target;
use svg_flat::{Color, ImageDecoder, Pixmap, SvgDocument};

struct Stub;

impl ImageDecoder for Stub {
    fn decode(&self, _mime: &str, data: &[u8]) -> Option<Pixmap> {
        // Size from the payload, so decoded dimensions are fuzzer-chosen.
        let w = u32::from(*data.first()?) + 1;
        let h = u32::from(*data.get(1)?) + 1;
        Pixmap::new(w, h)
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, payload)) = data.split_first() else { return };
    let href = match mode % 4 {
        // Raw bytes as a base64 PNG.
        0 => format!("data:image/png;base64,{}", base64(payload)),
        // Raw bytes as base64 JPEG for the host decoder.
        1 => format!("data:image/jpeg;base64,{}", base64(payload)),
        // Bytes as a nested SVG document.
        2 => format!("data:image/svg+xml;base64,{}", base64(payload)),
        // The href attribute value itself (escaped for XML).
        _ => String::from_utf8_lossy(payload).replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;"),
    };
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><image width="16" height="12" preserveAspectRatio="xMidYMid slice" href="{href}"/></svg>"#
    );
    let Ok(doc) = SvgDocument::parse_with_options(&svg, &common::parse_options()) else { return };
    let opts = common::render_options().image_decoder(Some(&Stub));
    let _ = doc.render_rgba_with_options(16, 16, Color::BLACK, &opts);
});

fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}
