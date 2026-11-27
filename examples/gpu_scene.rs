//! Walks a `VectorScene` the way a GPU host would: one pass over the
//! commands per frame, path uploads cached by `PathId` (with a `Weak` to
//! detect stale entries), gradient ramps by `GradientId`, and
//! `flatten_into` reusing one scene across frames.
//!
//! ```sh
//! cargo run --release --example gpu_scene -- [input.svg] [frames]
//! ```
//!
//! Without an input it uses the svg-flat logo. Prints per-frame counts of
//! draws, layers and uploads: after the first frame, unchanged geometry and
//! gradient ramps are not uploaded again. Replace the `Gpu` methods with real `wgpu` /
//! `vello` calls (see the `svg_flat::integration` docs).

#![expect(clippy::print_stdout, clippy::print_stderr, reason = "example reporting to the user")]

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Instant;
use svg_flat::{
    Color, GradientId, GradientStop, Paint, Path, PathId, RenderOptions, SceneCommand, SvgDocument, Transform,
    VectorScene,
};

const LOGO: &str = include_str!("../assets/svg-flat-logo.svg");

/// Stand-in for GPU resources: a real host stores buffer and texture
/// handles here.
#[derive(Default)]
struct Gpu {
    meshes: HashMap<PathId, Weak<Path>>,
    ramps: HashMap<GradientId, Weak<[GradientStop]>>,
    path_uploads: usize,
    ramp_uploads: usize,
}

impl Gpu {
    fn upload_path(&mut self, id: PathId, path: &Arc<Path>) {
        let fresh = self
            .meshes
            .get(&id)
            .and_then(Weak::upgrade)
            .is_some_and(|p| Arc::ptr_eq(&p, path));
        if !fresh {
            // Tessellate or encode `path.segments()` here.
            self.meshes.insert(id, Arc::downgrade(path));
            self.path_uploads += 1;
        }
    }

    fn upload_ramp(&mut self, id: GradientId, stops: &Arc<[GradientStop]>) {
        let fresh = self
            .ramps
            .get(&id)
            .and_then(Weak::upgrade)
            .is_some_and(|s| Arc::ptr_eq(&s, stops));
        if !fresh {
            // Bake the stops into a 1D texture here.
            self.ramps.insert(id, Arc::downgrade(stops));
            self.ramp_uploads += 1;
        }
    }

    fn paint(&mut self, paint: &Paint) {
        match paint {
            Paint::LinearGradient(g) => self.upload_ramp(g.stops_id(), &g.stops),
            Paint::RadialGradient(g) => self.upload_ramp(g.stops_id(), &g.stops),
            // Solid colors are uniforms; patterns hold their own command
            // list (draw it into a tile texture, or fall back to the CPU).
            _ => {}
        }
    }

    fn draw(&mut self, _id: PathId, _transform: &Transform) {
        // Record a draw call with the cached mesh and `transform`.
    }

    /// Drops resources whose geometry no longer exists.
    fn evict(&mut self) {
        self.meshes.retain(|_, w| w.strong_count() > 0);
        self.ramps.retain(|_, w| w.strong_count() > 0);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let data = match args.get(1) {
        Some(path) => std::fs::read(path).unwrap_or_else(|e| {
            eprintln!("cannot read {path}: {e}");
            std::process::exit(1);
        }),
        None => LOGO.as_bytes().to_vec(),
    };
    let frames: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(5);
    let doc = SvgDocument::from_bytes(&data).unwrap_or_else(|e| {
        eprintln!("invalid SVG: {e}");
        std::process::exit(1);
    });

    let (mut scene, mut gpu, opts) = (VectorScene::default(), Gpu::default(), RenderOptions::default());
    for frame in 0..frames {
        let t = Instant::now();
        // A resize would change these; the scene's memory is reused.
        doc.flatten_into(&mut scene, 1024, 1024, Color::BLACK, &opts);
        let (before_paths, before_ramps) = (gpu.path_uploads, gpu.ramp_uploads);
        let (mut draws, mut layers, mut depth) = (0usize, 0usize, 0usize);
        for cmd in scene.commands() {
            match cmd {
                SceneCommand::Fill(f) => {
                    gpu.upload_path(f.path_id(), &f.path);
                    gpu.paint(&f.paint);
                    gpu.draw(f.path_id(), &f.transform);
                    draws += 1;
                }
                SceneCommand::Stroke(s) => {
                    gpu.upload_path(s.path_id(), &s.path);
                    gpu.paint(&s.paint);
                    gpu.draw(s.path_id(), &s.transform);
                    draws += 1;
                }
                SceneCommand::Image(_) => draws += 1,
                SceneCommand::PushLayer(_) => {
                    // Begin an offscreen target with the layer's opacity,
                    // clip, mask, blend mode and filter.
                    layers += 1;
                    depth += 1;
                }
                SceneCommand::PopLayer => depth = depth.saturating_sub(1),
                _ => {} // `SceneCommand` is non_exhaustive
            }
        }
        gpu.evict();
        println!(
            "frame {frame}: {draws} draws, {layers} layers, {} path / {} gradient uploads, {:.1} µs to flatten and walk{}",
            gpu.path_uploads - before_paths,
            gpu.ramp_uploads - before_ramps,
            t.elapsed().as_secs_f64() * 1e6,
            if depth == 0 { "" } else { " (unbalanced layers)" },
        );
    }
}
