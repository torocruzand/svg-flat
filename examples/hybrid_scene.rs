//! Builds a 2D scene in code and embeds a parsed SVG document in it, then
//! rasterizes the whole scene to PNG.
//!
//! ```sh
//! cargo run --release --example hybrid_scene -- output.png
//! ```
//!
//! The same `VectorScene` could be handed to a GPU host instead
//! (`examples/gpu_scene.rs`). Programmatic pushes count against the same
//! limits as documents, so a scene assembled from untrusted parts stays
//! bounded.

#![expect(clippy::print_stderr, reason = "example reporting to the user")]

use svg_flat::{
    Color, FillCommand, FillRule, GradientStop, LayerCommand, LinearGradient, Paint, Path, RenderOptions,
    StrokeCommand, StrokeStyle, SvgDocument, SvgError, Transform, VectorScene,
};

const ICON: &str = include_str!("../assets/svg-flat-icon.svg");

fn build() -> Result<VectorScene, SvgError> {
    let icon = SvgDocument::parse(ICON)?;
    let (width, height) = (640, 240);
    let (w, h) = (width as f32, height as f32);
    let mut scene = VectorScene::new(width, height, Vec::new());

    // Background: a vertical gradient over the whole canvas.
    let background = LinearGradient::new(
        0.0,
        0.0,
        0.0,
        h,
        vec![
            GradientStop::new(0.0, Color::rgb(28, 32, 48)),
            GradientStop::new(1.0, Color::rgb(60, 70, 110)),
        ],
    );
    scene.push_fill(FillCommand::new(
        Path::rect(0.0, 0.0, w, h, 0.0, 0.0),
        Transform::IDENTITY,
        Paint::from(background),
        FillRule::NonZero,
    ))?;

    // A card with rounded corners and an outline.
    let card = Path::rect(24.0, 24.0, w - 48.0, h - 48.0, 16.0, 16.0);
    scene.push_fill(FillCommand::new(
        card.clone(),
        Transform::IDENTITY,
        Color::rgb(245, 245, 250).into(),
        FillRule::NonZero,
    ))?;
    scene.push_stroke(StrokeCommand::new(
        card,
        Transform::IDENTITY,
        Color::rgb(90, 100, 160).into(),
        StrokeStyle::new(3.0),
    ))?;

    // The SVG icon three times: placed, scaled, and faded in a layer.
    let (iw, ih) = icon.size();
    let fit = 144.0 / iw.max(ih).max(1.0);
    for (i, opacity) in [1.0, 0.6, 0.3].into_iter().enumerate() {
        let x = 48.0 + i as f32 * 192.0;
        scene.push_layer(LayerCommand::new(opacity))?;
        scene.push_document(
            &icon,
            Transform::translate(x, 48.0) * Transform::scale(fit, fit),
            Color::rgb(20, 20, 20),
            &RenderOptions::default(),
        )?;
        scene.pop_layer()?;
    }
    Ok(scene)
}

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "hybrid.png".into());
    let scene = build().unwrap_or_else(|e| {
        eprintln!("cannot build the scene: {e}");
        std::process::exit(1);
    });
    let pixmap = scene.render();
    std::fs::write(&out, pixmap.encode_png()).unwrap_or_else(|e| {
        eprintln!("cannot write {out}: {e}");
        std::process::exit(1);
    });
    eprintln!("wrote {out} ({} commands)", scene.commands().len());
}
