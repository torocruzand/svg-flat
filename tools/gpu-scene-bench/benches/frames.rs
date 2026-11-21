//! Per-frame cost of flattening and rendering the same document repeatedly.

use criterion::{Criterion, criterion_group, criterion_main};
use gpu_scene_bench::cases;
use std::hint::black_box;
use svg_flat::{Color, SvgDocument};

fn frames(c: &mut Criterion) {
    for case in cases() {
        let Ok(doc) = SvgDocument::parse(&case.svg) else {
            continue;
        };
        let n = case.size;
        c.bench_function(&format!("flatten/{}", case.name), |b| {
            b.iter(|| black_box(doc.flatten(n, n, Color::BLACK)));
        });
        let scene = doc.flatten(n, n, Color::BLACK);
        c.bench_function(&format!("render/{}", case.name), |b| {
            b.iter(|| black_box(scene.render()));
        });
    }
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(30);
    targets = frames
}
criterion_main!(benches);
