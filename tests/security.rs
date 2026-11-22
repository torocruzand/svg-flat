//! Malformed, malicious and edge-case input: must return errors, never panic.

mod common;

use common::timed;
use std::sync::atomic::{AtomicBool, Ordering};
use svg_flat::{Color, ParseOptions, RenderLimits, RenderOptions, SvgDocument, SvgError};

#[test]
fn cyclic_use_is_rejected() {
    let direct = r##"<svg><use id="a" href="#a"/></svg>"##;
    assert!(matches!(
        SvgDocument::parse(direct),
        Err(SvgError::CyclicReference { .. })
    ));

    let indirect =
        r##"<svg><defs><g id="a"><use href="#b"/></g><g id="b"><use href="#a"/></g></defs><use href="#a"/></svg>"##;
    assert!(matches!(
        SvgDocument::parse(indirect),
        Err(SvgError::CyclicReference { .. })
    ));

    let ancestor = r##"<svg><g id="g"><rect width="1" height="1"/><use href="#g"/></g></svg>"##;
    assert!(matches!(
        SvgDocument::parse(ancestor),
        Err(SvgError::CyclicReference { .. })
    ));

    let xlink = r##"<svg xmlns:xlink="http://www.w3.org/1999/xlink"><use id="x" xlink:href="#x"/></svg>"##;
    assert!(matches!(
        SvgDocument::parse(xlink),
        Err(SvgError::CyclicReference { .. })
    ));
}

#[test]
fn cyclic_clip_and_gradient_refs_are_rejected() {
    let clip = r##"<svg><clipPath id="c" clip-path="url(#c)"><rect width="1" height="1"/></clipPath><rect clip-path="url(#c)"/></svg>"##;
    assert!(matches!(
        SvgDocument::parse(clip),
        Err(SvgError::CyclicReference { .. })
    ));
    let grad =
        r##"<svg><linearGradient id="a" href="#b"/><linearGradient id="b" href="#a"/><rect fill="url(#a)"/></svg>"##;
    assert!(matches!(
        SvgDocument::parse(grad),
        Err(SvgError::CyclicReference { .. })
    ));
}

#[test]
fn billion_laughs_use_expansion_is_rejected() {
    // Each level references the previous one 10 times: 10^9 expanded nodes.
    let mut svg = String::from(r##"<svg><defs><rect id="l0" width="1" height="1"/>"##);
    for i in 1..=9 {
        svg.push_str(&format!(r##"<g id="l{i}">"##));
        for _ in 0..10 {
            svg.push_str(&format!(r##"<use href="#l{}"/>"##, i - 1));
        }
        svg.push_str("</g>");
    }
    svg.push_str(r##"</defs><use href="#l9"/></svg>"##);
    assert!(matches!(SvgDocument::parse(&svg), Err(SvgError::ExpansionLimit { .. })));
}

#[test]
fn xml_entity_bomb_is_not_expanded() {
    let svg = r##"<?xml version="1.0"?>
<!DOCTYPE svg [
  <!ENTITY lol "lol">
  <!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
  <!ENTITY lol3 "&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;">
]>
<svg><text>&lol3;</text></svg>"##;
    let doc = SvgDocument::parse(svg).unwrap();
    let pm = doc.render_rgba(10, 10, Color::BLACK);
    assert_eq!(pm.width(), 10);
}

#[test]
fn deep_nesting_is_rejected_without_stack_overflow() {
    let svg = format!("<svg>{}{}</svg>", "<g>".repeat(100_000), "</g>".repeat(100_000));
    assert!(matches!(SvgDocument::parse(&svg), Err(SvgError::TooDeep { .. })));

    // A long chain of <use> references is also bounded.
    let mut chain = String::from(r##"<svg><defs><rect id="u0" width="1" height="1"/>"##);
    for i in 1..2000 {
        chain.push_str(&format!(r##"<use id="u{i}" href="#u{}"/>"##, i - 1));
    }
    chain.push_str(r##"</defs><use href="#u1999"/></svg>"##);
    assert!(matches!(SvgDocument::parse(&chain), Err(SvgError::TooDeep { .. })));
}

#[test]
fn deep_reference_chains_render_on_a_small_stack() {
    let ceiling = svg_flat::MAX_DEPTH_CEILING;
    let opts = ParseOptions::default().max_depth(ceiling).max_expanded_nodes(1 << 25);
    let small_stack = |doc: SvgDocument| {
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || doc.render_rgba(8, 8, Color::BLACK))
            .unwrap()
            .join()
            .unwrap()
    };
    // A `<use>` chain as deep as the ceiling allows; the innermost group
    // has a filter, so the bounding-box walk follows the whole chain too.
    let n = ceiling - 8;
    let mut chain = String::from(
        r##"<svg viewBox="0 0 8 8"><defs><filter id="f"><feOffset dx="0"/></filter><rect id="u0" width="8" height="8"/>"##,
    );
    for i in 1..n {
        chain.push_str(&format!(r##"<use id="u{i}" href="#u{}"/>"##, i - 1));
    }
    chain.push_str(&format!(
        r##"</defs><g filter="url(#f)"><use href="#u{}"/></g></svg>"##,
        n - 1
    ));
    let doc = SvgDocument::parse_with_options(&chain, &opts).unwrap();
    assert_eq!(small_stack(doc).pixel(4, 4).unwrap().a, 255);

    // Reference cycles accepted in lenient mode are cut by the builder,
    // in the scene walk and in the bounding-box walk, at any depth.
    let lenient = opts.reject_cyclic_references(false);
    let cyclic = r##"<svg viewBox="0 0 8 8"><filter id="f"><feOffset dx="0"/></filter><g id="a" filter="url(#f)"><rect width="8" height="8"/><use href="#b"/><use href="#b"/></g><g id="b"><use href="#a"/><use href="#a"/></g></svg>"##;
    let doc = SvgDocument::parse_with_options(cyclic, &lenient).unwrap();
    assert_eq!(small_stack(doc).pixel(4, 4).unwrap().a, 255);
}

#[test]
fn node_limit() {
    let svg = format!("<svg>{}</svg>", "<rect/>".repeat(1000));
    let opts = ParseOptions::default().max_nodes(500);
    assert!(matches!(
        SvgDocument::parse_with_options(&svg, &opts),
        Err(SvgError::TooManyNodes { limit: 500 })
    ));
    let opts = ParseOptions::default().max_input_bytes(10);
    assert!(matches!(
        SvgDocument::parse_with_options(&svg, &opts),
        Err(SvgError::InputTooLarge { .. })
    ));
}

#[test]
fn external_references_are_rejected() {
    for svg in [
        r##"<svg><use href="other.svg#a"/></svg>"##,
        r##"<svg><use href="https://evil.example/x.svg#a"/></svg>"##,
        r##"<svg><rect fill="url(file:///etc/passwd#x)"/></svg>"##,
        r##"<svg><rect clip-path="url(http://x/y#c)"/></svg>"##,
        r##"<svg><linearGradient id="g" href="g.svg#z"/></svg>"##,
    ] {
        assert!(
            matches!(SvgDocument::parse(svg), Err(SvgError::ExternalReference { .. })),
            "{svg}"
        );
        let lenient = ParseOptions::default().reject_external_references(false);
        let doc = SvgDocument::parse_with_options(svg, &lenient).unwrap();
        let _ = doc.render_rgba(8, 8, Color::BLACK);
    }
    // Hyperlinks and missing local fragments are fine.
    assert!(
        SvgDocument::parse(r##"<svg><a href="https://example.com"><rect/></a><use href="#missing"/></svg>"##).is_ok()
    );
}

#[test]
fn malformed_documents_return_errors() {
    for bad in [
        "",
        "not xml",
        "<svg",
        "<svg><g></svg>",
        "<svg></svg><svg></svg>",
        "<svg attr></svg>",
        "<?xml version='1.0'?>",
        "<html></html>",
    ] {
        assert!(SvgDocument::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn malformed_attributes_never_panic() {
    let svg = r##"<svg viewBox="0 0 -5 x" width="-10" height="NaN">
        <path d="M 10 10 L 20 Q Q Q 1e40 1e40 Z z A 1 1 0 2 2 3 3"/>
        <path d="M0,0 A 1e30 1e-30 400 1 1 1e38 -1e38"/>
        <rect width="1e38" height="1e38" rx="-5" transform="scale(1e30) rotate(nan)"/>
        <circle r="-5"/><ellipse rx="0"/><polygon points="1"/><polyline points="1 2 3"/>
        <line stroke="red" stroke-width="1e30" stroke-dasharray="0.0000001 0.0000001" x2="1e10"/>
        <rect width="10" height="10" stroke="red" stroke-dasharray="-1 2" stroke-miterlimit="-3"/>
        <rect width="10" height="10" fill="url(#)" stroke="rgb(1,2" opacity="abc" style=";;:;fill:"/>
        <linearGradient id="g" x1="nan"><stop offset="5"/><stop offset="-1" stop-color="foo"/></linearGradient>
        <rect width="10" height="10" fill="url(#g)" transform="matrix(0 0 0 0 0 0)"/>
        <radialGradient id="r" r="0" fr="-1"/><rect width="5" height="5" fill="url(#r)"/>
        <clipPath id="c" clipPathUnits="objectBoundingBox"/><g clip-path="url(#c)"><rect width="1" height="1"/></g>
        <use href="#c"/><use/><svg width="0"/><text>&#0;&#x110000;</text>
    </svg>"##;
    let doc = SvgDocument::parse(svg).unwrap();
    let pm = doc.render_rgba(32, 32, Color::BLACK);
    assert_eq!(pm.data().len(), 32 * 32 * 4);
    let _ = doc.flatten(32, 32, Color::BLACK);
}

#[test]
fn invalid_output_sizes() {
    let doc = SvgDocument::parse("<svg/>").unwrap();
    assert!(matches!(
        doc.try_render_rgba(0, 10, Color::BLACK),
        Err(SvgError::InvalidSize { .. })
    ));
    assert!(matches!(
        doc.try_render_rgba(100_000, 100_000, Color::BLACK),
        Err(SvgError::InvalidSize { .. })
    ));
    assert_eq!(doc.render_rgba(0, 0, Color::BLACK).width(), 0);
    assert!(doc.flatten(0, 0, Color::BLACK).commands().is_empty());
}

/// A cheap deterministic fuzz: random mutations of a valid document must
/// never panic.
#[test]
fn mutation_fuzz_never_panics() {
    let seed_doc = r##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor"><defs><linearGradient id="g"><stop offset="0" stop-color="#f00"/><stop offset="1" stop-color="blue"/></linearGradient><clipPath id="c"><circle cx="12" cy="12" r="9"/></clipPath></defs><g clip-path="url(#c)" opacity=".8"><path d="M3 3h18v18H3zM12 2a10 10 0 1 0 0 20" stroke-dasharray="2 1" fill="url(#g)"/><use href="#c"/></g></svg>"##;
    let bytes = seed_doc.as_bytes();
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut rnd = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let alphabet = b"<>/=\"' #-.0123456789eMLCAZz(),;:url&";
    for _ in 0..1500 {
        let mut m = bytes.to_vec();
        for _ in 0..(rnd() % 6 + 1) {
            let pos = (rnd() as usize) % m.len();
            match rnd() % 3 {
                0 => m[pos] = alphabet[(rnd() as usize) % alphabet.len()],
                1 => {
                    m.remove(pos);
                }
                _ => m.insert(pos, alphabet[(rnd() as usize) % alphabet.len()]),
            }
        }
        if let Ok(doc) = SvgDocument::from_bytes(&m) {
            let _ = doc.render_rgba(16, 16, Color::BLACK);
        }
    }
}

/// Clipped children of clip paths that reference further clipped clip paths
/// multiply: 50 children per level over 8 levels is 50^8 shapes unbounded.
#[test]
fn clip_child_fan_out_is_bounded() {
    let mut svg = String::from(r#"<svg width="64" height="64">"#);
    for level in 0..8 {
        svg.push_str(&format!(r#"<clipPath id="c{level}">"#));
        for i in 0..50 {
            let clip = if level < 7 {
                format!(r#" clip-path="url(#c{})""#, level + 1)
            } else {
                String::new()
            };
            svg.push_str(&format!(r#"<rect x="{i}" width="1" height="64"{clip}/>"#));
        }
        svg.push_str("</clipPath>");
    }
    svg.push_str(r#"<rect width="64" height="64" clip-path="url(#c0)"/></svg>"#);
    // The parse-time expansion analysis rejects it…
    assert!(matches!(SvgDocument::parse(&svg), Err(SvgError::ExpansionLimit { .. })));
    // …and with that limit lifted, the builder's clip budget still bounds it.
    let opts = ParseOptions::default().max_expanded_nodes(usize::MAX);
    let doc = SvgDocument::parse_with_options(&svg, &opts).unwrap();
    let start = std::time::Instant::now();
    let pm = doc.render_rgba(64, 64, Color::BLACK);
    assert_eq!(pm.width(), 64);
    assert!(start.elapsed() < common::time_bound(), "{:?}", start.elapsed());
}

/// `:nth-*()` positions are precomputed: 50k siblings must not cost
/// 50k × 50k sibling walks (or exhaust the CSS work budget).
#[test]
fn nth_child_on_wide_sibling_lists_is_linear() {
    let mut svg = String::from(
        r#"<svg><style>rect:nth-last-of-type(odd) { fill: red } :nth-child(3n+1):not(:nth-last-child(2)) { stroke: blue }</style>"#,
    );
    svg.push_str(&r#"<rect width="1" height="1"/>"#.repeat(50_000));
    svg.push_str("</svg>");
    let start = std::time::Instant::now();
    let doc = SvgDocument::parse(&svg).unwrap();
    assert!(start.elapsed() < common::time_bound(), "{:?}", start.elapsed());
    let _ = doc.render_rgba(8, 8, Color::BLACK);
}

/// feImage fan-out: 64 feImages per filter, each showing a group whose own
/// filter has 64 more, over a heavy group. Draw budgets, the per-filter
/// image cap and the nesting cap keep it bounded.
#[test]
fn fe_image_fan_out_is_bounded() {
    let mut svg = String::from(r#"<svg width="64" height="64"><defs><g id="heavy">"#);
    svg.push_str(&r#"<rect width="64" height="64" fill="green"/>"#.repeat(2000));
    svg.push_str(r#"</g><filter id="inner">"#);
    svg.push_str(&r##"<feImage href="#heavy"/>"##.repeat(64));
    svg.push_str(r##"</filter><g id="mid" filter="url(#inner)"><use href="#heavy"/></g><filter id="outer">"##);
    svg.push_str(&r##"<feImage href="#mid"/>"##.repeat(64));
    svg.push_str(r#"</filter></defs><rect width="64" height="64" filter="url(#outer)"/></svg>"#);
    let opts = ParseOptions::default().max_expanded_nodes(usize::MAX);
    let doc = SvgDocument::parse_with_options(&svg, &opts).unwrap();
    let start = std::time::Instant::now();
    let pm = doc.render_rgba(64, 64, Color::BLACK);
    assert_eq!(pm.width(), 64);
    assert!(start.elapsed() < common::time_bound(), "{:?}", start.elapsed());
}

/// Lenient cycle policy: cyclic documents parse, render bounded, and the
/// reference that closes a cycle draws nothing.
#[test]
fn lenient_cycles_render_bounded() {
    let opts = ParseOptions::default().reject_cyclic_references(false);
    let fan = format!(
        r##"<svg width="16" height="16"><g id="a">{}</g><g id="b">{}</g></svg>"##,
        r##"<use href="#b"/><rect width="1" height="1"/>"##.repeat(200),
        r##"<use href="#a"/><rect width="1" height="1"/>"##.repeat(200)
    );
    for svg in [
        r##"<svg width="16" height="16"><use id="u" href="#u"/><rect width="4" height="4"/></svg>"##.to_string(),
        r##"<svg width="16" height="16"><clipPath id="c" clip-path="url(#c)"><rect width="8" height="8"/></clipPath><rect width="16" height="16" clip-path="url(#c)"/></svg>"##.to_string(),
        r##"<svg width="16" height="16"><mask id="m"><rect width="16" height="16" fill="white" mask="url(#m)"/></mask><rect width="16" height="16" mask="url(#m)"/></svg>"##.to_string(),
        r##"<svg width="16" height="16"><pattern id="p" width="4" height="4" patternUnits="userSpaceOnUse"><rect width="4" height="4" fill="url(#p)"/></pattern><rect width="16" height="16" fill="url(#p)"/></svg>"##.to_string(),
        r##"<svg width="16" height="16"><linearGradient id="a" href="#b"/><linearGradient id="b" href="#a"/><rect width="16" height="16" fill="url(#a)"/></svg>"##.to_string(),
        r##"<svg width="16" height="16"><filter id="f"><feImage href="#r"/></filter><rect id="r" width="8" height="8" filter="url(#f)"/></svg>"##.to_string(),
        fan,
    ] {
        assert!(SvgDocument::parse(&svg).is_err(), "strict mode rejects: {svg}");
        let doc = SvgDocument::parse_with_options(&svg, &opts).unwrap();
        let start = std::time::Instant::now();
        let pm = doc.render_rgba(16, 16, Color::BLACK);
        assert_eq!(pm.width(), 16);
        assert!(start.elapsed() < common::time_bound(), "{:?}", start.elapsed());
    }
    // The non-cyclic part still renders.
    let svg = r##"<svg width="16" height="16"><use id="u" href="#u"/><rect width="4" height="4"/></svg>"##;
    let pm = SvgDocument::parse_with_options(svg, &opts)
        .unwrap()
        .render_rgba(16, 16, Color::BLACK);
    assert_eq!(pm.data()[(2 * 16 + 2) * 4 + 3], 255);
}

#[test]
fn filter_edge_bleed_respects_memory_limits() {
    // A filter region reaching 32 px past the left edge of a 32 px canvas;
    // the rect starts 32 px off-canvas and is shifted right.
    let doc = |dx: u32| {
        let svg = format!(
            r#"<svg width="32" height="32"><filter id="f" filterUnits="userSpaceOnUse" x="-64" y="0" width="128" height="32"><feOffset dx="{dx}"/></filter><rect x="-32" width="48" height="32" fill="blue" filter="url(#f)"/></svg>"#
        );
        SvgDocument::parse(&svg).unwrap()
    };
    let alpha = |doc: &SvgDocument, budget: usize, x: u32| {
        let opts = RenderOptions::default().limits(RenderLimits::default().max_layer_bytes(budget));
        let pm = doc.render_rgba_with_options(32, 32, Color::BLACK, &opts).unwrap();
        pm.pixel(x, 16).unwrap().a
    };
    let default = RenderLimits::default().max_layer_bytes;
    // Ample budget: the whole 20 px shift comes in from off-canvas.
    let (d8, d20) = (doc(8), doc(20));
    assert_eq!(alpha(&d20, default, 0), 255);
    assert_eq!(alpha(&d20, default, 31), 255);
    // A budget for twice the canvas area: the layer extends 16 px past the
    // edge (enough for an 8 px shift, not for 20) instead of being hidden.
    let partial = 32 * 32 * 128 * 2;
    assert_eq!(alpha(&d8, partial, 0), 255);
    assert_eq!(alpha(&d8, partial, 23), 255);
    assert_eq!(alpha(&d8, partial, 24), 0);
    assert_eq!(alpha(&d20, partial, 3), 0);
    assert_eq!(alpha(&d20, partial, 4), 255);
    // A budget with no room past the canvas: clipped to it, as without
    // edge bleed (the shifted-in columns stay empty, the rest renders).
    let tight = 32 * 32 * 128;
    assert_eq!(alpha(&d8, tight, 7), 0);
    assert_eq!(alpha(&d8, tight, 8), 255);
    assert_eq!(alpha(&d8, tight, 23), 255);

    // A filter whose buffers outgrow the budget estimate: the extended
    // layer fails, and the filter is retried on the canvas-clipped part
    // rather than the element disappearing.
    let mut prims = String::from(r#"<feOffset dx="8" result="r0"/>"#);
    for i in 1..8 {
        prims.push_str(&format!(r#"<feOffset in="SourceGraphic" result="r{i}"/>"#));
    }
    prims.push_str("<feMerge>");
    for i in 0..8 {
        prims.push_str(&format!(r#"<feMergeNode in="r{i}"/>"#));
    }
    prims.push_str("</feMerge>");
    let heavy = SvgDocument::parse(&format!(
        r#"<svg width="32" height="32"><filter id="f" filterUnits="userSpaceOnUse" x="-64" y="0" width="128" height="32">{prims}</filter><rect x="-32" width="48" height="32" fill="blue" filter="url(#f)"/></svg>"#
    ))
    .unwrap();
    let budget = 32 * 32 * 512;
    assert_eq!(alpha(&heavy, budget, 20), 255);
    assert_eq!(alpha(&heavy, budget, 24), 0);
}

/// A `<clipPath>` of thousands of canvas-sized shapes used to cost
/// shapes × clip area (seconds at 1024 px). Shapes inside rows that are
/// already fully covered are now skipped, including shapes with fractional
/// edges whose coverage only approaches 1.
#[test]
fn clip_with_many_large_shapes_is_fast() {
    for x in ["0", "0.3", "0.123"] {
        let mut s = String::from(r#"<svg viewBox="0 0 512 512"><clipPath id="c">"#);
        for _ in 0..6000 {
            s.push_str(&format!(r#"<rect x="{x}" width="500" height="512"/>"#));
        }
        s.push_str(r#"</clipPath><rect width="512" height="512" fill="green" clip-path="url(#c)"/></svg>"#);
        let doc = SvgDocument::parse(&s).unwrap();
        let t = std::time::Instant::now();
        let pm = timed(|| doc.render_rgba(512, 512, Color::BLACK));
        // The old cost was ~1.5 G pixel visits here; well under a second now
        // even in debug builds.
        assert!(t.elapsed() < common::time_bound() / 10, "x={x}: {:?}", t.elapsed());
        assert_eq!(pm.pixel(250, 250).unwrap().a, 255);
        assert_eq!(pm.pixel(505, 250).unwrap().a, 0);
    }
}

/// Clip shapes that never saturate (their own clip covers almost nothing)
/// still cost their area each; cancellation must stop them.
#[test]
fn many_shape_clip_is_cancellable() {
    let mut s = String::from(
        r#"<svg viewBox="0 0 1024 1024"><clipPath id="dots"><rect width="0.2" height="0.2"/><rect x="1023.8" y="1023.8" width="0.2" height="0.2"/></clipPath><clipPath id="c">"#,
    );
    for _ in 0..10_000 {
        s.push_str(r#"<rect width="1024" height="1024" clip-path="url(#dots)"/>"#);
    }
    s.push_str(r#"</clipPath><rect width="1024" height="1024" clip-path="url(#c)"/></svg>"#);
    let doc = SvgDocument::parse(&s).unwrap();
    let cancel = AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let opts = RenderOptions::default().cancel(Some(&cancel));
            let t = std::time::Instant::now();
            (
                doc.render_rgba_with_options(1024, 1024, Color::BLACK, &opts),
                t.elapsed(),
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        cancel.store(true, Ordering::Relaxed);
        worker.join().unwrap()
    });
    assert_eq!(result.0, Err(SvgError::Cancelled));
    assert!(result.1 < common::time_bound() / 10, "took {:?}", result.1);
}

/// Hostile documents rendered with threads: output identical to one
/// thread, byte for byte.
fn hostile_corpus() -> Vec<String> {
    let mut docs = Vec::new();
    let mut circles = String::from(r#"<svg viewBox="0 0 100 100">"#);
    for i in 0..2000 {
        circles.push_str(&format!(
            r#"<circle cx="{}" cy="{}" r="{}" fill="hsl({} 80% 50%)" opacity="0.5"/>"#,
            (i * 37) % 100,
            (i * 91) % 100,
            1 + i % 40,
            i % 360
        ));
    }
    circles.push_str("</svg>");
    docs.push(circles);
    // Crossing edges at identical positions (ties in crossing order).
    let mut star = String::from(r#"<svg viewBox="0 0 100 100"><path fill-rule="evenodd" d="M50 0"#);
    for i in 0..500 {
        star.push_str(&format!(" L{} {} L50 50", (i * 13) % 100, (i * 29) % 100));
    }
    star.push_str(
        r#"Z"/><path d="M0 0H100V100H0Z M0 0H100V100H0Z M10 10V90H90V10Z" fill="teal" opacity="0.6"/></svg>"#,
    );
    docs.push(star);
    // Nested groups with opacity, blend modes, clips, masks and filters.
    let mut nest = String::from(
        r##"<svg viewBox="0 0 100 100"><clipPath id="c"><circle cx="50" cy="50" r="45"/><rect x="0.3" width="20" height="100"/></clipPath><mask id="m"><rect width="100" height="100" fill="white" opacity="0.7"/></mask><filter id="f"><feGaussianBlur stdDeviation="2"/><feOffset dx="3"/></filter><pattern id="p" width="7" height="7" patternUnits="userSpaceOnUse"><circle cx="3" cy="3" r="3" fill="red"/></pattern>"##,
    );
    for i in 0..40 {
        nest.push_str(&format!(
            r#"<g opacity="0.9" style="mix-blend-mode:{}" clip-path="url(#c)" mask="url(#m)">"#,
            ["multiply", "screen", "normal", "difference"][i % 4]
        ));
    }
    nest.push_str(r#"<rect x="-10" width="120" height="100" fill="url(#p)" filter="url(#f)"/>"#);
    nest.push_str(&"</g>".repeat(40));
    nest.push_str("</svg>");
    docs.push(nest);
    // Huge and degenerate coordinates.
    docs.push(r#"<svg viewBox="0 0 100 100"><path d="M-1e30 -1e30 L1e30 50 L50 1e30 Z M0 0 L1e-30 1e-30 L0 1e-30Z" fill="navy"/><rect x="0.5" y="0.25" width="99" height="0.01" fill="red"/></svg>"#.to_string());
    docs
}

#[test]
fn hostile_documents_render_identically_with_threads() {
    for (i, svg) in hostile_corpus().iter().enumerate() {
        let doc = SvgDocument::parse(svg).unwrap();
        let render = |threads, limits: RenderLimits| {
            let opts = RenderOptions::default().threads(threads).limits(limits);
            timed(|| doc.render_rgba_with_options(400, 400, Color::BLACK, &opts))
        };
        // Default limits, and a layer budget so tight that layers become
        // virtual and the threads' scratch memory competes for it.
        for limits in [
            RenderLimits::default(),
            RenderLimits::default().max_layer_bytes(400 * 400 * 8 * 3),
            RenderLimits::default().max_layer_depth(2),
        ] {
            let one = render(1, limits).unwrap();
            for threads in [2, 7, 64, 1000] {
                assert!(
                    render(threads, limits).unwrap() == one,
                    "doc {i}: {threads} threads differ"
                );
            }
        }
    }
}

/// Cancellation stops every thread: a heavy threaded render returns
/// `Cancelled` soon after the flag is set.
#[test]
fn threaded_rendering_is_cancellable() {
    let mut s = String::from(r#"<svg viewBox="0 0 100 100">"#);
    for i in 0..20_000 {
        s.push_str(&format!(
            r#"<rect width="100" height="100" fill-opacity="0.01" fill="hsl({} 50% 50%)"/>"#,
            i % 360
        ));
    }
    s.push_str("</svg>");
    let doc = SvgDocument::parse(&s).unwrap();
    // Already cancelled.
    let cancel = AtomicBool::new(true);
    let opts = RenderOptions::default().threads(8).cancel(Some(&cancel));
    assert_eq!(
        doc.render_rgba_with_options(2048, 2048, Color::BLACK, &opts),
        Err(SvgError::Cancelled)
    );
    // Cancelled mid-render from another thread.
    let cancel = AtomicBool::new(false);
    let (result, took) = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let opts = RenderOptions::default().threads(8).cancel(Some(&cancel));
            let t = std::time::Instant::now();
            (
                doc.render_rgba_with_options(2048, 2048, Color::BLACK, &opts),
                t.elapsed(),
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        cancel.store(true, Ordering::Relaxed);
        worker.join().unwrap()
    });
    assert_eq!(result, Err(SvgError::Cancelled));
    assert!(took < common::time_bound() / 10, "took {took:?}");
}

#[test]
fn path_rect_accepts_any_numbers() {
    for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0, 0.0, 1e38] {
        let _ = svg_flat::Path::rect(v, v, v, v, v, v);
        let _ = svg_flat::Path::rect(0.0, 0.0, v, 10.0, 2.0, 2.0);
        let _ = svg_flat::Path::rect(0.0, 0.0, 10.0, v, 2.0, v);
    }
}

/// `max_input_bytes` admits exactly that many bytes (found by
/// cargo-mutants: an off-by-one in the check went unnoticed).
#[test]
fn input_size_limit_is_exact() {
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"/>"#;
    let opts = |n| ParseOptions::default().max_input_bytes(n);
    assert!(SvgDocument::from_bytes_with_options(svg, &opts(svg.len())).is_ok());
    assert!(matches!(
        SvgDocument::from_bytes_with_options(svg, &opts(svg.len() - 1)),
        Err(SvgError::InputTooLarge { .. })
    ));
}
