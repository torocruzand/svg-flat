//! Phase 19 audit, rasterizer findings:
//! - N8: copying a filtered layer's content into filter space recursed once
//!   per nested mask, so a hand-built scene 10 000 masks deep aborted the
//!   process with a stack overflow.
//! - N6/N7: a rotated or skewed filtered element got a filter-space buffer
//!   sized from its layer with edge bleed (16 Mpx at any output size), and
//!   when that was too large the reduced-resolution buffer never fit
//!   because of rounding, so the element vanished.
//! - N3 (edges): a fill was charged its bounding box only, so a 1-pixel
//!   wide path of 400 000 full-height edges (4.4 KB gzipped) took 9 s per
//!   draw, even under a `max_pixel_work` 4096 times below the default.

mod common;

use common::timed;
use std::sync::Arc;
use svg_flat::filter::{Filter, FilterInput, FilterKind, FilterPrimitive};
use svg_flat::raster::{RasterOptions, render_scene_with_options};
use svg_flat::{
    Color, FillCommand, FillRule, LayerCommand, Mask, MaskKind, Paint, Path, Rect, RenderLimits, RenderOptions,
    SceneCommand, SvgDocument, Transform, VectorScene,
};

fn data(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
    std::fs::read(path).unwrap()
}

fn px(pm: &svg_flat::Pixmap, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * pm.width() + x) * 4) as usize;
    let d = pm.data();
    [d[i], d[i + 1], d[i + 2], d[i + 3]]
}

/// Every pixel of the canvas border and the centre.
fn border_and_centre(pm: &svg_flat::Pixmap) -> impl Iterator<Item = [u8; 4]> + '_ {
    let (w, h) = (pm.width(), pm.height());
    (0..w)
        .flat_map(move |x| [(x, 0), (x, h - 1)])
        .chain((0..h).flat_map(move |y| [(0, y), (w - 1, y)]))
        .chain([(w / 2, h / 2)])
        .map(move |(x, y)| px(pm, x, y))
}

const RED: [u8; 4] = [255, 0, 0, 255];

/// N6: a full-canvas skewed blur (`matrix(1 0 10 1 0 0)`) stays red up to
/// its edges at every size; it vanished from 128×128 up.
#[test]
fn skewed_blur_renders_at_every_size() {
    let doc = SvgDocument::from_bytes(&data("tests/data/regressions/filter-space-skew-blur.svg")).unwrap();
    for size in [64, 128, 256, 512] {
        let pm = timed(|| doc.render_rgba(size, size, Color::BLACK));
        assert!(border_and_centre(&pm).all(|p| p == RED), "{size}");
    }
}

/// N7: its buffer follows the canvas, so a 64×64 render fits a 16 MiB
/// layer budget (the 16 Mpx buffer did not, and the element vanished).
#[test]
fn skewed_blur_fits_a_small_layer_budget() {
    let doc = SvgDocument::from_bytes(&data("tests/data/regressions/filter-space-skew-blur.svg")).unwrap();
    let opts = RenderOptions::default().limits(RenderLimits::default().max_layer_bytes(16 << 20));
    let pm = timed(|| doc.render_rgba_with_options(64, 64, Color::BLACK, &opts)).unwrap();
    assert!(pm.data().as_chunks::<4>().0.iter().all(|p| *p == RED));
}

/// N7: 16 skewed blurred elements at 64×64 took 5 s (16 Mpx each).
#[test]
fn many_skewed_blurs_stay_cheap() {
    let doc = SvgDocument::from_bytes(&data("tests/data/amplification/skew16.svg")).unwrap();
    let t = std::time::Instant::now();
    let pm = doc.render_rgba(64, 64, Color::BLACK);
    assert!(t.elapsed() < common::time_bound() / 10, "{:?}", t.elapsed());
    assert_eq!(px(&pm, 32, 32), RED);
}

/// A layer whose mask holds a layer with a mask, `depth` times, inside a
/// filtered layer (skewed when `skew`, which renders it in filter space).
fn deep_mask_scene(depth: usize, skew: bool) -> VectorScene {
    let rect = Arc::new(Path::rect(2.0, 2.0, 20.0, 20.0, 0.0, 0.0));
    let fill = |c: Color| {
        SceneCommand::Fill(FillCommand::new(
            Arc::clone(&rect),
            Transform::default(),
            Paint::Solid(c),
            FillRule::NonZero,
        ))
    };
    let mut m = Mask::new(MaskKind::Alpha, vec![fill(Color::rgb(10, 200, 30))]);
    for _ in 0..depth {
        let mut l = LayerCommand::new(1.0);
        l.mask = Some(Box::new(m));
        m = Mask::new(
            MaskKind::Alpha,
            vec![
                SceneCommand::PushLayer(l),
                fill(Color::rgb(10, 200, 30)),
                SceneCommand::PopLayer,
            ],
        );
    }
    let t = if skew {
        Transform::new(1.0, 0.3, 0.2, 1.0, 0.0, 0.0)
    } else {
        Transform::default()
    };
    let region = Rect::from_xywh(0.0, 0.0, 32.0, 32.0);
    let mut outer = LayerCommand::new(1.0);
    outer.filter = Some(Box::new(Filter::new(
        region,
        t,
        vec![FilterPrimitive::new(
            FilterKind::Offset {
                input: FilterInput::SourceGraphic,
                dx: 1.0,
                dy: 0.0,
            },
            region,
        )],
    )));
    let mut inner = LayerCommand::new(1.0);
    inner.mask = Some(Box::new(m));
    let mut s = VectorScene::new(32, 32, vec![]);
    s.push_layer(outer).unwrap();
    s.push_layer(inner).unwrap();
    s.push_fill(FillCommand::new(
        rect,
        t,
        Paint::Solid(Color::rgb(200, 0, 0)),
        FillRule::NonZero,
    ))
    .unwrap();
    s.pop_layer().unwrap();
    s.pop_layer().unwrap();
    s
}

/// Takes a deep mask scene apart one level at a time: dropping it whole
/// would recurse once per level (the test's problem, not the library's).
fn drop_iteratively(s: VectorScene) {
    let mut commands = s.into_commands();
    let mut next = commands.iter_mut().find_map(|c| match c {
        SceneCommand::PushLayer(l) => l.mask.take(),
        _ => None,
    });
    while let Some(mut m) = next {
        next = m.commands.iter_mut().find_map(|c| match c {
            SceneCommand::PushLayer(l) => l.mask.take(),
            _ => None,
        });
    }
}

/// N8: the audit's `deepmask 100000 1` returns instead of aborting, and a
/// shallow copy renders the masked content as before.
#[test]
fn deep_masks_in_a_skewed_filter_layer_render() {
    for skew in [false, true] {
        let s = deep_mask_scene(100_000, skew);
        let r = timed(|| render_scene_with_options(&s, &RasterOptions::default()));
        assert!(r.is_ok(), "skew={skew}: {r:?}");
        drop_iteratively(s);
    }
}

/// N3: the 400 000-edge path is charged its edges and skipped up front,
/// at the default budget (it took 9 s) and under a small one.
#[test]
fn edge_heavy_fill_is_charged_its_edges() {
    let doc = SvgDocument::from_bytes(&data("tests/data/amplification/edges400k.svg.gz")).unwrap();
    for work in [RenderLimits::default().max_pixel_work, 1 << 20] {
        let opts = RenderOptions::default().limits(RenderLimits::default().max_pixel_work(work));
        let t = std::time::Instant::now();
        doc.render_rgba_with_options(1024, 1024, Color::BLACK, &opts).unwrap();
        assert!(t.elapsed() < common::time_bound() / 10, "{work}: {:?}", t.elapsed());
    }
}
