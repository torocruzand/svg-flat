//! Allocation report: heap allocations and bytes per steady-state frame.
//!
//! ```sh
//! cargo run --release
//! ```

use gpu_scene_bench::cases;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;
use std::hint::black_box;
use svg_flat::{Color, Pixmap, RasterOptions, Rasterizer, RenderOptions, SvgDocument, VectorScene};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// Runs `f` twice to warm caches, then reports the allocations of a third run.
fn measure(label: &str, mut f: impl FnMut()) {
    f();
    f();
    let region = Region::new(GLOBAL);
    f();
    let s = region.change();
    println!(
        "| {label} | {} | {} | {} |",
        s.allocations + s.reallocations,
        s.bytes_allocated,
        s.bytes_allocated as isize - s.bytes_deallocated as isize
    );
}

fn main() {
    println!("| frame | allocations | bytes allocated | net bytes |");
    println!("|---|---:|---:|---:|");
    for case in cases() {
        let Ok(doc) = SvgDocument::parse(&case.svg) else {
            continue;
        };
        let n = case.size;
        measure(&format!("flatten/{}", case.name), || {
            black_box(doc.flatten(n, n, Color::BLACK));
        });
        let mut reused = VectorScene::default();
        measure(&format!("flatten_into/{}", case.name), || {
            doc.flatten_into(&mut reused, n, n, Color::BLACK, &RenderOptions::default());
        });
        let scene = doc.flatten(n, n, Color::BLACK);
        measure(&format!("render/{}", case.name), || {
            black_box(scene.render());
        });
        let (mut raster, mut pm) = (Rasterizer::new(), Pixmap::empty());
        measure(&format!("render_into/{}", case.name), || {
            let _ = raster.render_into(&scene, &mut pm, &RasterOptions::default());
        });
    }
}
