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

/// Number of raster image draws in a flattened scene.
fn image_draws(scene: &svg_flat::VectorScene) -> usize {
    scene
        .commands()
        .iter()
        .filter(|c| matches!(c, svg_flat::SceneCommand::Image(_)))
        .count()
}

/// `n` `<image>` elements; element `i` draws PNG `pngs[i % pngs.len()]`.
fn image_doc(pngs: &[Vec<u8>], n: usize) -> SvgDocument {
    let mut s = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">"#);
    for i in 0..n {
        let png = &pngs[i % pngs.len()];
        write!(
            s,
            r#"<image width="8" height="8" href="data:image/png;base64,{}"/>"#,
            b64(png)
        )
        .unwrap();
    }
    s.push_str("</svg>");
    SvgDocument::parse(&s).unwrap()
}

/// A 64 x 64 PNG (16 KiB decoded) whose first pixel encodes `seed`.
fn png_64(seed: u8) -> Vec<u8> {
    let mut data = vec![255u8; 64 * 64 * 4];
    data[0] = seed;
    svg_flat::Pixmap::from_rgba(64, 64, data).unwrap().encode_png()
}

#[test]
fn image_byte_budget_bounds_distinct_images() {
    use svg_flat::{RenderLimits, RenderOptions};
    let pngs: Vec<Vec<u8>> = (0..8).map(png_64).collect();
    // A fresh document each time: cached images skip the decode transient.
    let flatten = |bytes: usize| {
        let doc = image_doc(&pngs, 8);
        let opts = RenderOptions::default().limits(RenderLimits::default().max_image_bytes(bytes));
        image_draws(&doc.flatten_with_options(64, 64, Color::BLACK, &opts))
    };
    assert_eq!(flatten(usize::MAX), 8);
    // Decoding needs the 16 KiB output plus the stored scanlines
    // (64 * 257 bytes) at once; each kept image retains 16 KiB. With five
    // images' worth of budget, the fourth no longer fits beside three.
    assert_eq!(flatten(5 * 16384), 3);
    assert_eq!(flatten(16384 + 64 * 257 - 1), 0);
    assert_eq!(flatten(0), 0);
}

#[test]
fn image_byte_budget_counts_one_image_once() {
    use svg_flat::{RenderLimits, RenderOptions};
    // One PNG drawn by 50 elements (and through `<use>`) costs one decode.
    let png = png_64(7);
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="64" height="64">
          <image id="a" width="8" height="8" href="data:image/png;base64,{0}"/>
          {1}
        </svg>"#,
        b64(&png),
        r##"<use href="#a"/>"##.repeat(49)
    );
    let doc = SvgDocument::parse(&svg).unwrap();
    let opts = RenderOptions::default().limits(RenderLimits::default().max_image_bytes(16384 + 64 * 257));
    assert_eq!(image_draws(&doc.flatten_with_options(64, 64, Color::BLACK, &opts)), 50);
}

fn first_image(scene: &svg_flat::VectorScene) -> std::sync::Arc<svg_flat::Pixmap> {
    scene
        .commands()
        .iter()
        .find_map(|c| match c {
            svg_flat::SceneCommand::Image(i) => Some(i.image.clone()),
            _ => None,
        })
        .unwrap()
}

#[test]
fn identical_image_data_decodes_once_per_document() {
    use svg_flat::{RenderLimits, RenderOptions};
    // 50 elements with the same href: one decode, counted once, and the
    // same pixels are reused by the next frame.
    let doc = image_doc(&[png_64(3)], 50);
    let opts = RenderOptions::default().limits(RenderLimits::default().max_image_bytes(16384 + 64 * 257));
    let a = doc.flatten_with_options(64, 64, Color::BLACK, &opts);
    let b = doc.flatten_with_options(64, 64, Color::BLACK, &opts);
    assert_eq!((image_draws(&a), image_draws(&b)), (50, 50));
    assert!(std::sync::Arc::ptr_eq(&first_image(&a), &first_image(&b)));
}

#[test]
fn refused_or_cancelled_images_are_not_cached() {
    use std::sync::atomic::AtomicBool;
    use svg_flat::{RenderLimits, RenderOptions};
    let doc = image_doc(&[png_64(9)], 2);
    let none = RenderOptions::default().limits(RenderLimits::default().max_image_bytes(0));
    assert_eq!(image_draws(&doc.flatten_with_options(64, 64, Color::BLACK, &none)), 0);
    let flag = AtomicBool::new(true);
    let cancelled = RenderOptions::default().cancel(Some(&flag));
    assert_eq!(
        image_draws(&doc.flatten_with_options(64, 64, Color::BLACK, &cancelled)),
        0
    );
    assert_eq!(image_draws(&doc.flatten(64, 64, Color::BLACK)), 2);
}

/// Audit L2: SVG images nested in a document share its decoded-image
/// budget and its element-visit budget instead of getting fresh limits.
#[test]
fn nested_svg_images_share_the_parent_budgets() {
    use svg_flat::{ParseOptions, RenderLimits, RenderOptions};
    let inner = |seed: u8| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="data:image/png;base64,{}"/></svg>"#,
            b64(&png_64(seed))
        )
    };
    let outer = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><image width="8" height="8" href="data:image/svg+xml;base64,{}"/><image x="8" width="8" height="8" href="data:image/svg+xml;base64,{}"/></svg>"#,
        b64(inner(1).as_bytes()),
        b64(inner(2).as_bytes())
    );
    // A fresh document each time: cached pixels skip the decode transient.
    let draws = |limits: RenderLimits| {
        let doc = SvgDocument::parse(&outer).unwrap();
        image_draws(&doc.flatten_with_options(64, 64, Color::BLACK, &RenderOptions::default().limits(limits)))
    };
    assert_eq!(draws(RenderLimits::default()), 2);
    // The smallest budget that draws one nested image holds one decode
    // (16 KiB of pixels plus 64 * 257 scanline bytes) and, since phase 19
    // N2, the parsed nested document: the second one finds it spent.
    let at = |bytes: usize| draws(RenderLimits::default().max_image_bytes(bytes));
    let (mut lo, mut hi) = (0usize, 1usize << 20);
    assert_eq!(at(hi), 2);
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if at(mid) >= 1 { hi = mid } else { lo = mid }
    }
    assert!(hi > 16384 + 64 * 257, "{hi}");
    assert_eq!(at(hi), 1);
    // A visit budget too small for the nested documents draws neither.
    let small = SvgDocument::parse_with_options(&outer, &ParseOptions::default().max_expanded_nodes(3)).unwrap();
    assert_eq!(image_draws(&small.flatten(64, 64, Color::BLACK)), 0);
}
