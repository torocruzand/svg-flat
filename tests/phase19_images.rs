//! Phase 19 audit regressions for `<image>`: nested SVG documents charged
//! against the parent's budgets (N2, N9) and O(1) image lookups per `<use>`
//! instance (N5).

mod common;

use svg_flat::{Color, SvgDocument};

/// N5: an `<image>` with a long `href` under a `<use>` fan-out. Each
/// instance used to hash the whole URI again (1.95 s for 1 MB × 10⁴ in
/// release); now a node is resolved once per build.
#[test]
fn image_href_is_not_rehashed_per_use_instance() {
    // 16 MB of base64 that decodes to invalid PNG data, used 10⁴ times.
    let data = "A".repeat(16 << 20);
    let mut s = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><image id="l0" width="1" height="1" href="data:image/png;base64,{data}"/>"#
    );
    for l in 1..=4 {
        s.push_str(&format!(r#"<g id="l{l}">"#));
        for _ in 0..10 {
            s.push_str(&format!(r##"<use href="#l{}"/>"##, l - 1));
        }
        s.push_str("</g>");
    }
    s.push_str(r##"</defs><use href="#l4"/></svg>"##);
    let doc = SvgDocument::parse(&s).unwrap();
    drop(s);
    // Unfixed, this hashed 160 GB per flatten (about a minute in debug).
    common::timed(|| {
        for _ in 0..2 {
            assert!(doc.flatten(10, 10, Color::BLACK).commands().is_empty());
        }
    });
}

/// Fill commands in a flattened scene (each nested test document draws one).
fn fills(scene: &svg_flat::VectorScene) -> usize {
    scene
        .commands()
        .iter()
        .filter(|c| matches!(c, svg_flat::SceneCommand::Fill(_)))
        .count()
}

/// Ten distinct `<image>`s, each a gzipped nested SVG document holding a
/// 3 MiB attribute and one rect: 1.1 KB that inflates to 30 MiB.
fn nested_bomb() -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/images/nested-svg-distinct.svgz");
    std::fs::read(path).unwrap()
}

/// N2: distinct nested documents used to get a fresh `max_input_bytes`
/// each (a 5.3 KB file reached 666 MiB). Now they share one allowance per
/// document, a quarter of its `max_input_bytes`: here 8 MiB, which fits the
/// first 3 MiB document (a grant of half the allowance) but not the next
/// (a grant of 2.5 MiB, then less).
#[test]
fn nested_svg_images_share_one_input_allowance() {
    use svg_flat::ParseOptions;
    let doc = SvgDocument::from_bytes_with_options(&nested_bomb(), &ParseOptions::default().max_input_bytes(32 << 20))
        .unwrap();
    let frames = common::timed(|| [0; 3].map(|_| fills(&doc.flatten(10, 10, Color::BLACK))));
    // Later frames reuse the parsed document and the same images draw.
    assert_eq!(frames, [1, 1, 1]);
    // The default 16 MiB allowance holds four (grants of 8, 6.5, 5 and 3.5
    // MiB), whatever the image budget left after them.
    let doc = SvgDocument::from_bytes(&nested_bomb()).unwrap();
    assert_eq!(common::timed(|| fills(&doc.flatten(10, 10, Color::BLACK))), 4);
}

/// N2: a nested document's parsed size counts against `max_image_bytes`,
/// on every build that uses it, and its decoded text may take at most a
/// quarter of the build's remaining image bytes (the parse briefly holds
/// the text and its tree). Unfixed, every case drew all 10.
#[test]
fn nested_svg_images_count_against_max_image_bytes() {
    use svg_flat::{RenderLimits, RenderOptions};
    let doc = SvgDocument::from_bytes(&nested_bomb()).unwrap();
    let at = |mib: usize| {
        let opts = RenderOptions::default().limits(RenderLimits::default().max_image_bytes(mib << 20));
        fills(&doc.flatten_with_options(10, 10, Color::BLACK, &opts))
    };
    common::timed(|| {
        // 1 MiB: a 256 KiB grant cannot hold a 3 MiB document.
        assert_eq!(at(1), 0);
        // 20 MiB: grants of 5, 4.25 and 3.5 MiB parse three documents (3 MiB
        // charged each); the fourth gets 2.75 MiB.
        assert_eq!(at(20), 3);
        // The rest of the 16 MiB allowance went to failed grants: only the
        // three parsed documents draw, from the cache.
        assert_eq!(at(256), 3);
        // Cached documents are charged again by every build.
        assert_eq!(at(1), 0);
        assert_eq!(at(10), 3);
        assert_eq!(at(7), 2);
    });
}

/// N9: nested documents used to get a full `max_css_work` each. Now they
/// share one: each styled document takes half of what is left, and
/// documents without a `<style>` take nothing.
#[test]
fn nested_svg_images_share_max_css_work() {
    use std::fmt::Write;
    use svg_flat::ParseOptions;
    let styled = |i: usize| {
        let mut s = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>rect{{fill:red}}</style><g id="s{i}">"#
        );
        s.push_str(&r#"<rect width="1" height="1"/>"#.repeat(50));
        s + "</g></svg>"
    };
    let plain = |i: usize| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect id="p{i}" width="1" height="1"/></svg>"#
        )
    };
    // The least CSS work one styled document needs on its own.
    let parses =
        |work: usize| SvgDocument::parse_with_options(&styled(0), &ParseOptions::default().max_css_work(work)).is_ok();
    let (mut lo, mut hi) = (0usize, 1usize << 20);
    assert!(parses(hi) && !parses(lo));
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if parses(mid) { hi = mid } else { lo = mid }
    }
    let need = hi;
    let mut outer = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">"#);
    let uri = |s: String| {
        s.replace('%', "%25")
            .replace('#', "%23")
            .replace('"', "%22")
            .replace('<', "%3C")
            .replace('>', "%3E")
    };
    for i in 0..4 {
        write!(
            outer,
            r#"<image width="10" height="10" href="data:image/svg+xml,{}"/>"#,
            uri(styled(i))
        )
        .unwrap();
    }
    for i in 0..4 {
        write!(
            outer,
            r#"<image width="10" height="10" href="data:image/svg+xml,{}"/>"#,
            uri(plain(i))
        )
        .unwrap();
    }
    outer.push_str("</svg>");
    // Three documents' worth: the first styled one gets 1.5x what it needs,
    // the second 0.75x (and fails), the rest less. Unfixed, all four drew.
    let doc = SvgDocument::parse_with_options(&outer, &ParseOptions::default().max_css_work(3 * need)).unwrap();
    assert_eq!(fills(&doc.flatten(10, 10, Color::BLACK)), 50 + 4);
    let doc = SvgDocument::parse(&outer).unwrap();
    assert_eq!(fills(&doc.flatten(10, 10, Color::BLACK)), 4 * 50 + 4);
}
