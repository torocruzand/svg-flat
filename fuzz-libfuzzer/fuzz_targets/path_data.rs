//! SVG path data: parse, transform, measure, flatten and stroke.
#![no_main]
mod common;

use libfuzzer_sys::fuzz_target;
use svg_flat::{Path, Rect, StrokeStyle, Transform, stroke};

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else { return };
    let Ok(d) = std::str::from_utf8(rest) else { return };
    let path = Path::from_svg(d);
    let _ = Path::parse(d);
    let _ = path.bounds();
    let scaled = path.transform(&Transform::new(1.5, 0.25, -0.5, 2.0, 3.0, -4.0));
    let cull = Rect::from_xywh(-64.0, -64.0, 128.0, 128.0);
    let polys = scaled.flatten_culled(0.25, Some(cull));
    let mut style = StrokeStyle::new(f32::from(mode % 16) / 2.0);
    if mode & 0x80 != 0 {
        style.dash_array = [1.0, 0.5, 2.0].into();
    }
    let _ = stroke::stroke_polylines_limited(&polys, &style, 0.25, common::limits().max_path_edges);
});
