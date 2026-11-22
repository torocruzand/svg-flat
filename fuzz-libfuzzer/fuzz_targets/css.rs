//! CSS: the input is a style sheet applied to a fixed document that
//! exercises selectors (types, classes, ids, attributes, combinators,
//! pseudo-classes), and is also parsed as a single color value.
#![no_main]
mod common;

use libfuzzer_sys::fuzz_target;
use svg_flat::{Color, SvgDocument};

const DOC_HEAD: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><style>"#;
const DOC_TAIL: &str = r##"</style><defs><linearGradient id="g"><stop offset="0"/><stop offset="1"/></linearGradient></defs><g id="a" class="x y" lang="en"><rect class="x" width="8" height="8"/><circle cx="8" cy="8" r="4" style="fill:red"/><g class="y"><path d="M0 0L16 16" data-k="v"/><text x="1" y="9">t</text></g><use href="#a" x="4"/></g></svg>"##;

fuzz_target!(|data: &[u8]| {
    let Ok(css) = std::str::from_utf8(data) else { return };
    let _ = Color::parse(css);
    let _ = svg_flat::style::parse_color(css);
    if css.contains("</style") {
        return;
    }
    let svg = format!("{DOC_HEAD}{css}{DOC_TAIL}");
    let Ok(doc) = SvgDocument::parse_with_options(&svg, &common::parse_options()) else { return };
    let _ = doc.render_rgba_with_options(16, 16, Color::BLACK, &common::render_options());
});
