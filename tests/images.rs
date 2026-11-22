//! PNG decoding against an independent encoder (every color type, bit depth,
//! filter type, palette + tRNS and Adam7 interlacing) and `<image>` rendering.

use std::fmt::Write;
mod common;

use std::time::Instant;
use svg_flat::image::decode_png;
use svg_flat::{Color, SvgDocument};

#[test]
fn png_fixtures_decode_exactly() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/png");
    let mut n = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        let png = std::fs::read(&path).unwrap();
        let expected = std::fs::read(path.with_extension("rgba")).unwrap();
        let pm = decode_png(&png).unwrap_or_else(|| panic!("{} failed to decode", path.display()));
        assert_eq!(pm.data(), expected.as_slice(), "{}", path.display());
        n += 1;
    }
    assert!(n >= 20, "only {n} fixtures");
}

#[test]
fn png_corruption_never_panics() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/png");
    let mut state = 0x1234_5678_9abc_def1u64;
    let mut rnd = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        let png = std::fs::read(&path).unwrap();
        for _ in 0..200 {
            let mut m = png.clone();
            let p = (rnd() as usize) % m.len();
            m[p] = rnd() as u8;
            let _ = decode_png(&m);
            let _ = decode_png(&png[..(rnd() as usize) % png.len()]);
        }
    }
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

#[test]
fn image_element_renders_png_and_svg() {
    // A 2x1 PNG: red | blue.
    let png = svg_flat::Pixmap::from_rgba(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])
        .unwrap()
        .encode_png();
    let inner =
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"><rect width="1" height="1" fill="lime"/></svg>"#;
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10">
          <image width="20" height="10" image-rendering="pixelated" href="data:image/png;base64,{}"/>
          <image x="20" width="10" height="10" href="data:image/svg+xml;base64,{}"/>
          <image x="30" width="10" height="10" href="https://example.com/x.png"/>
        </svg>"#,
        b64(&png),
        b64(inner.as_bytes())
    );
    let pm = SvgDocument::parse(&svg).unwrap().render_rgba(40, 10, Color::BLACK);
    let px = |x, y| pm.pixel(x, y).unwrap();
    assert_eq!(px(2, 5), Color::rgb(255, 0, 0));
    assert_eq!(px(17, 5), Color::rgb(0, 0, 255));
    assert_eq!(px(25, 5), Color::rgb(0, 255, 0));
    assert_eq!(px(35, 5).a, 0, "external images are never fetched");
}

#[test]
fn image_aspect_ratio() {
    let png = svg_flat::Pixmap::from_rgba(1, 1, vec![255, 0, 0, 255])
        .unwrap()
        .encode_png();
    // A square image in a 20x10 viewport, centred (meet): occupies x 5..15.
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><image width="20" height="10" href="data:image/png;base64,{}"/></svg>"#,
        b64(&png)
    );
    let pm = SvgDocument::parse(&svg).unwrap().render_rgba(20, 10, Color::BLACK);
    assert_eq!(pm.pixel(2, 5).unwrap().a, 0);
    assert_eq!(pm.pixel(10, 5).unwrap(), Color::rgb(255, 0, 0));
}

#[test]
fn image_bombs_and_recursion_are_bounded() {
    // A PNG declaring 100000 x 100000 pixels is rejected without allocating.
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let ihdr = [&[0u8, 1, 0x86, 0xa0, 0, 1, 0x86, 0xa0, 8, 6, 0, 0, 0][..]].concat();
    let crc = {
        let mut c = 0xFFFF_FFFFu32;
        for &b in b"IHDR".iter().chain(&ihdr) {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        c ^ 0xFFFF_FFFF
    };
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&ihdr);
    png.extend_from_slice(&crc.to_be_bytes());
    assert!(decode_png(&png).is_none());

    // SVG images nested in SVG images in SVG images: only one level renders.
    let mut doc =
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"><rect width="1" height="1"/></svg>"#.to_string();
    for _ in 0..6 {
        doc = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"><image width="1" height="1" href="data:image/svg+xml;base64,{}"/></svg>"#,
            b64(doc.as_bytes())
        );
    }
    let t = Instant::now();
    let _ = SvgDocument::parse(&doc).unwrap().render_rgba(64, 64, Color::BLACK);
    assert!(t.elapsed() < common::time_bound());

    // The same image referenced thousands of times is decoded once.
    let big = svg_flat::Pixmap::from_rgba(256, 256, vec![200; 256 * 256 * 4])
        .unwrap()
        .encode_png();
    let mut s = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><image id="i" width="1" height="1" href="data:image/png;base64,{}"/></defs>"#,
        b64(&big)
    );
    for i in 0..2000 {
        let _ = write!(s, r##"<use href="#i" x="{}" y="{}"/>"##, i % 100, i / 100);
    }
    s.push_str("</svg>");
    let t = Instant::now();
    let _ = SvgDocument::parse(&s).unwrap().render_rgba(256, 256, Color::BLACK);
    assert!(t.elapsed() < common::time_bound(), "{:?}", t.elapsed());
}

/// Distinct decoded images share one byte budget; identical `data:` URIs
/// decode once and are charged once (phase 18, C2: 24 copies of a 4096²
/// PNG in a 20 KB `.svgz` once held 1.7 GB).
#[test]
fn decoded_images_share_a_byte_budget() {
    use svg_flat::{RenderLimits, RenderOptions, SceneCommand};
    let png = |v: u8| {
        svg_flat::Pixmap::from_rgba(256, 256, vec![v; 256 * 256 * 4])
            .unwrap()
            .encode_png()
    };
    let doc_of = |pngs: &[Vec<u8>]| {
        let mut s = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">"#);
        for p in pngs {
            let _ = write!(
                s,
                r#"<image width="1" height="1" href="data:image/png;base64,{}"/>"#,
                b64(p)
            );
        }
        s.push_str("</svg>");
        SvgDocument::parse(&s).unwrap()
    };
    let images = |doc: &SvgDocument, budget: usize| {
        let opts = RenderOptions::default().limits(RenderLimits::default().max_image_bytes(budget));
        let scene = doc.flatten_with_options(10, 10, Color::BLACK, &opts);
        scene
            .commands()
            .iter()
            .filter(|c| matches!(c, SceneCommand::Image(_)))
            .count()
    };
    let one = 256 * 256 * 4;
    let distinct: Vec<Vec<u8>> = (1..=6).map(png).collect();
    let doc = doc_of(&distinct);
    assert_eq!(images(&doc, 6 * one), 6);
    assert_eq!(images(&doc, 4 * one), 4, "images past the budget are not drawn");
    assert_eq!(images(&doc, one - 1), 0);
    let same: Vec<Vec<u8>> = (0..6).map(|_| png(7)).collect();
    assert_eq!(images(&doc_of(&same), one), 6, "identical URIs are charged once");
}
