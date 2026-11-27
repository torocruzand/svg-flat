//! XML namespace interning: namespace URIs used to be copied into every
//! prefixed element and attribute name (`{uri}local`), so a 292-byte
//! `.svgz` reached 665 MB. Names now carry an interned index; these tests
//! replay the original inputs and check that foreign names still behave.
//! The parse heap itself is asserted by the unit tests in `src/xml.rs`.

mod common;

use common::timed;
use std::fmt::Write as _;
use svg_flat::{Color, SvgDocument};

fn data(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
    std::fs::read(path).unwrap()
}

fn px(pm: &svg_flat::Pixmap, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * pm.width() + x) * 4) as usize;
    let d = pm.data();
    [d[i], d[i + 1], d[i + 2], d[i + 3]]
}

/// 10 000 foreign elements bound to one 50 KB URI, gzip-compressed.
#[test]
fn foreign_elements_with_a_long_uri_parse_compactly() {
    let doc = timed(|| SvgDocument::from_bytes(&data("tests/data/amplification/ns_50k_10k.svgz"))).unwrap();
    let pm = timed(|| doc.render_rgba(10, 10, Color::BLACK));
    assert!(pm.data().iter().all(|&b| b == 0), "foreign elements draw nothing");
}

/// 4 elements with 1000 attributes each in a 100 KB namespace.
#[test]
fn foreign_attributes_with_a_long_uri_parse_compactly() {
    let doc = timed(|| SvgDocument::from_bytes(&data("tests/data/amplification/nsattr_100k_1000x4.svgz"))).unwrap();
    let pm = timed(|| doc.render_rgba(10, 10, Color::BLACK));
    assert!(pm.data().iter().all(|&b| b == 0));
}

/// Many distinct long namespaces, each declared on its own element: past
/// the intern table's bounds they share one foreign index, and nothing
/// changes for the SVG content around them.
#[test]
fn many_distinct_long_namespaces_stay_foreign() {
    let mut s = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">"#);
    let pad = "A".repeat(400);
    for i in 0..5000 {
        let _ = write!(
            s,
            r#"<p:rect xmlns:p="u:{i}{pad}" p:width="10" height="10" fill="red"/>"#
        );
    }
    s.push_str(r#"<rect width="10" height="5" fill="lime"/></svg>"#);
    let doc = timed(|| SvgDocument::parse(&s)).unwrap();
    let pm = timed(|| doc.render_rgba(10, 10, Color::BLACK));
    assert_eq!(px(&pm, 5, 2), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 5, 7)[3], 0, "foreign rects draw nothing");
}

/// A namespace URI longer than the compare cap is never SVG or XLink, even
/// when it starts with the SVG namespace.
#[test]
fn overlong_uris_are_not_svg_or_xlink() {
    let slashes = "/".repeat(600);
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:l="http://www.w3.org/1999/xlink{slashes}" width="20" height="10">
        <linearGradient id="red"><stop stop-color="red"/></linearGradient>
        <linearGradient id="a" l:href="#red"><stop stop-color="lime"/></linearGradient>
        <rect width="10" height="10" fill="url(#a)"/>
        <s:rect xmlns:s="http://www.w3.org/2000/svg{slashes}" x="10" width="10" height="10" fill="red"/></svg>"##
    );
    let doc = SvgDocument::parse(&svg).unwrap();
    let pm = doc.render_rgba(20, 10, Color::BLACK);
    assert_eq!(px(&pm, 5, 5), [0, 255, 0, 255], "`l:href` is not an XLink reference");
    assert_eq!(px(&pm, 15, 5)[3], 0, "`s:rect` is not an SVG element");
}
