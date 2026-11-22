//! Parse and rasterize at a small, input-chosen size with tight limits.
#![no_main]
mod common;

use libfuzzer_sys::fuzz_target;
use svg_flat::{Color, SvgDocument};

fuzz_target!(|data: &[u8]| {
    let Some((&size, svg)) = data.split_first() else { return };
    let size = u32::from(size % 64) + 1;
    let Ok(doc) = SvgDocument::from_bytes_with_options(svg, &common::parse_options()) else { return };
    let opts = common::render_options().threads(size as usize % 3 + 1);
    let _ = doc.render_rgba_with_options(size, size, Color::rgb(9, 9, 9), &opts);
});
