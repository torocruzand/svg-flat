//! CSS matching budgets: attribute, id and class tests used to be
//! linear scans over up to 1024 attributes charged as one unit of
//! `max_css_work`, so a 64 KB `.svgz` took a 17 s parse that no flag could
//! cancel. Wide elements now carry a sorted attribute index, `id` and
//! `class` are read once per element, and every attribute lookup is charged
//! by the names it compares.

mod common;

use common::timed;
use std::fmt::Write as _;
use std::time::Instant;
use svg_flat::{Color, ParseOptions, SvgDocument, SvgError};

fn data(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
    std::fs::read(path).unwrap()
}

/// `elements` `<g>`s with `attrs` attributes each, styled by `rules` rules
/// of 256 missing attribute tests (`:not([q9999] ×16) ×16`), the most
/// expensive attribute-selector shape measured.
fn attr_scan_doc(elements: usize, attrs: usize, rules: usize) -> String {
    let list = ["[q9999]"; 16].join(",");
    let sel = format!(":not({list})").repeat(16);
    let mut s = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>"#);
    for _ in 0..rules {
        let _ = writeln!(s, "{sel} {{fill:red}}");
    }
    s.push_str("</style>");
    let names: String = (0..attrs).map(|i| format!(r#" q{i:04}="""#)).collect();
    for _ in 0..elements {
        let _ = write!(s, "<g{names}/>");
    }
    s.push_str("</svg>");
    s
}

/// The worst shape found: 1000 elements with 1000 attributes and 40 rules,
/// a 64 KB `.svgz` whose matching once took 17.3 s. It must stay within
/// the default budget or report it, in well under a second of matching in
/// release builds.
#[test]
fn wide_attribute_scans_stay_within_the_css_budget() {
    let bytes = data("tests/data/amplification/cssattr_1000_40.svgz");
    let t = Instant::now();
    let r = timed(|| SvgDocument::from_bytes(&bytes));
    let elapsed = t.elapsed();
    assert!(
        r.is_ok() || matches!(r, Err(SvgError::StyleTooComplex { .. })),
        "{:?}",
        r.err()
    );
    if !cfg!(debug_assertions) {
        // Generous against load; the unfixed parse took 17 s.
        assert!(elapsed.as_secs_f64() < 5.0, "took {elapsed:?}");
    }
}

/// Every lookup costs by the attributes it compares, so the same selector
/// exhausts a budget on wide elements that narrow ones fit in.
#[test]
fn attribute_lookups_are_charged_by_element_width() {
    // `<svg>`, `<style>` and the `<g>` are each tested: 257 compounds of 1
    // unit for the first two (3 and 0 attributes) and for a one-attribute `<g>`.
    let opts = ParseOptions::default().max_css_work(1_000);
    SvgDocument::parse_with_options(&attr_scan_doc(1, 1, 1), &opts).unwrap();
    // 16 attributes (a linear scan of 16 names) and 1000 attributes (a
    // binary search of 10 probes): 256 lookups of 5 and 6 units in the `<g>`.
    for attrs in [16, 1000] {
        let err = SvgDocument::parse_with_options(&attr_scan_doc(1, attrs, 1), &opts).unwrap_err();
        assert_eq!(err, SvgError::StyleTooComplex { limit: 1_000 }, "{attrs} attributes");
    }
    let opts = ParseOptions::default().max_css_work(2_100);
    for attrs in [1, 16, 1000] {
        SvgDocument::parse_with_options(&attr_scan_doc(1, attrs, 1), &opts).unwrap();
    }
}

/// Attribute, id and class selectors match wide elements exactly as they
/// match narrow ones, wherever the attribute sits.
#[test]
fn selectors_match_wide_elements() {
    let pad: String = (0..40).map(|i| format!(r#" data-p{i}="{i}""#)).collect();
    for (before, after) in [(pad.as_str(), ""), ("", pad.as_str())] {
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10"><style>
               [data-k="v"] {{ fill: #f00 }} #i {{ fill: #0f0 }} .c {{ fill: #00f }}
               rect[data-p39] {{ stroke: none }} [data-missing] {{ fill: #fff }}
               </style>
               <rect{before} data-k="v" width="10" height="10"{after}/>
               <rect{before} id="i" x="10" width="10" height="10"{after}/>
               <rect{before} class="x c" x="20" width="10" height="10"{after}/>
               <rect{before} x="30" width="10" height="10"{after}/></svg>"#
        );
        let doc = timed(|| SvgDocument::parse(&svg)).unwrap();
        let pm = doc.render_rgba(40, 10, Color::BLACK);
        let px = |x: u32| {
            let i = ((5 * pm.width() + x) * 4) as usize;
            pm.data()[i..i + 4].to_vec()
        };
        assert_eq!(px(5), [255, 0, 0, 255]);
        assert_eq!(px(15), [0, 255, 0, 255]);
        assert_eq!(px(25), [0, 0, 255, 255]);
        assert_eq!(px(35), [0, 0, 0, 255], "the default fill");
    }
}

/// The builder reads attributes of wide elements through the same
/// index, so a 1000-attribute element under a `<use>` fan-out stays cheap.
#[test]
fn wide_elements_under_use_fan_out_flatten_quickly() {
    let names: String = (0..1000).map(|i| format!(r#" q{i:04}="""#)).collect();
    let mut s = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10" height="10"><defs><rect id="r0" width="1" height="1"{names}/>"#
    );
    for i in 1..=4 {
        let uses: String = (0..10)
            .map(|_| format!(r##"<use xlink:href="#r{}"/>"##, i - 1))
            .collect();
        let _ = write!(s, r#"<g id="r{i}">{uses}</g>"#);
    }
    s.push_str(r##"</defs><use xlink:href="#r4"/></svg>"##);
    let doc = timed(|| SvgDocument::parse(&s)).unwrap();
    let scene = timed(|| doc.flatten(10, 10, Color::BLACK));
    assert_eq!(scene.commands().len(), 10_000);
}
