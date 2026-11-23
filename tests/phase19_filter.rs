//! Phase 19 audit, finding N3 (filters): filter chains were charged against
//! `max_pixel_work` 8–9× below their cost. `feComponentTransfer` (four
//! `powf` per pixel with gamma functions) and `feColorMatrix` weighed one
//! unit like a copy, and the sRGB ↔ linearRGB conversion between primitives
//! of alternating `color-interpolation-filters` was free, so eight
//! elements with 64-primitive gamma chains took 11.6 s on ~14% of the
//! budget (a full budget projected to ~83 s). Each primitive is now
//! weighted by its measured kernel cost and every conversion is charged.
//!
//! Each test lays out eight filtered 16 × 16 squares of 1 px black and
//! white stripes in a row and gives the renderer a budget of about 2.5
//! squares at the new weights: the first square is filtered at full
//! resolution and the last one is not. At the old weights all eight fitted.
//! "Not at full resolution" covers both outcomes of an over-budget filter:
//! hidden (transparent) or retried at reduced resolution (the stripes
//! average out). Either way two neighbouring columns come out equal.

mod common;

use common::timed;
use std::fmt::Write as _;
use svg_flat::{Color, RenderLimits, RenderOptions, SvgDocument};

/// Side of one filtered square, in pixels.
const SIDE: u32 = 16;
/// Squares in the row.
const COUNT: u32 = 8;

/// Eight striped squares in a row, each filtered by `primitives`.
fn row(primitives: &str) -> SvgDocument {
    let mut s = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{SIDE}"><filter id="f" x="0" y="0" width="1" height="1">{primitives}</filter>"#,
        w = SIDE * COUNT
    );
    let stripes: String = (0..SIDE / 2).map(|j| format!("M{} 0h1v{SIDE}h-1z", 2 * j)).collect();
    for i in 0..COUNT {
        let _ = write!(
            s,
            r#"<g filter="url(#f)" transform="translate({x} 0)"><rect width="{SIDE}" height="{SIDE}"/><path d="{stripes}" fill="white"/></g>"#,
            x = i * SIDE
        );
    }
    s.push_str("</svg>");
    SvgDocument::parse(&s).unwrap()
}

/// For every square, whether it was filtered at full resolution: opaque,
/// with a white and a black column side by side at its centre.
fn sharp(doc: &SvgDocument, max_pixel_work: u64) -> Vec<bool> {
    let opts = RenderOptions::default().limits(RenderLimits::default().max_pixel_work(max_pixel_work));
    let p = timed(|| doc.render_rgba_with_options(SIDE * COUNT, SIDE, Color::BLACK, &opts)).unwrap();
    (0..COUNT)
        .map(|i| {
            let px = |x: u32| p.pixel(i * SIDE + x, SIDE / 2).unwrap_or(Color::rgba(0, 0, 0, 0));
            let (white, black) = (px(SIDE / 2), px(SIDE / 2 + 1));
            white.a > 200 && black.a > 200 && white.g > 200 && black.g < 50
        })
        .collect()
}

/// Asserts all squares are filtered at full resolution at the defaults, and
/// that a budget of `units_per_pixel × 2.5` squares stops the row before
/// its last square.
fn assert_charged(doc: &SvgDocument, units_per_pixel: u64) {
    let all = sharp(doc, RenderLimits::default().max_pixel_work);
    assert!(all.iter().all(|&s| s), "default budget: {all:?}");
    let square = units_per_pixel * u64::from(SIDE * SIDE);
    let limited = sharp(doc, square * 5 / 2);
    assert!(limited[0], "the first square fits: {limited:?}");
    assert!(
        !limited[COUNT as usize - 1],
        "the last square is over budget: {limited:?}"
    );
}

fn alternating(n: usize, primitive: impl Fn(&str) -> String) -> String {
    (0..n)
        .map(|i| primitive(if i % 2 == 0 { "sRGB" } else { "linearRGB" }))
        .collect()
}

/// The audit's `fc_gamma.svg` chain: 64 gamma transfers in alternating
/// colour spaces. Old weight 68 units per pixel, now ~770.
#[test]
fn gamma_transfer_chains_are_charged_per_channel_and_conversion() {
    let funcs = r#"<feFuncR type="gamma" exponent="0.7"/><feFuncG type="gamma" exponent="0.7"/><feFuncB type="gamma" exponent="0.7"/><feFuncA type="gamma" exponent="0.9"/>"#;
    let chain = alternating(64, |space| {
        format!(r#"<feComponentTransfer color-interpolation-filters="{space}">{funcs}</feComponentTransfer>"#)
    });
    assert_charged(&row(&chain), 770);
}

/// The audit's `fc_matrix.svg` chain: 64 hue rotations in alternating
/// colour spaces. Old weight 68 units per pixel, now ~320.
#[test]
fn color_matrix_chains_are_charged_per_conversion() {
    let chain = alternating(64, |space| {
        format!(r#"<feColorMatrix color-interpolation-filters="{space}" type="hueRotate" values="30"/>"#)
    });
    assert_charged(&row(&chain), 320);
}

/// A merge reads (and here converts) every input: 256 inputs were charged
/// as 64 units, now 6 each.
#[test]
fn merge_inputs_are_all_charged() {
    let nodes = r#"<feMergeNode in="SourceGraphic"/>"#.repeat(256);
    assert_charged(&row(&format!("<feMerge>{nodes}</feMerge>")), 1500);
}

/// Normal filters keep their headroom: a drop shadow built from blur,
/// offset, flood, composite and merge costs ~35 units per pixel, so it
/// draws under a budget of 64 per canvas pixel.
#[test]
fn ordinary_drop_shadow_still_fits() {
    let doc = SvgDocument::parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><filter id="s"><feGaussianBlur in="SourceAlpha" stdDeviation="4"/><feOffset dx="3" dy="3" result="o"/><feFlood flood-color="#000" flood-opacity="0.5"/><feComposite in2="o" operator="in"/><feMerge><feMergeNode/><feMergeNode in="SourceGraphic"/></feMerge></filter><rect x="20" y="20" width="60" height="60" fill="red" filter="url(#s)"/></svg>"##,
    )
    .unwrap();
    let opts = RenderOptions::default().limits(RenderLimits::default().max_pixel_work(256 * 256 * 64));
    let p = timed(|| doc.render_rgba_with_options(256, 256, Color::BLACK, &opts)).unwrap();
    assert_eq!(p.pixel(128, 128), Some(Color::rgb(255, 0, 0)));
}
