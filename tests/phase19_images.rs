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
