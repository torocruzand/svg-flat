//! Public API contract: thread-safety guarantees and building scenes by
//! hand through the constructors (as GPU or custom pipelines do).

use std::sync::Arc;
use svg_flat::{
    ClipPath, ClipShape, Color, FillCommand, FillRule, GradientStop, LayerCommand, LinearGradient, Paint, ParseOptions,
    Path, Pixmap, RasterOptions, RenderLimits, SceneCommand, StrokeCommand, StrokeStyle, SvgDocument, SvgError,
    Transform, VectorScene, render_scene,
};

/// Compile-time assertion: these types can be shared across threads.
fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn core_types_are_send_and_sync() {
    assert_send_sync::<SvgDocument>();
    assert_send_sync::<VectorScene>();
    assert_send_sync::<SceneCommand>();
    assert_send_sync::<Pixmap>();
    assert_send_sync::<SvgError>();
    assert_send_sync::<ParseOptions>();
    assert_send_sync::<RenderLimits>();
    assert_send_sync::<RasterOptions<'static>>();
}

#[test]
fn documents_render_concurrently() {
    let doc = Arc::new(
        SvgDocument::parse(r#"<svg viewBox="0 0 2 2"><rect width="1" height="1" fill="red"/></svg>"#).unwrap(),
    );
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let doc = Arc::clone(&doc);
            std::thread::spawn(move || doc.render_rgba(8, 8, Color::BLACK))
        })
        .collect();
    let first = doc.render_rgba(8, 8, Color::BLACK);
    for h in handles {
        assert_eq!(h.join().unwrap(), first);
    }
}

#[test]
fn scenes_can_be_built_by_hand() {
    let stops: Vec<GradientStop> = vec![
        GradientStop::new(0.0, Color::rgb(255, 0, 0)),
        GradientStop::new(1.0, Color::rgb(0, 0, 255)),
    ];
    let gradient = LinearGradient::new(0.0, 0.0, 10.0, 0.0, stops);
    let mut layer = LayerCommand::new(1.0);
    layer.clip = Some(ClipPath::new(vec![ClipShape::new(
        Path::rect(0.0, 0.0, 5.0, 10.0, 0.0, 0.0),
        Transform::IDENTITY,
        FillRule::NonZero,
    )]));
    let scene = VectorScene::new(
        10,
        10,
        vec![
            SceneCommand::PushLayer(layer),
            SceneCommand::Fill(FillCommand::new(
                Path::rect(0.0, 0.0, 10.0, 10.0, 0.0, 0.0),
                Transform::IDENTITY,
                Paint::from(gradient),
                FillRule::NonZero,
            )),
            SceneCommand::PopLayer,
            SceneCommand::Stroke(StrokeCommand::new(
                // Edges at x = 6 and 9; a 2-wide stroke covers 5..7 and 8..10.
                Path::rect(6.0, 2.0, 3.0, 6.0, 0.0, 0.0),
                Transform::IDENTITY,
                Paint::Solid(Color::BLACK),
                StrokeStyle::new(2.0),
            )),
        ],
    );
    let pm = render_scene(&scene, 0.1);
    let left = pm.pixel(0, 5).unwrap();
    assert!(left.r > 200 && left.b < 50, "{left:?}");
    assert_eq!(pm.pixel(7, 5).unwrap().a, 0, "gradient clipped away, inside the stroke");
    assert_eq!(pm.pixel(6, 5).unwrap(), Color::BLACK, "left stroke edge");
    assert_eq!(pm.pixel(9, 5).unwrap(), Color::BLACK, "right stroke edge");

    // Options are built with chainable setters.
    let opts = ParseOptions::default().max_depth(32).reject_external_references(false);
    assert_eq!(opts.max_depth, 32);
    let raster = RasterOptions::default()
        .tolerance(0.05)
        .limits(RenderLimits::default().max_layer_depth(4));
    assert_eq!(raster.limits.max_layer_depth, 4);
}

struct NoUnicode;

impl svg_flat::GlyphOutliner for NoUnicode {
    fn outline(&self, _: &svg_flat::TextRequest<'_>) -> Option<svg_flat::TextOutline> {
        None
    }
}

#[test]
fn glyph_outliner_unicode_defaults() {
    use svg_flat::GlyphOutliner as _;
    // Every char is a cluster; everything is left-to-right.
    assert_eq!(NoUnicode.grapheme_boundaries("ae\u{301}👍"), vec![0, 1, 2, 4]);
    assert_eq!(NoUnicode.bidi_levels("ab\u{5d0}", true), vec![0, 0, 0]);
}

#[test]
fn scene_command_stays_small() {
    // Large paints are boxed so a draw list stays cache-friendly; a
    // regression here doubles the memory traffic of every scene walk.
    assert!(size_of::<SceneCommand>() <= 112, "{}", size_of::<SceneCommand>());
    assert!(size_of::<Paint>() <= 16, "{}", size_of::<Paint>());
}

#[test]
fn repeated_flattens_share_geometry_and_stops() {
    use svg_flat::{GradientId, PathId};
    let doc = SvgDocument::parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20">
        <linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient>
        <path id="p" d="M0 0h10v10z" fill="url(#g)"/><use href="#p" x="10"/></svg>"##,
    )
    .unwrap();
    let ids = |scene: &VectorScene| -> Vec<(PathId, Option<GradientId>)> {
        scene
            .commands()
            .iter()
            .filter_map(|c| match c {
                SceneCommand::Fill(f) => Some((
                    f.path_id(),
                    match &f.paint {
                        Paint::LinearGradient(g) => Some(g.stops_id()),
                        _ => None,
                    },
                )),
                _ => None,
            })
            .collect()
    };
    let first = ids(&doc.flatten(20, 20, Color::BLACK));
    assert_eq!(first.len(), 2);
    assert_eq!(first[0], first[1], "<use> shares the element's geometry and stops");
    assert!(first[0].1.is_some());
    // A later frame (and a clone of the document) reuses the cached work.
    assert_eq!(ids(&doc.flatten(40, 40, Color::BLACK)), first);
    let copy = doc.clone();
    assert_eq!(ids(&copy.flatten(20, 20, Color::BLACK)), first);
    assert_eq!(ids(&doc.flatten(20, 20, Color::BLACK)), first);
}

/// Basic shapes keep their `PathId` while their geometry is unchanged,
/// and get fresh geometry (and a new id) when viewport units resolve
/// differently.
#[test]
fn basic_shapes_keep_their_path_ids_across_flattens() {
    use svg_flat::PathId;
    let doc = SvgDocument::parse(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <rect width="4" height="4" rx="1"/><circle cx="10" cy="10" r="3"/>
        <ellipse cx="5" cy="15" rx="3" ry="2"/><line x2="20" y2="20" stroke="black"/>
        </svg>"#,
    )
    .unwrap();
    let ids = |scene: &VectorScene| -> Vec<PathId> {
        scene
            .commands()
            .iter()
            .filter_map(|c| match c {
                SceneCommand::Fill(f) => Some(f.path_id()),
                SceneCommand::Stroke(s) => Some(s.path_id()),
                _ => None,
            })
            .collect()
    };
    let first = ids(&doc.flatten(20, 20, Color::BLACK));
    assert_eq!(first.len(), 5); // the line is filled (empty) and stroked
    assert_eq!(
        ids(&doc.flatten(200, 200, Color::BLACK)),
        first,
        "a viewBox scale keeps user-space geometry"
    );
    let copy = doc.clone(); // clones share the cache
    assert_eq!(ids(&copy.flatten(20, 20, Color::BLACK)), first);
    assert_eq!(ids(&doc.flatten(20, 20, Color::BLACK)), first);

    // Percentages inside a symbol follow each `<use>`'s viewport: the two
    // instances get their own geometry.
    let doc = SvgDocument::parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">
        <symbol id="s"><rect width="50%" height="50%"/></symbol>
        <use href="#s" width="10" height="10"/><use href="#s" width="30" height="30"/></svg>"##,
    )
    .unwrap();
    let widths: Vec<_> = doc
        .flatten(40, 40, Color::BLACK)
        .commands()
        .iter()
        .filter_map(|c| match c {
            SceneCommand::Fill(f) => f.path.bounds().map(|r| r.width()),
            _ => None,
        })
        .collect();
    assert_eq!(widths, [5.0, 15.0]);
}

#[test]
fn repeated_flattens_decode_images_once_within_the_budget() {
    let png = Pixmap::from_rgba(64, 64, vec![90; 64 * 64 * 4]).unwrap().encode_png();
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::new();
    for c in png.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &v)| n | (v as u32) << (16 - 8 * i));
        for i in 0..4 {
            b64.push(if i <= c.len() {
                T[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    let doc = SvgDocument::parse(&format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="data:image/png;base64,{b64}"/></svg>"#
    ))
    .unwrap();
    let image = |opts: &svg_flat::RenderOptions<'_>| {
        doc.flatten_with_options(8, 8, Color::BLACK, opts)
            .commands()
            .iter()
            .find_map(|c| match c {
                SceneCommand::Image(i) => Some(Arc::clone(&i.image)),
                _ => None,
            })
    };
    let opts = svg_flat::RenderOptions::default();
    let first = image(&opts).unwrap();
    assert_eq!(first.width(), 64);
    // A later frame reuses the decoded pixels instead of inflating again.
    assert!(Arc::ptr_eq(&first, &image(&opts).unwrap()));
    // Cached pixels still count against each build's budget.
    let tight = opts.limits(RenderLimits::default().max_image_bytes(64 * 64 * 4 - 1));
    assert!(image(&tight).is_none());
}

#[test]
fn flatten_into_reuses_and_bounds_the_command_list() {
    let doc = SvgDocument::parse(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="4" height="4"/><circle cx="6" cy="6" r="2"/></svg>"#,
    )
    .unwrap();
    let mut scene = VectorScene::default();
    let opts = svg_flat::RenderOptions::default();
    doc.flatten_into(&mut scene, 8, 8, Color::BLACK, &opts);
    assert_eq!(scene, doc.flatten(8, 8, Color::BLACK));
    let cap = scene.capacity();
    doc.flatten_into(&mut scene, 16, 16, Color::BLACK, &opts);
    assert_eq!((scene.width, scene.height), (16, 16));
    assert_eq!(scene, doc.flatten(16, 16, Color::BLACK));
    assert_eq!(scene.capacity(), cap, "steady-state frames reuse the allocation");

    // A frame far larger than the limits allow is not kept after clear().
    let mut big =
        VectorScene::new(1, 1, Vec::with_capacity(4096)).with_limits(RenderLimits::default().max_scene_commands(100));
    big.clear();
    assert!(big.capacity() <= big.retained_commands(), "{}", big.capacity());
    assert_eq!(big.retained_commands(), 200);
}

#[test]
fn programmatic_scene_builder_checks_balance_and_limits() {
    let square = || {
        FillCommand::new(
            Path::rect(0.0, 0.0, 4.0, 4.0, 0.0, 0.0),
            Transform::IDENTITY,
            Paint::Solid(Color::BLACK),
            FillRule::NonZero,
        )
    };
    let mut scene = VectorScene::new(4, 4, Vec::new()).with_limits(RenderLimits::default().max_scene_commands(3));
    assert_eq!(scene.pop_layer(), Err(SvgError::UnbalancedLayer));
    scene.push_layer(LayerCommand::new(0.5)).unwrap();
    assert_eq!(scene.open_layers(), 1);
    scene.push_fill(square()).unwrap();
    scene
        .push_stroke(StrokeCommand::new(
            Path::rect(0.0, 0.0, 4.0, 4.0, 0.0, 0.0),
            Transform::IDENTITY,
            Paint::Solid(Color::BLACK),
            StrokeStyle::new(1.0),
        ))
        .unwrap();
    // Draws and layers share the budget; a failed push changes nothing.
    assert_eq!(scene.push_fill(square()), Err(SvgError::SceneCommandLimit { limit: 3 }));
    assert_eq!(
        scene.push_layer(LayerCommand::new(1.0)),
        Err(SvgError::SceneCommandLimit { limit: 3 })
    );
    assert_eq!(scene.open_layers(), 1);
    scene.pop_layer().unwrap();
    assert_eq!(scene.pop_layer(), Err(SvgError::UnbalancedLayer));
    assert_eq!(scene.commands().len(), 4);
    let px = scene.render().pixel(2, 2).unwrap();
    assert!((126..=129).contains(&px.a), "{px:?}");
    scene.clear();
    assert_eq!(scene.open_layers(), 0);
    scene.push_fill(square()).unwrap();
}

#[test]
fn rasterizer_enforces_the_command_limit_on_hand_built_lists() {
    // Pushing straight into a command list cannot lift the draw limit.
    let fill = |x: f32| {
        SceneCommand::Fill(FillCommand::new(
            Path::rect(x, 0.0, 1.0, 1.0, 0.0, 0.0),
            Transform::IDENTITY,
            Paint::Solid(Color::BLACK),
            FillRule::NonZero,
        ))
    };
    let scene = VectorScene::new(4, 1, (0..4).map(|x| fill(x as f32)).collect());
    let opts = RasterOptions::default().limits(RenderLimits::default().max_scene_commands(2));
    let pm = svg_flat::render_scene_with_options(&scene, &opts).unwrap();
    let alphas: Vec<u8> = (0..4).map(|x| pm.pixel(x, 0).unwrap().a).collect();
    assert_eq!(alphas, [255, 255, 0, 0]);
}

#[test]
fn render_into_reuses_buffers_and_matches_render() {
    use svg_flat::Rasterizer;
    let doc = SvgDocument::parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
        <linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient>
        <g opacity="0.5"><rect width="20" height="20" fill="url(#g)"/><circle cx="20" cy="20" r="9"/></g>
        <path d="M2 30 Q16 0 30 30" stroke="green" fill="none" stroke-width="3"/></svg>"##,
    )
    .unwrap();
    let mut raster = Rasterizer::new();
    let mut scene = VectorScene::default();
    let mut pm = Pixmap::empty();
    let opts = RasterOptions::default();
    for size in [32, 32, 17, 32] {
        doc.flatten_into(
            &mut scene,
            size,
            size,
            Color::BLACK,
            &svg_flat::RenderOptions::default(),
        );
        raster.render_into(&scene, &mut pm, &opts).unwrap();
        assert_eq!(pm, scene.render(), "frame at {size} px");
    }
    assert!(raster.retained_bytes() > 0);
    // Invalid sizes fail and leave the target untouched.
    let before = pm.clone();
    let empty = VectorScene::new(0, 5, Vec::new());
    assert_eq!(
        raster.render_into(&empty, &mut pm, &opts),
        Err(SvgError::InvalidSize { width: 0, height: 5 })
    );
    assert_eq!(pm, before);
    // Tight limits trim what is kept.
    let tight = RasterOptions::default().limits(RenderLimits::default().max_layer_bytes(0).max_path_edges(4));
    raster.render_into(&scene, &mut pm, &tight).unwrap();
    assert!(raster.retained_bytes() < 64 * 1024, "{}", raster.retained_bytes());
}

#[test]
fn cached_gradient_tables_never_outlive_their_stops() {
    use svg_flat::Rasterizer;
    // Stop lists are dropped and reallocated between frames; a table keyed
    // by a stale address must never color a new gradient.
    let mut raster = Rasterizer::new();
    let mut pm = Pixmap::empty();
    for i in 0..64u8 {
        let c = Color::rgb(i * 4, 255 - i * 4, 0);
        let stops = vec![GradientStop::new(0.0, c), GradientStop::new(1.0, c)];
        let fill = FillCommand::new(
            Path::rect(0.0, 0.0, 4.0, 4.0, 0.0, 0.0),
            Transform::IDENTITY,
            Paint::from(LinearGradient::new(0.0, 0.0, 4.0, 0.0, stops)),
            FillRule::NonZero,
        );
        let scene = VectorScene::new(4, 4, vec![SceneCommand::Fill(fill)]);
        raster.render_into(&scene, &mut pm, &RasterOptions::default()).unwrap();
        assert_eq!(pm.pixel(2, 2), Some(c), "frame {i}");
    }
}

#[test]
fn documents_embed_into_scenes_at_a_transform() {
    let icon = SvgDocument::parse(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect x="-5" width="20" height="10" fill="blue"/></svg>"#,
    )
    .unwrap();
    let opts = svg_flat::RenderOptions::default();
    let mut scene = VectorScene::new(40, 20, Vec::new());
    scene
        .push_document(
            &icon,
            Transform::translate(20.0, 0.0) * Transform::scale(2.0, 2.0),
            Color::BLACK,
            &opts,
        )
        .unwrap();
    assert_eq!(scene.open_layers(), 0);
    let pm = scene.render();
    assert_eq!(pm.pixel(19, 10).unwrap().a, 0, "clipped to the document's viewport");
    assert_eq!(pm.pixel(20, 10), Some(Color::rgb(0, 0, 255)));
    assert_eq!(pm.pixel(39, 19), Some(Color::rgb(0, 0, 255)));

    // Embedding the same document repeatedly runs into the budget, and a
    // document that does not fit leaves the scene unchanged.
    let mut scene = VectorScene::new(10, 10, Vec::new()).with_limits(RenderLimits::default().max_scene_commands(7));
    for _ in 0..3 {
        scene
            .push_document(&icon, Transform::IDENTITY, Color::BLACK, &opts)
            .unwrap();
    }
    let before = scene.commands().len();
    assert_eq!(
        scene.push_document(&icon, Transform::IDENTITY, Color::BLACK, &opts),
        Err(SvgError::SceneCommandLimit { limit: 7 })
    );
    assert_eq!(scene.commands().len(), before);
}

#[test]
fn draw_commands_report_device_bounds() {
    use svg_flat::Rect;
    let fill = SceneCommand::Fill(FillCommand::new(
        Path::rect(1.0, 2.0, 3.0, 4.0, 0.0, 0.0),
        Transform::scale(2.0, 2.0),
        Paint::Solid(Color::BLACK),
        FillRule::NonZero,
    ));
    assert_eq!(fill.device_bounds(), Some(Rect::from_xywh(2.0, 4.0, 6.0, 8.0)));
    let mut style = StrokeStyle::new(2.0);
    style.join = svg_flat::LineJoin::Bevel;
    let stroke = SceneCommand::Stroke(StrokeCommand::new(
        Path::rect(0.0, 0.0, 4.0, 4.0, 0.0, 0.0),
        Transform::IDENTITY,
        Paint::Solid(Color::BLACK),
        style,
    ));
    let b = stroke.device_bounds().unwrap();
    assert!(b.x0 < -1.0 && b.x1 > 5.0, "grown by the stroke's reach: {b:?}");
    assert_eq!(SceneCommand::PopLayer.device_bounds(), None);
    assert_eq!(SceneCommand::PushLayer(LayerCommand::new(1.0)).device_bounds(), None);
    let nan = SceneCommand::Fill(FillCommand::new(
        Path::rect(0.0, 0.0, 1.0, 1.0, 0.0, 0.0),
        Transform::scale(f32::NAN, 1.0),
        Paint::Solid(Color::BLACK),
        FillRule::NonZero,
    ));
    assert_eq!(nan.device_bounds(), None);
}

#[test]
fn convolve_matrix_with_extreme_values_never_panics() {
    // A kernel whose sum overflows, or NaN / infinite bias and
    // divisor values, once made a clamp bound NaN and panicked.
    use svg_flat::Rect;
    use svg_flat::filter::{EdgeMode, Filter, FilterInput, FilterKind, FilterPrimitive};
    let (inf, nan, big) = (f32::INFINITY, f32::NAN, 3e38_f32);
    let kernels: [[f32; 4]; 7] = [
        [big; 4],
        [-big; 4],
        [big, -big, big, -big],
        [inf; 4],
        [inf, -inf, 1.0, 1.0],
        [nan; 4],
        [0.0; 4],
    ];
    let extremes = [0.0, 1.0, -1.0, big, -big, inf, -inf, nan];
    let region = Rect::from_xywh(0.0, 0.0, 4.0, 4.0);
    for kernel in kernels {
        for &divisor in &extremes {
            for &bias in &extremes {
                for preserve_alpha in [false, true] {
                    let kind = FilterKind::ConvolveMatrix {
                        input: FilterInput::SourceGraphic,
                        order_x: 2,
                        order_y: 2,
                        kernel: kernel.to_vec(),
                        divisor,
                        bias,
                        target_x: 0,
                        target_y: 0,
                        edge: EdgeMode::Duplicate,
                        preserve_alpha,
                    };
                    let filter = Filter::new(region, Transform::IDENTITY, vec![FilterPrimitive::new(kind, region)]);
                    let mut layer = LayerCommand::new(1.0);
                    layer.filter = Some(Box::new(filter));
                    let mut scene = VectorScene::new(4, 4, Vec::new());
                    scene.push_layer(layer).unwrap();
                    scene
                        .push_fill(FillCommand::new(
                            Path::rect(0.0, 0.0, 4.0, 4.0, 0.0, 0.0),
                            Transform::IDENTITY,
                            Paint::Solid(Color::BLACK),
                            FillRule::NonZero,
                        ))
                        .unwrap();
                    scene.pop_layer().unwrap();
                    let pm = scene.render();
                    // Premultiplied output: no channel exceeds alpha.
                    for y in 0..4 {
                        for x in 0..4 {
                            let p = pm.pixel(x, y).unwrap();
                            assert!(p.r.max(p.g).max(p.b) <= p.a, "{kernel:?} {divisor} {bias} {p:?}");
                        }
                    }
                }
            }
        }
    }
}
