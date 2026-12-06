//! Regression tests for denial-of-service vectors found in security testing.
//! Each test reproduces an attack (scaled down where needed) and asserts it
//! is rejected or completes within generous bounds.

use std::fmt::Write;
mod common;

use common::timed;
use std::sync::atomic::AtomicBool;
use svg_flat::{Color, Paint, ParseOptions, RenderLimits, RenderOptions, SceneCommand, SvgDocument, SvgError};

#[test]
fn offscreen_curve_excursions_are_culled() {
    let mut s = String::from(r#"<svg viewBox="0 0 512 512"><path d="M0 0"#);
    for i in 0..20_000 {
        let _ = write!(s, " C {i} -1e7 1e7 {i} {} 5", i % 512);
    }
    s.push_str(r#""/></svg>"#);
    let doc = SvgDocument::parse(&s).unwrap();
    timed(|| doc.render_rgba(256, 256, Color::BLACK));
}

#[test]
fn huge_round_joins_are_bounded() {
    let mut s = String::from(
        r#"<svg viewBox="0 0 512 512"><polyline fill="none" stroke="red" stroke-width="10000" stroke-linejoin="round" points=""#,
    );
    for i in 0..20_000 {
        let _ = write!(s, "{} {} ", i % 512, if i % 2 == 0 { 0 } else { 512 });
    }
    s.push_str(r#""/></svg>"#);
    let doc = SvgDocument::parse(&s).unwrap();
    let pm = timed(|| doc.render_rgba(128, 128, Color::BLACK));
    assert_eq!(pm.pixel(64, 64).unwrap(), Color::rgb(255, 0, 0));
}

#[test]
fn deep_opacity_nesting_uses_bounded_layers() {
    let mut s = String::from(r#"<svg viewBox="0 0 10 10">"#);
    s.push_str(&r#"<g opacity="0.99">"#.repeat(250));
    s.push_str(r#"<rect width="10" height="10" fill="blue"/>"#);
    s.push_str(&"</g>".repeat(250));
    s.push_str("</svg>");
    // Deeper than the default max_depth (128): opt in explicitly.
    let opts = ParseOptions::default().max_depth(300);
    let doc = SvgDocument::parse_with_options(&s, &opts).unwrap();
    let pm = timed(|| doc.render_rgba(512, 512, Color::BLACK));
    // 0.99^250 ≈ 0.081 => alpha ≈ 21.
    let a = pm.pixel(256, 256).unwrap().a;
    assert!((10..=32).contains(&a), "alpha {a}");
}

#[test]
fn layer_memory_budget_degrades_gracefully() {
    let svg =
        r#"<svg viewBox="0 0 10 10"><g opacity="0.5"><g opacity="0.5"><rect width="10" height="10"/></g></g></svg>"#;
    let doc = SvgDocument::parse(svg).unwrap();
    let opts = RenderOptions::default().limits(RenderLimits::default().max_layer_bytes(64 * 64 * 4)); // only the base canvas fits
    let pm = doc.render_rgba_with_options(64, 64, Color::BLACK, &opts).unwrap();
    // Opacity is still applied (0.25), just per draw instead of per group.
    let a = pm.pixel(32, 32).unwrap().a;
    assert!((60..=68).contains(&a), "alpha {a}");
}

#[test]
fn many_clipped_elements_use_small_layers() {
    let mut s = String::from(r#"<svg viewBox="0 0 100 100"><clipPath id="c"><rect width="1" height="1"/></clipPath>"#);
    for _ in 0..5000 {
        s.push_str(r##"<rect width="1" height="1" clip-path="url(#c)"/>"##);
    }
    s.push_str("</svg>");
    let doc = SvgDocument::parse(&s).unwrap();
    timed(|| doc.render_rgba(1024, 1024, Color::BLACK));
}

#[test]
fn attribute_flood_is_rejected() {
    let mut s = String::from("<svg ");
    for i in 0..5000 {
        let _ = write!(s, "a{i}=\"1\" ");
    }
    s.push_str("/>");
    let err = timed(|| SvgDocument::parse(&s)).unwrap_err();
    assert_eq!(err, SvgError::TooManyAttributes { limit: 1024 });
}

/// Namespace declarations are resolved with per-prefix stacks: deep
/// nesting with a thousand declarations per level stays linear.
#[test]
fn namespace_declaration_floods_are_linear() {
    let decls: String = (0..1000).map(|i| format!(r#" xmlns:p{i}="urn:x{i}""#)).collect();
    let mut s = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg">"#);
    for _ in 0..100 {
        let _ = write!(s, "<g{decls}>");
    }
    for i in 0..20_000 {
        let _ = write!(
            s,
            r##"<p{}:rect p{}:x="1" xlink:href="#a"/>"##,
            i % 1000,
            (i + 7) % 1000
        );
    }
    s.push_str(&"</g>".repeat(100));
    s.push_str("</svg>");
    let doc = timed(|| SvgDocument::parse(&s)).unwrap();
    // Foreign elements draw nothing.
    let pm = timed(|| doc.render_rgba(16, 16, Color::BLACK));
    assert!(pm.data().iter().all(|&b| b == 0));
}

#[test]
fn ampersand_flood_is_linear() {
    let s = format!(
        "<svg><text>{}</text><desc a=\"{}\"/></svg>",
        "&".repeat(2_000_000),
        "&a".repeat(500_000)
    );
    timed(|| SvgDocument::parse(&s)).unwrap();
}

#[test]
fn universal_css_rules_are_folded() {
    let mut s = String::from("<svg><style>");
    for _ in 0..2000 {
        s.push_str("*{fill:red;stroke:blue;opacity:1}");
    }
    s.push_str("</style>");
    s.push_str(&"<g/>".repeat(50_000));
    s.push_str("</svg>");
    timed(|| SvgDocument::parse(&s)).unwrap();
}

#[test]
fn css_fan_out_hits_work_budget() {
    // Each element has many classes and each class has many rules.
    let mut s = String::from("<svg><style>");
    for i in 0..200 {
        let _ = write!(s, ".c{} {{ fill: red }}", i % 20);
    }
    s.push_str("</style>");
    let classes: Vec<String> = (0..20).map(|i| format!("c{i}")).collect();
    let class_attr = classes.join(" ");
    for _ in 0..2000 {
        let _ = write!(s, r#"<rect class="{class_attr}"/>"#);
    }
    s.push_str("</svg>");
    let opts = ParseOptions::default().max_css_work(100_000);
    let err = timed(|| SvgDocument::parse_with_options(&s, &opts)).unwrap_err();
    assert_eq!(err, SvgError::StyleTooComplex { limit: 100_000 });
    // With the default budget it parses fine.
    timed(|| SvgDocument::parse(&s)).unwrap();
}

/// Tag-only compounds nested in `:is()` / `:not()` were free: one 150 KB
/// selector cost 0.4 ms per element for 2 work units.
#[test]
fn nested_pseudo_class_lists_are_charged() {
    fn e(k: u32) -> String {
        if k == 0 {
            return "a".into();
        }
        let sub = vec![e(k - 1); 16].join(",");
        format!("{}:is({sub})", format!(":not({sub})").repeat(15))
    }
    let doc = |k: u32, n: usize| {
        let mut s = format!("<svg><style>{}{{fill:red}}</style>", e(k));
        s.push_str(&"<g/>".repeat(n));
        s.push_str("</svg>");
        s
    };
    let opts = ParseOptions::default().max_css_work(1_000_000);
    // 257 compounds tested per element: 5000 elements exceed the budget.
    let err = timed(|| SvgDocument::parse_with_options(&doc(1, 5000), &opts)).unwrap_err();
    assert_eq!(err, SvgError::StyleTooComplex { limit: 1_000_000 });
    // 65,793 compounds exceed the per-selector cap: the rule is skipped.
    timed(|| SvgDocument::parse_with_options(&doc(2, 5000), &opts)).unwrap();
    // Small nested lists stay cheap.
    let ok = r#"<svg><style>rect:is(.a, .b, :not(.c, .d)) { fill: red }</style><rect class="a"/></svg>"#;
    SvgDocument::parse_with_options(ok, &ParseOptions::default().max_css_work(100)).unwrap();
}

#[test]
fn long_cascaded_values_are_ignored() {
    let big = "a".repeat(40_000);
    let s = format!("<svg><style>* {{ font-family: {big} }}</style><g/><g/></svg>");
    timed(|| SvgDocument::parse(&s)).unwrap();
    let s = format!(r#"<svg><rect width="1" height="1" fill="{big}"/></svg>"#);
    SvgDocument::parse(&s).unwrap();
}

#[test]
fn heavy_path_reuse_is_weighted() {
    let mut s = String::from(r#"<svg viewBox="0 0 100 100"><defs><path id="p" d="M0 0"#);
    for i in 0..50_000 {
        let _ = write!(s, " L{} {}", i % 100, (i * 7) % 100);
    }
    s.push_str(r#""/></defs>"#);
    s.push_str(&r##"<use href="#p"/>"##.repeat(1500));
    s.push_str("</svg>");
    let err = timed(|| SvgDocument::parse(&s)).unwrap_err();
    assert!(matches!(err, SvgError::ExpansionLimit { .. }));
}

#[test]
fn gradient_stops_are_capped_and_shared() {
    let mut s = String::from(r#"<svg viewBox="0 0 100 100"><linearGradient id="g">"#);
    for i in 0..20_000 {
        let _ = write!(s, r#"<stop offset="{}" stop-color="red"/>"#, i as f32 / 2e4);
    }
    s.push_str("</linearGradient>");
    for i in 0..2000 {
        let _ = write!(
            s,
            r##"<rect width="1" height="1" fill="url(#g)" fill-opacity="{}"/>"##,
            i as f32 / 2000.0
        );
    }
    s.push_str("</svg>");
    let doc = timed(|| SvgDocument::parse(&s)).unwrap();
    let scene = timed(|| doc.flatten(64, 64, Color::BLACK));
    let mut first = None;
    for cmd in scene.commands() {
        if let SceneCommand::Fill(f) = cmd
            && let Paint::LinearGradient(g) = &f.paint
        {
            assert_eq!(g.stops.len(), svg_flat::scene::MAX_GRADIENT_STOPS);
            let p = std::sync::Arc::as_ptr(&g.stops);
            assert_eq!(*first.get_or_insert(p), p, "stops must be shared, not copied");
        }
    }
    timed(|| doc.render_rgba(64, 64, Color::BLACK));
}

#[test]
fn long_dash_arrays_are_rejected() {
    let dashes = vec!["1"; 5000].join(" ");
    let s = format!(
        r#"<svg viewBox="0 0 10 10"><line x2="10" y1="5" y2="5" stroke="black" stroke-dasharray="{dashes}"/></svg>"#
    );
    let doc = SvgDocument::parse(&s).unwrap();
    let scene = doc.flatten(10, 10, Color::BLACK);
    let stroke = scene
        .commands()
        .iter()
        .find_map(|c| match c {
            SceneCommand::Stroke(st) => Some(st),
            _ => None,
        })
        .unwrap();
    assert!(stroke.style.dash_array.is_empty());
}

#[test]
fn rendering_is_cancellable() {
    let doc = SvgDocument::parse(r#"<svg viewBox="0 0 10 10"><rect width="10" height="10"/></svg>"#).unwrap();
    let cancel = AtomicBool::new(true);
    let opts = RenderOptions::default().cancel(Some(&cancel));
    assert_eq!(
        doc.render_rgba_with_options(64, 64, Color::BLACK, &opts),
        Err(SvgError::Cancelled)
    );
}

/// A chain of 63 full-size 15×15 convolutions ran for 15 s per Mpx and
/// ignored the cancel flag. Kernels now poll it every few
/// rows.
#[test]
fn filter_kernels_observe_cancellation() {
    let kernel = vec!["1"; 225].join(" ");
    let prim = format!(r#"<feConvolveMatrix order="15" kernelMatrix="{kernel}"/>"#);
    let s = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><filter id="f" x="0" y="0" width="1" height="1">{}</filter><rect width="100" height="100" filter="url(#f)"/></svg>"#,
        prim.repeat(63)
    );
    let doc = SvgDocument::parse(&s).unwrap();
    let cancel = AtomicBool::new(false);
    let opts = RenderOptions::default().cancel(Some(&cancel));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let t = std::time::Instant::now();
        let r = doc.render_rgba_with_options(512, 512, Color::BLACK, &opts);
        assert_eq!(r, Err(SvgError::Cancelled));
        assert!(t.elapsed() < common::time_bound() / 6, "{:?}", t.elapsed());
    });
}

/// Filters on rotated, skewed or mirrored elements render their content
/// again in filter space: hostile transforms and deep nesting of such
/// filters stay bounded.
#[test]
fn filter_space_rendering_is_bounded() {
    let f = r#"<filter id="f" filterUnits="userSpaceOnUse" x="-1e9" y="-1e9" width="2e9" height="2e9"><feGaussianBlur stdDeviation="3"/><feOffset dx="5"/></filter>"#;
    let nested = format!(
        "{}<rect width=\"50\" height=\"50\" fill=\"red\"/>{}",
        (0..100)
            .map(|i| format!(r#"<g transform="rotate({})" filter="url(#f)">"#, 7 * i))
            .collect::<String>(),
        "</g>".repeat(100)
    );
    for body in [
        r#"<g transform="rotate(33) scale(1e6)"><rect width="1" height="1" filter="url(#f)"/></g>"#.to_string(),
        r#"<g transform="rotate(33) scale(1e-30)"><rect width="1e30" height="1e30" filter="url(#f)"/></g>"#.to_string(),
        r#"<g transform="skewX(89.999)"><rect width="10" height="10" filter="url(#f)"/></g>"#.to_string(),
        r#"<g transform="scale(-3e38 1)"><rect width="10" height="10" filter="url(#f)"/></g>"#.to_string(),
        nested,
    ] {
        let s =
            format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200"><defs>{f}</defs>{body}</svg>"#);
        let doc = SvgDocument::parse(&s).unwrap();
        timed(|| doc.render_rgba(256, 256, Color::BLACK));
    }
}

/// Primitives whose results nothing reads are not computed: 60 unused
/// full-size convolutions cost nothing.
#[test]
fn unused_filter_primitives_are_skipped() {
    let kernel = vec!["1"; 225].join(" ");
    let prim = format!(r#"<feConvolveMatrix order="15" kernelMatrix="{kernel}" result="dead"/>"#);
    let s = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><filter id="f" x="0" y="0" width="1" height="1">{}<feFlood flood-color="red"/></filter><rect width="100" height="100" filter="url(#f)"/></svg>"#,
        prim.repeat(60)
    );
    let doc = SvgDocument::parse(&s).unwrap();
    let p = timed(|| doc.render_rgba(512, 512, Color::BLACK));
    assert_eq!(p.pixel(256, 256), Some(Color::rgb(255, 0, 0)));
    // Nor are they charged to the pixel-work budget.
    let opts = RenderOptions::default().limits(RenderLimits::default().max_pixel_work(512 * 512 * 20));
    let p = doc.render_rgba_with_options(512, 512, Color::BLACK, &opts).unwrap();
    assert_eq!(p.pixel(256, 256), Some(Color::rgb(255, 0, 0)));
}

/// `<use>` fan-out of an empty filtered group: 100k layers, no draws, so
/// `max_scene_commands` never applied.
fn empty_filtered_groups(levels: usize) -> SvgDocument {
    let mut s = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs><filter id="f" x="0" y="0" width="100" height="100" filterUnits="userSpaceOnUse"><feFlood flood-color="red" flood-opacity="0.01"/></filter><g id="l0" filter="url(#f)"/>"#,
    );
    for i in 1..=levels {
        let uses = format!(r##"<use href="#l{}"/>"##, i - 1).repeat(10);
        let _ = write!(s, r#"<g id="l{i}">{uses}</g>"#);
    }
    let _ = write!(s, r##"</defs><use href="#l{levels}"/></svg>"##);
    SvgDocument::parse(&s).unwrap()
}

#[test]
fn layers_count_against_the_command_limit() {
    let doc = empty_filtered_groups(3);
    let layers = |limit: usize| {
        let opts = RenderOptions::default().limits(RenderLimits::default().max_scene_commands(limit));
        let scene = doc.flatten_with_options(100, 100, Color::BLACK, &opts);
        scene
            .commands()
            .iter()
            .filter(|c| matches!(c, SceneCommand::PushLayer(_)))
            .count()
    };
    assert_eq!(layers(1_000_000), 1000);
    assert_eq!(layers(50), 50);
}

/// Overdraw is bounded without a cancel flag: 10k full-canvas
/// translucent rects from 1 KB took 26 s at 1024².
#[test]
fn pixel_work_budget_bounds_overdraw() {
    let mut s = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs><rect id="l0" width="100%" height="100%" fill="red" opacity="0.5"/>"#,
    );
    for i in 1..=4 {
        let uses = format!(r##"<use href="#l{}"/>"##, i - 1).repeat(10);
        let _ = write!(s, r#"<g id="l{i}">{uses}</g>"#);
    }
    s.push_str(r##"</defs><use href="#l4"/></svg>"##);
    let doc = SvgDocument::parse(&s).unwrap();
    let opts = RenderOptions::default().limits(RenderLimits::default().max_pixel_work(50 * 256 * 256));
    let p = timed(|| doc.render_rgba_with_options(256, 256, Color::BLACK, &opts)).unwrap();
    // The first draws still render.
    assert!(p.pixel(128, 128).is_some_and(|c| c.a > 200));
    // Filtered layers are charged too.
    let doc = empty_filtered_groups(5);
    let opts = RenderOptions::default().limits(RenderLimits::default().max_pixel_work(1 << 24));
    timed(|| doc.render_rgba_with_options(512, 512, Color::BLACK, &opts)).unwrap();
}

#[test]
fn fill_edge_budget_skips_monster_paths() {
    let mut s = String::from(r#"<svg viewBox="0 0 100 100"><path d="M0 0"#);
    for i in 0..10_000 {
        let _ = write!(s, " L{} {}", i % 100, (i * 13) % 100);
    }
    s.push_str(r#""/></svg>"#);
    let doc = SvgDocument::parse(&s).unwrap();
    let opts = RenderOptions::default().limits(RenderLimits::default().max_path_edges(1000));
    let pm = doc.render_rgba_with_options(32, 32, Color::BLACK, &opts).unwrap();
    assert!(pm.data().iter().all(|&b| b == 0), "over-budget fill must be skipped");
}

#[test]
fn cyclic_masks_are_rejected() {
    let svg = r##"<svg><mask id="m"><rect width="1" height="1" mask="url(#m)"/></mask><rect mask="url(#m)"/></svg>"##;
    assert!(matches!(SvgDocument::parse(svg), Err(SvgError::CyclicReference { .. })));
    let svg = r##"<svg><mask id="a"><g mask="url(#b)"/></mask><mask id="b"><g mask="url(#a)"/></mask></svg>"##;
    assert!(matches!(SvgDocument::parse(svg), Err(SvgError::CyclicReference { .. })));
}

#[test]
fn deep_mask_chains_and_mask_floods_are_bounded() {
    // A chain of masks, each masked by the next (nesting is capped).
    let mut s = String::from(r#"<svg viewBox="0 0 10 10">"#);
    for i in 0..60 {
        let _ = write!(
            s,
            r##"<mask id="m{i}" maskUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><rect width="10" height="10" fill="white" mask="url(#m{})"/></mask>"##,
            i + 1
        );
    }
    s.push_str(r##"<rect width="10" height="10" mask="url(#m0)"/></svg>"##);
    let doc = SvgDocument::parse(&s).unwrap();
    timed(|| doc.render_rgba(512, 512, Color::BLACK));

    // Thousands of masked elements, each mask covering the full canvas.
    let mut s = String::from(
        r#"<svg viewBox="0 0 100 100"><mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="100" height="100"><rect width="100" height="100" fill="white"/></mask>"#,
    );
    for i in 0..3000 {
        let _ = write!(
            s,
            r##"<rect x="{}" y="{}" width="1" height="1" mask="url(#m)"/>"##,
            i % 100,
            i / 100
        );
    }
    s.push_str("</svg>");
    let doc = SvgDocument::parse(&s).unwrap();
    timed(|| doc.render_rgba(1024, 1024, Color::BLACK));
}

#[test]
fn over_budget_masked_layer_is_hidden_not_revealed() {
    let svg = r##"<svg viewBox="0 0 10 10"><mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><rect width="10" height="10" fill="black"/></mask><rect width="10" height="10" fill="red" mask="url(#m)"/></svg>"##;
    let doc = SvgDocument::parse(svg).unwrap();
    let opts = RenderOptions::default().limits(RenderLimits::default().max_layer_bytes(64 * 64 * 8)); // only the base canvas fits
    let pm = doc.render_rgba_with_options(64, 64, Color::BLACK, &opts).unwrap();
    assert!(pm.data().iter().all(|&b| b == 0), "a black mask must hide the element");
}

#[test]
fn cyclic_patterns_are_rejected() {
    let svg = r##"<svg><pattern id="p" width="1" height="1"><rect width="1" height="1" fill="url(#p)"/></pattern><rect fill="url(#p)"/></svg>"##;
    assert!(matches!(SvgDocument::parse(svg), Err(SvgError::CyclicReference { .. })));
    let svg = r##"<svg><pattern id="a"><rect fill="url(#b)"/></pattern><pattern id="b"><rect stroke="url(#a)"/></pattern></svg>"##;
    assert!(matches!(SvgDocument::parse(svg), Err(SvgError::CyclicReference { .. })));
}

#[test]
fn pattern_chains_tiny_tiles_and_floods_are_bounded() {
    // Patterns nested 60 deep (nesting is capped).
    let mut s = String::from(r#"<svg viewBox="0 0 10 10">"#);
    for i in 0..60 {
        let _ = write!(
            s,
            r##"<pattern id="p{i}" patternUnits="userSpaceOnUse" width="5" height="5"><rect width="5" height="5" fill="url(#p{})"/></pattern>"##,
            i + 1
        );
    }
    s.push_str(r##"<rect width="10" height="10" fill="url(#p0)"/></svg>"##);
    let doc = SvgDocument::parse(&s).unwrap();
    timed(|| doc.render_rgba(512, 512, Color::BLACK));

    // Microscopic tiles over a large area.
    let svg = r##"<svg viewBox="0 0 10 10"><pattern id="p" patternUnits="userSpaceOnUse" width="0.000001" height="0.000001"><rect width="1" height="1" fill="red"/></pattern><rect width="10" height="10" fill="url(#p)"/></svg>"##;
    let doc = SvgDocument::parse(svg).unwrap();
    timed(|| doc.render_rgba(1024, 1024, Color::BLACK));

    // Huge tiles (capped resolution).
    let svg = r##"<svg viewBox="0 0 10 10"><pattern id="p" patternUnits="userSpaceOnUse" width="1e9" height="1e9"><rect width="1" height="1" fill="red"/></pattern><rect width="10" height="10" fill="url(#p)"/></svg>"##;
    let doc = SvgDocument::parse(svg).unwrap();
    timed(|| doc.render_rgba(512, 512, Color::BLACK));

    // A heavy pattern used by thousands of differently sized shapes.
    let mut s = String::from(r#"<svg viewBox="0 0 100 100"><pattern id="p" width="0.5" height="0.5">"#);
    for i in 0..300 {
        let _ = write!(s, r#"<circle cx="{}" cy="{}" r="2"/>"#, i % 20, i / 20);
    }
    s.push_str("</pattern>");
    for i in 0..3000 {
        let _ = write!(
            s,
            r##"<rect x="{}" y="{}" width="{}" height="1" fill="url(#p)"/>"##,
            i % 100,
            i / 100 % 100,
            1 + i % 7
        );
    }
    s.push_str("</svg>");
    let doc = SvgDocument::parse(&s).unwrap();
    timed(|| doc.render_rgba(512, 512, Color::BLACK));
}

#[test]
fn cyclic_markers_are_rejected_and_marker_floods_bounded() {
    let svg = r##"<svg><marker id="m"><path d="M0 0L1 1" marker-end="url(#m)"/></marker><path d="M0 0L1 1" marker-end="url(#m)"/></svg>"##;
    assert!(matches!(SvgDocument::parse(svg), Err(SvgError::CyclicReference { .. })));

    // A marker with 200 shapes on a polyline with 50k vertices.
    let mut s = String::from(r#"<svg viewBox="0 0 100 100"><marker id="m" markerWidth="10" markerHeight="10">"#);
    for i in 0..200 {
        let _ = write!(s, r#"<circle cx="{}" cy="{}" r="1"/>"#, i % 10, i / 20);
    }
    s.push_str(r##"</marker><polyline fill="none" stroke="black" style="marker: url(#m)" points=""##);
    for i in 0..50_000 {
        let _ = write!(s, "{} {} ", i % 100, (i * 7) % 100);
    }
    s.push_str(r#""/></svg>"#);
    let doc = SvgDocument::parse(&s).unwrap();
    timed(|| doc.render_rgba(256, 256, Color::BLACK));
}

#[test]
fn scene_command_budget_caps_amplification() {
    let mut s = String::from(r#"<svg viewBox="0 0 10 10"><defs><rect id="r" width="1" height="1"/></defs>"#);
    s.push_str(&r##"<use href="#r"/>"##.repeat(1000));
    s.push_str("</svg>");
    let doc = SvgDocument::parse(&s).unwrap();
    let opts = RenderOptions::default().limits(RenderLimits::default().max_scene_commands(100));
    let scene = doc.flatten_with_options(10, 10, Color::BLACK, &opts);
    let draws = scene
        .commands()
        .iter()
        .filter(|c| matches!(c, SceneCommand::Fill(_) | SceneCommand::Stroke(_)))
        .count();
    assert_eq!(draws, 100);
}

#[test]
fn non_scaling_stroke_copies_are_charged() {
    let mut s = String::from(
        r#"<svg viewBox="0 0 100 100"><defs><path id="p" vector-effect="non-scaling-stroke" stroke="black" fill="none" d="M0 0"#,
    );
    for i in 0..20_000 {
        let _ = write!(s, " L{} {}", i % 100, (i * 3) % 100);
    }
    s.push_str(r#""/></defs>"#);
    s.push_str(&r##"<use href="#p"/>"##.repeat(150));
    s.push_str("</svg>");
    let doc = SvgDocument::parse(&s).unwrap();
    timed(|| doc.flatten(256, 256, Color::BLACK));
}

#[test]
fn backtracking_selectors_are_budgeted() {
    // Deep tree + long descendant chain: classic exponential backtracking.
    let mut s = String::from("<svg><style>");
    s.push_str(&"g ".repeat(30));
    s.push_str("rect.miss { fill: red }</style>");
    s.push_str(&"<g>".repeat(120));
    s.push_str(&r#"<rect class="miss"/>"#.repeat(200));
    s.push_str(&"</g>".repeat(120));
    s.push_str("</svg>");
    let r = timed(|| SvgDocument::parse(&s));
    assert!(r.is_ok() || matches!(r, Err(SvgError::StyleTooComplex { .. })));

    // Wide tree + long general-sibling chain.
    let mut s = String::from("<svg><style>");
    s.push_str(&"rect ~ ".repeat(30));
    s.push_str("circle { fill: red }</style><g>");
    s.push_str(&"<rect/>".repeat(5000));
    s.push_str(&"<circle/>".repeat(200));
    s.push_str("</g></svg>");
    let r = timed(|| SvgDocument::parse(&s));
    assert!(r.is_ok() || matches!(r, Err(SvgError::StyleTooComplex { .. })));
}

/// `(:not(L))×15 :is(L)` where `L` is 16 copies of `e`: false for `<g>` only
/// after testing every compound nested inside it.
fn nested_logical(e: &str) -> String {
    let list = [e; 16].join(",");
    format!("{}:is({list})", format!(":not({list})").repeat(15))
}

#[test]
fn nested_logical_pseudo_classes_are_bounded() {
    // Two levels of 16 × 16 nesting (65 536 compounds) in one
    // rule, matched against every element. This used to be charged ~2 work
    // units per element while doing 65 536 compound tests.
    let rule = nested_logical(&nested_logical("a"));
    let svg = format!(
        r#"<svg><style>{rule} {{ fill: red }}</style>{}</svg>"#,
        "<g/>".repeat(10_000)
    );
    let r = timed(|| SvgDocument::parse(&svg));
    assert!(r.is_ok() || matches!(r, Err(SvgError::StyleTooComplex { .. })));
}

#[test]
fn nested_compound_work_is_charged() {
    // One rule of 1 + 16 × 16 compounds (under the per-selector cap), all
    // tested against each of 1 000 elements: ~257 000 units of real work,
    // which used to be charged as ~1 000.
    let rule = format!(":not({})", ["a"; 16].join(",")).repeat(16);
    let svg = format!(
        r#"<svg><style>{rule} {{ fill: red }}</style>{}</svg>"#,
        "<g/>".repeat(1000)
    );
    let opts = ParseOptions::default().max_css_work(200_000);
    let err = timed(|| SvgDocument::parse_with_options(&svg, &opts)).unwrap_err();
    assert_eq!(err, SvgError::StyleTooComplex { limit: 200_000 });
    let opts = ParseOptions::default().max_css_work(300_000);
    timed(|| SvgDocument::parse_with_options(&svg, &opts)).unwrap();
}

struct TinyOutliner;

impl svg_flat::GlyphOutliner for TinyOutliner {
    fn outline(&self, req: &svg_flat::TextRequest<'_>) -> Option<svg_flat::TextOutline> {
        let n = req.text.chars().count() as f32;
        Some(svg_flat::TextOutline::new(
            svg_flat::Path::rect(0.0, -1.0, n, 1.0, 0.0, 0.0),
            n,
        ))
    }
}

#[test]
fn per_glyph_text_floods_are_bounded() {
    let n = 100_000;
    let dx = vec!["0.01"; n].join(" ");
    let s = format!(
        r##"<svg viewBox="0 0 100 100"><path id="p" d="M0 0{}"/>
            <text x="0" y="50" dx="{dx}" rotate="1 2 3">{}</text>
            <text><textPath href="#p">{}</textPath></text></svg>"##,
        " l0.002 0.002".repeat(50_000),
        "x".repeat(n),
        "y".repeat(n)
    );
    let doc = SvgDocument::parse(&s).unwrap();
    let opts = RenderOptions::default().glyph_outliner(Some(&TinyOutliner));
    timed(|| doc.render_rgba_with_options(128, 128, Color::BLACK, &opts).unwrap());
}

#[test]
fn hostile_filters_are_bounded() {
    let cases = [
        r#"<feGaussianBlur stdDeviation="1e9"/>"#.to_string(),
        r#"<feMorphology operator="dilate" radius="1e9"/>"#.to_string(),
        r#"<feMorphology radius="-5"/>"#.to_string(),
        r#"<feConvolveMatrix order="1000" kernelMatrix="1"/>"#.to_string(),
        r#"<feTurbulence baseFrequency="0.05" numOctaves="1000000000"/>"#.to_string(),
        r#"<feOffset dx="1e30" dy="-1e30"/>"#.to_string(),
        r#"<feDisplacementMap scale="1e30" in2="SourceGraphic"/>"#.to_string(),
        r#"<feComponentTransfer><feFuncR type="table" tableValues=""/><feFuncA type="gamma" exponent="1e30"/></feComponentTransfer>"#.to_string(),
        r#"<feTile in="nothing"/>"#.to_string(),
        r#"<feTurbulence baseFrequency="1e30 1e-30" stitchTiles="stitch" numOctaves="10" seed="-1e30"/>"#.to_string(),
        r#"<feTurbulence baseFrequency="0.01" stitchTiles="stitch" numOctaves="10" x="1e20" width="5"/>"#.to_string(),
        r#"<feDiffuseLighting><feDistantLight/></feDiffuseLighting>"#.to_string(),
        r#"<feBlend in="a" in2="b"/>"#.repeat(200),
    ];
    for prims in cases {
        let s = format!(
            r##"<svg viewBox="0 0 100 100"><filter id="f" filterUnits="userSpaceOnUse" x="-1e9" y="-1e9" width="2e9" height="2e9">{prims}</filter><rect width="50" height="50" filter="url(#f)"/></svg>"##
        );
        let doc = SvgDocument::parse(&s).unwrap();
        timed(|| doc.render_rgba(512, 512, Color::BLACK));
    }

    // Thousands of blurred elements.
    let mut s =
        String::from(r#"<svg viewBox="0 0 100 100"><filter id="b"><feGaussianBlur stdDeviation="1"/></filter>"#);
    for i in 0..3000 {
        let _ = write!(
            s,
            r##"<rect x="{}" y="{}" width="1" height="1" filter="url(#b)"/>"##,
            i % 100,
            i / 100
        );
    }
    s.push_str("</svg>");
    let doc = SvgDocument::parse(&s).unwrap();
    timed(|| doc.render_rgba(1024, 1024, Color::BLACK));

    // External references inside filter lists are rejected.
    let s = r#"<svg><rect filter="blur(2px) url(http://evil/f.svg#x)"/></svg>"#;
    assert!(matches!(SvgDocument::parse(s), Err(SvgError::ExternalReference { .. })));
}

#[test]
fn crossing_sort_worst_cases_are_bounded() {
    // 20k thin slivers all starting on the same scanline (a burst of new
    // edges), then an "X" fan whose edge order fully inverts every row.
    // Sized to stay well inside the time bound on slow CI runners.
    let mut s = String::from(r#"<svg viewBox="0 0 1000 1000"><path d=""#);
    for i in 0..20_000 {
        let x = (i % 1000) as f32 + (i / 1000) as f32 * 0.001;
        let _ = write!(s, "M{x} 0 L{} 1000 L{} 1000 Z ", x + 0.0005, x + 0.0002);
    }
    for i in 0..1_000 {
        let _ = write!(s, "M{} 0 L{} 1000 L{} 1000 Z ", i, 1000 - i, 999 - i);
    }
    s.push_str(r#""/></svg>"#);
    let doc = SvgDocument::parse(&s).unwrap();
    timed(|| doc.render_rgba(512, 512, Color::BLACK));
}

/// Runs `f` on a thread with a 256 KiB stack (a stack overflow aborts the
/// test process, so this fails loudly if rendering recurses per level).
fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn maximum_nesting_fits_a_small_thread_stack() {
    // The deepest document the ceiling allows (nested groups, each with
    // opacity, a mask and a filter, so every level also starts a nested
    // walk and a bounding-box walk) renders on a 256 KiB thread.
    // Expanded depth = svg + groups + rect, plus the referenced subtrees.
    let depth = svg_flat::MAX_DEPTH_CEILING - 4;
    let mut s = String::from(
        r#"<svg viewBox="0 0 10 10"><defs><mask id="m"><rect width="10" height="10" fill="white"/></mask><filter id="f"><feOffset dx="1"/></filter></defs>"#,
    );
    s.push_str(&r#"<g opacity="0.99" mask="url(#m)" filter="url(#f)">"#.repeat(depth));
    s.push_str(r#"<rect width="10" height="10"/>"#);
    s.push_str(&"</g>".repeat(depth));
    s.push_str("</svg>");
    let opts = ParseOptions::default().max_depth(svg_flat::MAX_DEPTH_CEILING);
    let doc = SvgDocument::parse_with_options(&s, &opts).unwrap();
    let pm = timed(|| on_small_stack(move || doc.render_rgba(64, 64, Color::BLACK)));
    assert_eq!(pm.width(), 64);
    // Without the opt-in, the default limit rejects it at parse time.
    assert!(matches!(SvgDocument::parse(&s), Err(SvgError::TooDeep { .. })));
}

#[test]
fn nested_subrenders_at_maximum_depth_fit_a_small_thread_stack() {
    // Every kind of nested walk, chained until each nesting cap is hit
    // (8 masks, 4 patterns, 4 markers, 2 `feImage`s): each level's content
    // is a deep group around the element that references the next level,
    // so the tree depth also approaches the ceiling.
    let kinds = "MPKFMPKFMPKMPKMMMM";
    let deep = 200;
    let reference = |kind: u8, i: usize| match kind {
        b'M' => format!(r#"<rect width="32" height="32" fill="white" mask="url(#n{i})"/>"#),
        b'P' => format!(r#"<rect width="32" height="32" fill="url(#n{i})"/>"#),
        b'K' => format!(r#"<path d="M1 1L4 7L7 1" stroke="white" marker-mid="url(#n{i})"/>"#),
        _ => format!(r#"<rect width="4" height="4" filter="url(#n{i})"/>"#),
    };
    let mut defs = String::new();
    for (i, kind) in kinds.bytes().enumerate() {
        let inner = kinds.as_bytes().get(i + 1).map_or_else(
            || r#"<rect width="2" height="2" fill="white"/>"#.to_owned(),
            |&k| reference(k, i + 1),
        );
        let content = format!("{}{inner}{}", "<g>".repeat(deep), "</g>".repeat(deep));
        let _ = match kind {
            b'M' => write!(defs, r#"<mask id="n{i}">{content}</mask>"#),
            b'P' => write!(
                defs,
                r#"<pattern id="n{i}" width="8" height="8" patternUnits="userSpaceOnUse">{content}</pattern>"#
            ),
            b'K' => write!(
                defs,
                r#"<marker id="n{i}" markerWidth="4" markerHeight="4">{content}</marker>"#
            ),
            _ => write!(
                defs,
                r##"<filter id="n{i}"><feImage href="#c{i}"/></filter><g id="c{i}">{content}</g>"##
            ),
        };
    }
    let s = format!(
        r#"<svg viewBox="0 0 32 32"><defs>{defs}</defs>{}</svg>"#,
        reference(kinds.as_bytes()[0], 0)
    );
    let opts = ParseOptions::default().max_depth(svg_flat::MAX_DEPTH_CEILING);
    let doc = SvgDocument::parse_with_options(&s, &opts).unwrap();
    let pm = timed(|| on_small_stack(move || doc.render_rgba(32, 32, Color::BLACK)));
    assert_eq!(pm.width(), 32);
}

#[test]
fn scene_building_is_cancellable() {
    // A document whose scene takes a while to build: markers on many vertices.
    let mut s = String::from(r#"<svg viewBox="0 0 100 100"><marker id="m" markerWidth="4" markerHeight="4">"#);
    for i in 0..20 {
        let _ = write!(s, r#"<circle cx="{}" cy="1" r="1"/>"#, i % 4);
    }
    s.push_str(r##"</marker><polyline fill="none" stroke="black" style="marker: url(#m)" points=""##);
    for i in 0..40_000 {
        let _ = write!(s, "{} {} ", i % 100, (i * 7) % 100);
    }
    s.push_str(r#""/></svg>"#);
    let doc = SvgDocument::parse(&s).unwrap();

    // Already cancelled: nothing is built.
    let cancel = AtomicBool::new(true);
    let opts = RenderOptions::default().cancel(Some(&cancel));
    assert_eq!(
        doc.try_flatten_with_options(64, 64, Color::BLACK, &opts),
        Err(SvgError::Cancelled)
    );
    assert!(
        doc.flatten_with_options(64, 64, Color::BLACK, &opts)
            .commands()
            .is_empty()
    );

    // Cancelled from another thread while building: stops early.
    let full = std::time::Instant::now();
    let complete = doc.flatten(64, 64, Color::BLACK);
    let full = full.elapsed();
    assert!(complete.commands().len() > 100_000);
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&cancel);
    let doc = std::sync::Arc::new(doc);
    let worker = {
        let doc = std::sync::Arc::clone(&doc);
        std::thread::spawn(move || {
            let opts = RenderOptions::default().cancel(Some(&flag));
            let t = std::time::Instant::now();
            let r = doc.try_flatten_with_options(64, 64, Color::BLACK, &opts);
            (r.is_err(), t.elapsed())
        })
    };
    std::thread::sleep(full / 10);
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let (was_cancelled, took) = worker.join().unwrap();
    assert!(was_cancelled);
    assert!(took < full, "cancelled build took {took:?}, full build {full:?}");
}

#[test]
fn depth_ceiling_cannot_be_lifted() {
    let doc = |depth: usize| {
        format!(
            r#"<svg viewBox="0 0 1 1">{}<rect width="1" height="1"/>{}</svg>"#,
            "<g>".repeat(depth),
            "</g>".repeat(depth)
        )
    };
    let lifted = ParseOptions::default().max_depth(1_000_000);
    // Beyond the ceiling: rejected even though the options allow it.
    assert_eq!(
        SvgDocument::parse_with_options(&doc(svg_flat::MAX_DEPTH_CEILING + 100), &lifted).unwrap_err(),
        SvgError::TooDeep {
            limit: svg_flat::MAX_DEPTH_CEILING
        }
    );
    // At the ceiling: renders on a small thread stack.
    let parsed = SvgDocument::parse_with_options(&doc(svg_flat::MAX_DEPTH_CEILING - 3), &lifted).unwrap();
    let pm = on_small_stack(move || parsed.render_rgba(8, 8, Color::BLACK));
    assert_eq!(pm.pixel(4, 4).unwrap().a, 255);
}

#[test]
fn hostile_lighting_parameters() {
    for prim in [
        r#"<feDiffuseLighting surfaceScale="1e38" diffuseConstant="1e38"><fePointLight x="nan" y="inf" z="-1e38"/></feDiffuseLighting>"#,
        r#"<feSpecularLighting specularExponent="128" specularConstant="1e30"><feSpotLight z="1e-38" specularExponent="1e30" limitingConeAngle="nan"/></feSpecularLighting>"#,
        r#"<feSpecularLighting specularExponent="1000"><feDistantLight azimuth="1e30" elevation="-1e30"/></feSpecularLighting>"#,
        r#"<feDiffuseLighting surfaceScale="inf"><feSpotLight pointsAtX="1e38" specularExponent="-1e38"/></feDiffuseLighting>"#,
    ] {
        let svg = format!(
            r#"<svg width="16" height="16"><filter id="f">{prim}</filter><circle cx="8" cy="8" r="6" filter="url(#f)"/></svg>"#
        );
        let doc = SvgDocument::parse(&svg).unwrap();
        let pm = doc.render_rgba(16, 16, Color::BLACK);
        assert_eq!(pm.data().len(), 16 * 16 * 4);
    }
}

#[test]
fn hostile_filter_regions_near_the_canvas_edges() {
    // Regions far larger than the canvas, non-finite or huge parameters and
    // transforms, placed across every edge: edge bleed stays capped (by
    // MAX_FILTER_BLEED, the area factor and MAX_FILTER_PIXELS) and fast.
    let regions = [
        r#"filterUnits="userSpaceOnUse" x="-1e30" y="-1e30" width="1e31" height="1e31""#,
        r#"filterUnits="userSpaceOnUse" x="-1e6" y="-5" width="2e6" height="10""#,
        r#"filterUnits="userSpaceOnUse" x="-inf" y="nan" width="inf" height="1e38""#,
        r#"x="-1000" y="-1000" width="2000" height="2000""#,
    ];
    let prims = [
        r#"<feOffset dx="1e9" dy="-1e9"/>"#,
        r#"<feOffset dx="-30" dy="30"/>"#,
        r#"<feGaussianBlur stdDeviation="1e6"/>"#,
        r#"<feMorphology operator="dilate" radius="1e5"/>"#,
        r#"<feTile/>"#,
        r#"<feConvolveMatrix order="15" kernelMatrix="1"/>"#,
        r#"<feTurbulence baseFrequency="0.5" numOctaves="10"/><feDisplacementMap in="SourceGraphic" scale="1e9"/>"#,
    ];
    let placements = [
        r#"x="-50" y="-50" width="60" height="60""#,
        r#"x="250" y="250" width="60" height="60""#,
        r#"x="-1e7" y="100" width="2e7" height="5" transform="rotate(30 128 128)""#,
        r#"x="0" y="0" width="1" height="1" transform="scale(1e6)""#,
    ];
    for region in regions {
        for prim in prims {
            for at in placements {
                let svg = format!(
                    r#"<svg width="256" height="256"><filter id="f" {region}>{prim}</filter><rect {at} fill="blue" filter="url(#f)"/></svg>"#
                );
                let doc = SvgDocument::parse(&svg).unwrap();
                let pm = timed(|| doc.render_rgba(64, 64, Color::BLACK));
                assert_eq!(pm.data().len(), 64 * 64 * 4);
            }
        }
    }
}

#[test]
fn nested_bleeding_filters_are_bounded() {
    // Many nested filtered groups, each region reaching far past the canvas
    // on every side: each layer grows at most by the bleed caps, and the
    // layer depth and byte limits still apply.
    let depth = 60;
    let mut s = String::from(
        r#"<svg width="64" height="64"><filter id="f" filterUnits="userSpaceOnUse" x="-5000" y="-5000" width="10064" height="10064"><feOffset dx="1" dy="1"/><feGaussianBlur stdDeviation="2"/></filter>"#,
    );
    s.push_str(&r#"<g filter="url(#f)">"#.repeat(depth));
    s.push_str(r#"<rect x="-100" y="-100" width="300" height="300" fill="blue"/>"#);
    s.push_str(&"</g>".repeat(depth));
    s.push_str("</svg>");
    let doc = SvgDocument::parse(&s).unwrap();
    let pm = timed(|| doc.render_rgba(64, 64, Color::BLACK));
    // Content covers the canvas and beyond, so blurring keeps it opaque.
    assert_eq!(pm.pixel(32, 32).unwrap().a, 255);
    for limit in [64 * 64 * 8, 1 << 20, 1 << 24] {
        let opts = RenderOptions::default().limits(RenderLimits::default().max_layer_bytes(limit));
        let pm = timed(|| doc.render_rgba_with_options(64, 64, Color::BLACK, &opts).unwrap());
        assert_eq!(pm.data().len(), 64 * 64 * 4);
    }
}

/// An outliner whose Unicode answers and metrics are garbage.
struct HostileOutliner {
    mode: u8,
    calls: std::sync::atomic::AtomicUsize,
}

impl svg_flat::GlyphOutliner for HostileOutliner {
    fn outline(&self, req: &svg_flat::TextRequest<'_>) -> Option<svg_flat::TextOutline> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let n = req.text.chars().count() as f32;
        let advance = match self.mode % 3 {
            0 => f32::NAN,
            1 => f32::INFINITY,
            _ => -1e30,
        };
        let mut path = svg_flat::Path::rect(0.0, -1.0, n, 1.0, 0.0, 0.0);
        if self.mode == 4 {
            path = svg_flat::Path::rect(f32::NAN, f32::INFINITY, 1e30, f32::NAN, 0.0, 0.0);
        }
        Some(svg_flat::TextOutline::new(path, advance))
    }

    fn grapheme_boundaries(&self, text: &str) -> Vec<usize> {
        match self.mode {
            // Out of range, inside chars, reversed and duplicated.
            0 => (0..text.len() + 64)
                .rev()
                .flat_map(|i| [i, i, usize::MAX, i * 3])
                .collect(),
            // Far more entries than the text has bytes.
            1 => vec![usize::MAX; 4 << 20],
            // Nothing at all: the whole run is one cluster.
            2 => Vec::new(),
            _ => vec![1, 0, 1, 7, 3, 3, 2],
        }
    }

    fn bidi_levels(&self, text: &str, _rtl: bool) -> Vec<u8> {
        let n = text.chars().count();
        match self.mode {
            // Absurd levels.
            0 => (0..n).map(|i| (i * 37 % 256) as u8).collect(),
            // Wrong lengths.
            1 => vec![255; n * 2 + 1],
            2 => Vec::new(),
            _ => vec![1; n.saturating_sub(1)],
        }
    }
}

#[test]
fn hostile_glyph_outliners_are_harmless() {
    let n = 50_000;
    let s = format!(
        r##"<svg viewBox="0 0 100 100"><path id="p" d="M0 50 h100"/>
            <text x="0 1 2" y="50" dx="1" rotate="5" letter-spacing="1" word-spacing="2"
                  writing-mode="tb" direction="rtl" unicode-bidi="bidi-override"
                  text-decoration="underline overline line-through" baseline-shift="super">
              {} <tspan direction="ltr" unicode-bidi="isolate" baseline-shift="-50%">e{}</tspan>
              <tspan unicode-bidi="embed">{}</tspan></text>
            <text text-anchor="middle"><textPath href="#p">{}</textPath></text></svg>"##,
        "\u{5d0}b\u{301} \u{a0}".repeat(n / 5),
        "\u{301}".repeat(n),
        "\u{1f469}\u{200d}".repeat(n / 2),
        "y\u{301}".repeat(n / 2)
    );
    let doc = SvgDocument::parse(&s).unwrap();
    for mode in 0..5 {
        let outliner = HostileOutliner { mode, calls: 0.into() };
        let opts = RenderOptions::default().glyph_outliner(Some(&outliner));
        timed(|| {
            let pm = doc.render_rgba_with_options(64, 64, Color::BLACK, &opts).unwrap();
            assert_eq!(pm.width(), 64);
        });
        // Spacing shapes cluster by cluster: the text really was laid out
        // (mode 0 gives every boundary among its garbage; the others give
        // few or none, so a run is one or a few clusters).
        let calls = outliner.calls.into_inner();
        assert!(calls > 1000 || mode != 0, "mode {mode}: {calls} calls");
    }
}

#[test]
fn huge_text_stays_bounded() {
    // Past MAX_TEXT_CHARS (2^20): the rest is dropped, and every cluster
    // carries combining marks so the cluster code sees long runs.
    let s = format!(
        r#"<svg viewBox="0 0 100 100"><text y="50" letter-spacing="0.1">{}</text></svg>"#,
        "a\u{301}\u{302}".repeat(400_000)
    );
    let doc = SvgDocument::parse(&s).unwrap();
    let opts = RenderOptions::default().glyph_outliner(Some(&TinyOutliner));
    timed(|| doc.render_rgba_with_options(64, 64, Color::BLACK, &opts).unwrap());
}

/// Alternates the highest and lowest bidi levels on every character, so
/// every reordering pass touches the whole text.
struct DeepBidiOutliner(std::sync::atomic::AtomicUsize);

impl svg_flat::GlyphOutliner for DeepBidiOutliner {
    fn outline(&self, req: &svg_flat::TextRequest<'_>) -> Option<svg_flat::TextOutline> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        TinyOutliner.outline(req)
    }

    fn bidi_levels(&self, text: &str, _rtl: bool) -> Vec<u8> {
        text.chars()
            .enumerate()
            .map(|(i, _)| if i % 2 == 0 { 255 } else { 1 })
            .collect()
    }
}

#[test]
fn deep_bidi_levels_are_bounded() {
    let s = format!(
        r#"<svg viewBox="0 0 100 100"><text y="50">{}</text>
           <text y="60" unicode-bidi="bidi-override">{}</text></svg>"#,
        "ab".repeat(1 << 19),
        r#"<tspan unicode-bidi="isolate" direction="rtl">x</tspan>"#.repeat(20_000)
    );
    let doc = SvgDocument::parse_with_options(&s, &ParseOptions::default().max_nodes(100_000)).unwrap();
    let outliner = DeepBidiOutliner(0.into());
    let opts = RenderOptions::default().glyph_outliner(Some(&outliner));
    timed(|| doc.render_rgba_with_options(64, 64, Color::BLACK, &opts).unwrap());
    // Every level change starts a shaping run.
    assert!(outliner.0.into_inner() >= 1 << 20);
}

#[test]
fn nested_text_decorations_are_bounded() {
    // 30 nested decorated tspans over 200k individually spaced clusters
    // would be 18M rectangles without MAX_DECORATION_RECTS.
    let open = r#"<tspan text-decoration="underline overline line-through" baseline-shift="1">"#.repeat(30);
    let s = format!(
        r#"<svg viewBox="0 0 100 100"><text y="50" letter-spacing="0.001">{open}{}{}</text></svg>"#,
        "x".repeat(200_000),
        "</tspan>".repeat(30)
    );
    let doc = SvgDocument::parse(&s).unwrap();
    let opts = RenderOptions::default().glyph_outliner(Some(&TinyOutliner));
    timed(|| doc.render_rgba_with_options(64, 64, Color::BLACK, &opts).unwrap());
}

// ---- Programmatic scenes -----------------------------------------------------

fn unit_fill(t: svg_flat::Transform, paint: Paint) -> svg_flat::FillCommand {
    svg_flat::FillCommand::new(
        svg_flat::Path::rect(0.0, 0.0, 8.0, 8.0, 0.0, 0.0),
        t,
        paint,
        svg_flat::FillRule::NonZero,
    )
}

#[test]
fn unbalanced_hand_built_layers_render_bounded() {
    use svg_flat::{LayerCommand, Transform, VectorScene};
    // Thousands of stray pops, then thousands of layers never closed.
    let mut cmds: Vec<SceneCommand> = (0..5_000).map(|_| SceneCommand::PopLayer).collect();
    for _ in 0..5_000 {
        cmds.push(SceneCommand::PushLayer(LayerCommand::new(0.99)));
        cmds.push(SceneCommand::Fill(unit_fill(
            Transform::IDENTITY,
            Paint::Solid(Color::BLACK),
        )));
    }
    let scene = VectorScene::new(16, 16, cmds);
    assert_eq!(scene.open_layers(), 5_000);
    let pm = timed(|| scene.render());
    assert_eq!(pm.width(), 16);

    // The builder refuses to nest past its ceiling and to pop what is not open.
    let mut scene = VectorScene::new(16, 16, Vec::new());
    let limit = svg_flat::scene::MAX_LAYER_NESTING;
    for _ in 0..limit {
        scene.push_layer(LayerCommand::new(0.5)).unwrap();
    }
    assert_eq!(
        scene.push_layer(LayerCommand::new(0.5)),
        Err(SvgError::LayerNesting { limit })
    );
    scene
        .push_fill(unit_fill(Transform::IDENTITY, Paint::Solid(Color::BLACK)))
        .unwrap();
    timed(|| scene.render());
    for _ in 0..limit {
        scene.pop_layer().unwrap();
    }
    assert_eq!(scene.pop_layer(), Err(SvgError::UnbalancedLayer));
}

#[test]
fn huge_programmatic_scenes_stop_at_the_command_limit() {
    use svg_flat::{Transform, VectorScene};
    let limits = RenderLimits::default().max_scene_commands(50_000);
    let mut scene = VectorScene::new(64, 64, Vec::new()).with_limits(limits);
    let path = std::sync::Arc::new(svg_flat::Path::rect(0.0, 0.0, 1.0, 1.0, 0.0, 0.0));
    let mut pushed = 0usize;
    let err = timed(|| {
        loop {
            let f = svg_flat::FillCommand::new(
                path.clone(),
                Transform::translate((pushed % 64) as f32, (pushed / 64 % 64) as f32),
                Paint::Solid(Color::BLACK),
                svg_flat::FillRule::NonZero,
            );
            match scene.push_fill(f) {
                Ok(()) => pushed += 1,
                Err(e) => break e,
            }
        }
    });
    assert_eq!(err, SvgError::SceneCommandLimit { limit: 50_000 });
    assert_eq!(pushed, 50_000);
    let opts = svg_flat::RasterOptions::default().limits(limits);
    timed(|| svg_flat::render_scene_with_options(&scene, &opts)).unwrap();
}

/// An outliner that cancels the build it is called from, mid-document.
struct CancelOnText<'a>(&'a AtomicBool);

impl svg_flat::GlyphOutliner for CancelOnText<'_> {
    fn outline(&self, req: &svg_flat::TextRequest<'_>) -> Option<svg_flat::TextOutline> {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        let fs = req.font_size;
        Some(svg_flat::TextOutline::new(
            svg_flat::Path::rect(0.0, -fs, fs, fs, 0.0, 0.0),
            fs,
        ))
    }
}

#[test]
fn cancellation_never_poisons_document_or_rasterizer_caches() {
    use svg_flat::{Pixmap, RasterOptions, Rasterizer, VectorScene};
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
        <linearGradient id="g"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient>
        <path d="M0 0h16v16z" fill="url(#g)"/><text x="2" y="20">a</text>
        <polygon points="16,16 32,16 32,32" fill="url(#g)"/><path id="late" d="M0 32h8v-8z"/></svg>"##;
    let doc = SvgDocument::parse(svg).unwrap();
    let fresh = SvgDocument::parse(svg).unwrap().flatten(32, 32, Color::BLACK);
    for _ in 0..3 {
        let flag = AtomicBool::new(false);
        let outliner = CancelOnText(&flag);
        let opts = RenderOptions::default()
            .glyph_outliner(Some(&outliner))
            .cancel(Some(&flag));
        assert_eq!(
            doc.try_flatten_with_options(32, 32, Color::BLACK, &opts),
            Err(SvgError::Cancelled)
        );
        // Whatever was cached before the cancel, the next frame is complete.
        assert_eq!(doc.flatten(32, 32, Color::BLACK).render(), fresh.render());
    }
    // A cancelled frame leaves the rasterizer ready for the next one.
    let mut raster = Rasterizer::new();
    let mut pm = Pixmap::empty();
    let mut scene = VectorScene::default();
    doc.flatten_into(&mut scene, 32, 32, Color::BLACK, &RenderOptions::default());
    let stop = AtomicBool::new(true);
    let cancelled = RasterOptions::default().cancel(Some(&stop));
    assert_eq!(
        raster.render_into(&scene, &mut pm, &cancelled),
        Err(SvgError::Cancelled)
    );
    raster.render_into(&scene, &mut pm, &RasterOptions::default()).unwrap();
    assert_eq!(pm, fresh.render());
}

#[test]
fn embedding_documents_is_bounded() {
    use svg_flat::{LayerCommand, Transform, VectorScene};
    // A document that embeds itself as an SVG image (base64 of a document
    // with the same structure) stops at the image nesting cap.
    let inner = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8"/></svg>"#;
    let mut svg = inner.to_string();
    for _ in 0..6 {
        let b64 = base64(svg.as_bytes());
        svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="data:image/svg+xml;base64,{b64}"/></svg>"#
        );
    }
    let nested = SvgDocument::parse(&svg).unwrap();
    let opts = RenderOptions::default();
    let mut scene = VectorScene::new(64, 64, Vec::new());
    timed(|| scene.push_document(&nested, Transform::IDENTITY, Color::BLACK, &opts)).unwrap();

    // Repeated embedding is bounded by the scene budget ...
    let big: String = std::iter::once(r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">"#.to_string())
        .chain((0..2_000).map(|i| format!(r#"<rect x="{}" width="1" height="1"/>"#, i % 8)))
        .chain(std::iter::once("</svg>".to_string()))
        .collect();
    let big = SvgDocument::parse(&big).unwrap();
    let mut scene =
        VectorScene::new(64, 64, Vec::new()).with_limits(RenderLimits::default().max_scene_commands(10_000));
    let mut embeds = 0;
    let err = timed(|| {
        loop {
            match scene.push_document(&big, Transform::translate(embeds as f32, 0.0), Color::BLACK, &opts) {
                Ok(()) => embeds += 1,
                Err(e) => break e,
            }
        }
    });
    assert_eq!(err, SvgError::SceneCommandLimit { limit: 10_000 });
    assert_eq!(embeds, 4);
    // ... and a full scene does not even build the document again.
    let mut full = VectorScene::new(8, 8, Vec::new()).with_limits(RenderLimits::default().max_scene_commands(1));
    full.push_fill(unit_fill(Transform::IDENTITY, Paint::Solid(Color::BLACK)))
        .unwrap();
    assert!(
        full.push_document(&big, Transform::IDENTITY, Color::BLACK, &opts)
            .is_err()
    );

    // Deep embedding: documents inside thousands of open layers hit the
    // nesting ceiling instead of growing without bound.
    let mut deep = VectorScene::new(8, 8, Vec::new());
    for _ in 0..svg_flat::scene::MAX_LAYER_NESTING {
        deep.push_layer(LayerCommand::new(1.0)).unwrap();
    }
    assert!(matches!(
        deep.push_document(&big, Transform::IDENTITY, Color::BLACK, &opts),
        Err(SvgError::LayerNesting { .. })
    ));
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= c.len() {
                T[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

#[test]
fn non_finite_colors_transforms_and_opacities_are_harmless() {
    use svg_flat::{GradientStop, LayerCommand, LinearGradient, StrokeCommand, StrokeStyle, Transform, VectorScene};
    let bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e38, -1e38];
    let mut scene = VectorScene::new(16, 16, Vec::new());
    let doc = SvgDocument::parse(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4"/></svg>"#,
    )
    .unwrap();
    for &v in &bad {
        let color = Color::oklch(v, v, v, v);
        let mut g = LinearGradient::new(
            0.0,
            0.0,
            v,
            v,
            vec![GradientStop::new(v, color), GradientStop::new(0.5, Color::BLACK)],
        );
        g.opacity = v;
        g.transform = Transform::scale(v, 1.0);
        let t = Transform::new(v, 0.0, 0.0, 1.0, v, 0.0);
        let mut layer = LayerCommand::new(v);
        layer.clip = Some(svg_flat::ClipPath::new(vec![svg_flat::ClipShape::new(
            svg_flat::Path::rect(0.0, 0.0, v, 4.0, 0.0, 0.0),
            t,
            svg_flat::FillRule::NonZero,
        )]));
        scene.push_layer(layer).unwrap();
        scene.push_fill(unit_fill(t, Paint::from(g))).unwrap();
        let mut style = StrokeStyle::new(v);
        style.miter_limit = v;
        scene
            .push_stroke(StrokeCommand::new(
                svg_flat::Path::rect(1.0, 1.0, 4.0, 4.0, 0.0, 0.0),
                t,
                Paint::Solid(color),
                style,
            ))
            .unwrap();
        scene.pop_layer().unwrap();
        scene.push_layer(LayerCommand::new(v)).unwrap();
        scene
            .push_fill(unit_fill(Transform::IDENTITY, Paint::Solid(color)))
            .unwrap();
        scene.pop_layer().unwrap();
        scene.push_document(&doc, t, color, &RenderOptions::default()).unwrap();
        // Found by the fuzzer: a NaN radius reached `f32::clamp` with a NaN bound.
        let stops = vec![GradientStop::new(0.0, Color::BLACK), GradientStop::new(1.0, color)];
        let mut radial = svg_flat::RadialGradient::new(v, v, v, stops);
        radial.fr = v;
        scene
            .push_fill(unit_fill(Transform::IDENTITY, Paint::from(radial)))
            .unwrap();
        for c in scene.commands() {
            let _ = c.device_bounds();
        }
    }
    let pm = timed(|| scene.render());
    assert_eq!(pm.width(), 16);
}

#[test]
fn context_paint_fallback_does_not_recurse() {
    // A context paint server whose fallback is itself a context paint would
    // resolve back to itself; deep `<use>` chains forward contexts.
    let mut svg = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
        <defs><rect id="u0" width="8" height="8" fill="context-fill" stroke="context-stroke"/>"##,
    );
    for i in 1..100 {
        svg.push_str(&format!(
            r##"<use id="u{i}" href="#u{}" fill="context-fill" stroke="context-fill"/>"##,
            i - 1
        ));
    }
    svg.push_str(
        r##"</defs><use href="#u99" fill="url(#missing) context-fill" stroke="url(#nope) context-stroke"/></svg>"##,
    );
    let doc = SvgDocument::parse(&svg).unwrap();
    let pm = timed(|| doc.render_rgba(8, 8, Color::BLACK));
    assert_eq!(pm.pixel(4, 4).map(|c| c.a), Some(0));
}

#[test]
fn smooth_image_sampling_at_huge_coordinates() {
    // cargo-fuzz `scene`: a near-singular image transform maps device pixels
    // to texel coordinates beyond i64; the saturating float cast then
    // overflowed when picking the bilinear neighbour (`x0 + 1`).
    use std::sync::Arc;
    use svg_flat::{ImageCommand, Pixmap, Transform, VectorScene};
    let image = Arc::new(Pixmap::new(5, 15).unwrap());
    for t in [
        Transform::new(0.5, 4.263_260_5e34, 1.395_913_1e-37, 0.0, 0.0, 0.0),
        Transform::scale(1e-30, 1e-30),
    ] {
        let mut scene = VectorScene::new(17, 17, Vec::new());
        scene.push_image(ImageCommand::new(image.clone(), t)).unwrap();
        let _ = timed(|| scene.render());
    }
}

/// Eight `<image>`s with distinct hrefs for one 4096 x 4096 RGBA
/// PNG (64 MiB decoded each) in a 7 KB `.svgz`. Without an aggregate image
/// budget every one was decoded and kept (~73 MB per image).
#[test]
#[cfg_attr(miri, ignore = "decodes 4096 x 4096 images")]
fn distinct_png_bombs_share_one_image_budget() {
    let data = include_bytes!("data/images/png-bomb-distinct.svgz");
    let doc = SvgDocument::from_bytes(data).unwrap();
    let images = |limits: RenderLimits| {
        let opts = RenderOptions::default().limits(limits);
        let scene = timed(|| doc.flatten_with_options(64, 64, Color::BLACK, &opts));
        scene
            .commands()
            .iter()
            .filter(|c| matches!(c, SceneCommand::Image(_)))
            .count()
    };
    // Each decode needs 64 MiB of output plus 64 MiB of scanlines at once.
    assert_eq!(images(RenderLimits::default().max_image_bytes(127 << 20)), 0);
    assert_eq!(images(RenderLimits::default().max_image_bytes(160 << 20)), 1);
    // The default (256 MiB) keeps two: the third would not fit beside them.
    assert_eq!(images(RenderLimits::default()), 2);
}

/// Eight `<image>`s with the same href for one 4096 x 4096
/// PNG. They used to decode once per element and again on every frame.
#[test]
#[cfg_attr(miri, ignore = "decodes a 4096 x 4096 image")]
fn shared_png_bomb_decodes_once() {
    let data = include_bytes!("data/images/png-bomb-shared.svgz");
    let doc = SvgDocument::from_bytes(data).unwrap();
    let images = |scene: &svg_flat::VectorScene| -> Vec<std::sync::Arc<svg_flat::Pixmap>> {
        scene
            .commands()
            .iter()
            .filter_map(|c| match c {
                SceneCommand::Image(i) => Some(i.image.clone()),
                _ => None,
            })
            .collect()
    };
    let a = images(&timed(|| doc.flatten(64, 64, Color::BLACK)));
    let b = images(&timed(|| doc.flatten(64, 64, Color::BLACK)));
    assert_eq!((a.len(), b.len()), (8, 8));
    assert!(a.iter().chain(&b).all(|p| std::sync::Arc::ptr_eq(p, &a[0])));
}

#[test]
fn hostile_raster_scales_are_bounded() {
    use svg_flat::{FillCommand, FillRule, Path, RasterOptions, Transform, VectorScene, render_scene_with_options};
    // Many full-scene fills at the largest scale that fits MAX_PIXELS: the
    // work budget, not the scale, bounds the time.
    let mut scene = VectorScene::new(64, 64, Vec::new());
    for i in 0..2_000 {
        scene
            .push_fill(FillCommand::new(
                Path::rect(0.0, 0.0, 64.0, 64.0, 0.0, 0.0),
                Transform::rotate(i as f32),
                Paint::Solid(Color::BLACK),
                FillRule::NonZero,
            ))
            .unwrap();
    }
    let limits = RenderLimits::default().max_pixel_work(1 << 24);
    timed(|| render_scene_with_options(&scene, &RasterOptions::default().scale(128.0).limits(limits)).unwrap());
    // Extreme scales and transforms are rejected or draw nothing.
    for s in [f32::MAX, 1e30, f32::NAN, -1.0, 0.0] {
        assert!(render_scene_with_options(&scene, &RasterOptions::default().scale(s)).is_err());
    }
    let t = Transform::scale(1e30, 1e30);
    timed(|| render_scene_with_options(&scene, &RasterOptions::default().transform(t).limits(limits)).unwrap());
}
