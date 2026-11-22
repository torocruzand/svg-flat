//! Raw bytes (SVG, `.svgz`, UTF-16, …) → document → vector scene.
#![no_main]
mod common;

use libfuzzer_sys::fuzz_target;
use svg_flat::{Color, SvgDocument};

fuzz_target!(|data: &[u8]| {
    let opts = common::parse_options();
    for reject_cycles in [true, false] {
        let opts = opts.clone().reject_cyclic_references(reject_cycles);
        if let Ok(doc) = SvgDocument::from_bytes_with_options(data, &opts) {
            let _ = doc.size();
            let _ = doc.try_flatten_with_options(32, 32, Color::BLACK, &common::render_options());
        }
    }
});
