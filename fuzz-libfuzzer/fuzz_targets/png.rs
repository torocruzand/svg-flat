//! The hardened PNG decoder (zlib/inflate, filters, palettes, tRNS).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = svg_flat::image::decode_png(data);
});
