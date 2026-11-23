//! Phase 19 audit, rasterizer findings:
//! - N8: copying a filtered layer's content into filter space recursed once
//!   per nested mask, so a hand-built scene 10 000 masks deep aborted the
//!   process with a stack overflow.

mod common;

use common::timed;
use std::sync::Arc;
use svg_flat::filter::{Filter, FilterInput, FilterKind, FilterPrimitive};
use svg_flat::raster::{RasterOptions, render_scene_with_options};
use svg_flat::{
    Color, FillCommand, FillRule, LayerCommand, Mask, MaskKind, Paint, Path, Rect, SceneCommand, Transform, VectorScene,
};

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
