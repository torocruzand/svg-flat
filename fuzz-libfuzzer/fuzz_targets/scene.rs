//! The programmatic scene API: a byte-coded program of `push_*` / `pop`
//! calls with hostile floats, rendered through a reused `Rasterizer`.
#![no_main]
mod common;

use common::Bytes;
use libfuzzer_sys::fuzz_target;
use std::sync::Arc;
use svg_flat::{
    BlendMode, ClipPath, ClipShape, Color, FillCommand, FillRule, GradientStop, ImageCommand, LayerCommand,
    LinearGradient, Mask, MaskKind, Paint, PatternPaint, Path, Pixmap, Point, RadialGradient, RasterOptions, Rasterizer,
    Rect, SceneCommand, StrokeCommand, StrokeStyle, Transform, VectorScene,
};

fn transform(b: &mut Bytes<'_>) -> Transform {
    match b.below(4) {
        0 => Transform::IDENTITY,
        1 => Transform::translate(b.f32(), b.f32()),
        2 => Transform::scale(b.f32(), b.f32()),
        _ => Transform::new(b.f32(), b.f32(), b.f32(), b.f32(), b.f32(), b.f32()),
    }
}

fn color(b: &mut Bytes<'_>) -> Color {
    match b.below(3) {
        0 => Color::rgba(b.u8(), b.u8(), b.u8(), b.u8()),
        1 => Color::oklch(b.f32(), b.f32(), b.f32(), b.f32()),
        _ => Color::oklab(b.f32(), b.f32(), b.f32(), b.f32()),
    }
}

fn path(b: &mut Bytes<'_>) -> Path {
    let mut p = Path::new();
    for _ in 0..b.below(8) {
        match b.below(6) {
            0 => p.move_to(pt(b)),
            1 => p.line_to(pt(b)),
            2 => p.quad_to(pt(b), pt(b)),
            3 => p.cubic_to(pt(b), pt(b), pt(b)),
            4 => p.arc_to(b.f32(), b.f32(), b.f32(), b.u8() & 1 == 0, b.u8() & 1 == 0, pt(b)),
            _ => p.close(),
        }
    }
    if p.is_empty() { Path::rect(b.f32(), b.f32(), b.f32(), b.f32(), b.f32(), b.f32()) } else { p }
}

fn pt(b: &mut Bytes<'_>) -> Point {
    Point::new(b.f32(), b.f32())
}

fn rule(b: &mut Bytes<'_>) -> FillRule {
    if b.u8() & 1 == 0 { FillRule::NonZero } else { FillRule::EvenOdd }
}

fn solid_fill(b: &mut Bytes<'_>) -> SceneCommand {
    SceneCommand::Fill(FillCommand::new(path(b), transform(b), Paint::Solid(color(b)), rule(b)))
}

fn paint(b: &mut Bytes<'_>) -> Paint {
    let stops: Arc<[GradientStop]> = (0..b.below(5)).map(|_| GradientStop::new(b.f32(), color(b))).collect();
    match b.below(4) {
        0 => Paint::Solid(color(b)),
        1 => {
            let mut g = LinearGradient::new(b.f32(), b.f32(), b.f32(), b.f32(), stops);
            g.transform = transform(b);
            g.into()
        }
        2 => RadialGradient::new(b.f32(), b.f32(), b.f32(), stops).into(),
        _ => {
            let tile = Rect::from_xywh(b.f32(), b.f32(), b.f32(), b.f32());
            let cmds: Vec<SceneCommand> = (0..b.below(3)).map(|_| solid_fill(b)).collect();
            Paint::Pattern(Box::new(PatternPaint::new(tile, transform(b), cmds)))
        }
    }
}

fn layer(b: &mut Bytes<'_>) -> LayerCommand {
    let mut layer = LayerCommand::new(b.f32());
    let flags = b.u8();
    if flags & 1 != 0 {
        layer.clip = Some(ClipPath::new(vec![ClipShape::new(path(b), transform(b), rule(b))]));
    }
    if flags & 2 != 0 {
        let kind = if b.u8() & 1 == 0 { MaskKind::Luminance } else { MaskKind::Alpha };
        let cmds = (0..b.below(3)).map(|_| solid_fill(b)).collect();
        layer.mask = Some(Box::new(Mask::new(kind, cmds)));
    }
    if flags & 4 != 0 {
        layer.blend = [BlendMode::Multiply, BlendMode::Hue, BlendMode::ColorBurn, BlendMode::SoftLight][usize::from(b.below(4))];
    }
    layer
}

fuzz_target!(|data: &[u8]| {
    let mut b = Bytes(data);
    let limits = common::limits()
        .max_scene_commands(usize::from(b.u8()) + 1)
        .max_layer_depth(usize::from(b.below(10)))
        .max_layer_bytes(usize::from(b.u8()) << 12);
    let size = u32::from(b.below(48)) + 1;
    let mut scene = VectorScene::new(size, size, Vec::new()).with_limits(limits);
    let mut raster = Rasterizer::new();
    let mut pm = Pixmap::empty();
    // Two frames through the same rasterizer exercise state reuse.
    for _ in 0..2 {
        for _ in 0..64 {
            if b.is_empty() {
                break;
            }
            let _ = match b.below(8) {
                0 | 1 => scene.push_fill(FillCommand::new(path(&mut b), transform(&mut b), paint(&mut b), rule(&mut b))),
                2 => {
                    let mut style = StrokeStyle::new(b.f32());
                    style.miter_limit = b.f32();
                    style.dash_array = (0..b.below(4)).map(|_| b.f32()).collect();
                    style.dash_offset = b.f32();
                    scene.push_stroke(StrokeCommand::new(path(&mut b), transform(&mut b), paint(&mut b), style))
                }
                3 => {
                    let image = Pixmap::new(u32::from(b.below(16)) + 1, u32::from(b.below(16)) + 1).unwrap_or_else(Pixmap::empty);
                    scene.push_image(ImageCommand::new(Arc::new(image), transform(&mut b)))
                }
                4 | 5 => scene.push_layer(layer(&mut b)),
                _ => scene.pop_layer(),
            };
        }
        for c in scene.commands() {
            let _ = c.device_bounds();
        }
        // Mostly 1×; sometimes another scale (hostile ones included) or
        // an extra device transform.
        const SCALES: [f32; 8] = [1.0, 1.0, 0.5, 1.5, 2.0, 1e-30, 0.0, f32::NAN];
        let scale = SCALES.get(usize::from(b.below(8))).copied().unwrap_or(1.0);
        let opts = RasterOptions::default()
            .limits(limits)
            .threads(usize::from(b.below(3)) + 1)
            .scale(scale)
            .transform(transform(&mut b));
        let _ = raster.render_into(&scene, &mut pm, &opts);
        scene.clear();
    }
});
