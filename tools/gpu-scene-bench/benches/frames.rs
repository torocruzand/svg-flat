//! Per-frame cost of flattening and rendering the same document repeatedly.

use criterion::{Criterion, criterion_group, criterion_main};
use gpu_scene_bench::cases;
use std::hint::black_box;
use svg_flat::{Color, Pixmap, RasterOptions, Rasterizer, RenderOptions, SvgDocument, VectorScene};

fn frames(c: &mut Criterion) {
    for case in cases() {
        let Ok(doc) = SvgDocument::parse(&case.svg) else {
            continue;
        };
        let n = case.size;
        c.bench_function(&format!("flatten/{}", case.name), |b| {
            b.iter(|| black_box(doc.flatten(n, n, Color::BLACK)));
        });
        let opts = RenderOptions::default();
        let mut reused = VectorScene::default();
        c.bench_function(&format!("flatten_into/{}", case.name), |b| {
            b.iter(|| doc.flatten_into(black_box(&mut reused), n, n, Color::BLACK, &opts));
        });
        let scene = doc.flatten(n, n, Color::BLACK);
        c.bench_function(&format!("render/{}", case.name), |b| {
            b.iter(|| black_box(scene.render()));
        });
        let (mut raster, mut pm) = (Rasterizer::new(), Pixmap::empty());
        c.bench_function(&format!("render_into/{}", case.name), |b| {
            b.iter(|| raster.render_into(&scene, black_box(&mut pm), &RasterOptions::default()));
        });
    }
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(30);
    targets = frames
}
criterion_main!(benches);
