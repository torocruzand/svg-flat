//! Analytic rendering tests: expected pixel values are derived from geometry,
//! not from previously rendered output.

use svg_flat::{
    Color, GlyphOutliner, Paint, Path, Point, RenderOptions, SceneCommand, SvgDocument, TextOrientation, TextOutline,
    TextRequest,
};

fn render(svg: &str, w: u32, h: u32) -> svg_flat::Pixmap {
    SvgDocument::parse(svg).expect("parse").render_rgba(w, h, Color::BLACK)
}

fn px(pm: &svg_flat::Pixmap, x: u32, y: u32) -> [u8; 4] {
    let c = pm.pixel(x, y).unwrap();
    [c.r, c.g, c.b, c.a]
}

fn near(a: [u8; 4], b: [u8; 4], tol: u8) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| x.abs_diff(*y) <= tol)
}

fn alpha_sum(pm: &svg_flat::Pixmap) -> f64 {
    pm.data().as_chunks::<4>().0.iter().map(|p| p[3] as f64 / 255.0).sum()
}

const SVG: &str = r##"xmlns="http://www.w3.org/2000/svg""##;

#[test]
fn solid_rect_exact_pixels() {
    let pm = render(
        &format!(r##"<svg {SVG} width="10" height="10"><rect x="2" y="2" width="4" height="4" fill="red"/></svg>"##),
        10,
        10,
    );
    assert_eq!(px(&pm, 3, 3), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 2, 2), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 5, 5), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 6, 6), [0, 0, 0, 0]);
    assert_eq!(px(&pm, 1, 3), [0, 0, 0, 0]);
    assert!((alpha_sum(&pm) - 16.0).abs() < 1e-3);
}

#[test]
fn half_pixel_edges_are_antialiased() {
    let pm = render(
        &format!(r##"<svg {SVG} width="4" height="4"><rect x="0.5" y="0" width="2" height="4" fill="blue"/></svg>"##),
        4,
        4,
    );
    assert!(near(px(&pm, 0, 1), [0, 0, 255, 128], 1));
    assert_eq!(px(&pm, 1, 1), [0, 0, 255, 255]);
    assert!(near(px(&pm, 2, 1), [0, 0, 255, 128], 1));
}

#[test]
fn circle_area_matches_pi_r_squared() {
    let pm = render(
        &format!(r##"<svg {SVG} viewBox="0 0 100 100"><circle cx="50" cy="50" r="40"/></svg>"##),
        100,
        100,
    );
    let expected = std::f64::consts::PI * 40.0 * 40.0;
    assert!(
        (alpha_sum(&pm) - expected).abs() / expected < 0.002,
        "{}",
        alpha_sum(&pm)
    );
}

#[test]
fn arc_circle_equals_circle_element() {
    let a = render(
        &format!(r##"<svg {SVG} viewBox="0 0 64 64"><path d="M12 32 A20 20 0 1 1 52 32 A20 20 0 1 1 12 32Z"/></svg>"##),
        64,
        64,
    );
    let b = render(
        &format!(r##"<svg {SVG} viewBox="0 0 64 64"><circle cx="32" cy="32" r="20"/></svg>"##),
        64,
        64,
    );
    let max_diff = a
        .data()
        .iter()
        .zip(b.data())
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap();
    assert!(max_diff <= 6, "max diff {max_diff}");
}

#[test]
fn viewbox_scaling_and_aspect() {
    // viewBox 10x10 into 100x50 with meet => scale 5, centered horizontally.
    let pm = render(
        &format!(r##"<svg {SVG} viewBox="0 0 10 10"><rect width="10" height="10" fill="lime"/></svg>"##),
        100,
        50,
    );
    assert_eq!(px(&pm, 24, 25)[3], 0);
    assert_eq!(px(&pm, 25, 25), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 74, 25), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 75, 25)[3], 0);
    let pm = render(
        &format!(r##"<svg {SVG} viewBox="0 0 10 10" preserveAspectRatio="none"><rect width="10" height="10"/></svg>"##),
        100,
        50,
    );
    assert!((alpha_sum(&pm) - 5000.0).abs() < 0.5);
}

#[test]
fn transforms_place_shapes() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="20">
                <g transform="translate(10 0)"><rect width="2" height="2" fill="red"/></g>
                <rect width="2" height="2" fill="blue" transform="rotate(90 10 10)"/>
                <rect width="2" height="2" fill="lime" transform="matrix(1 0 0 1 0 15) scale(2)"/>
            </svg>"##
        ),
        20,
        20,
    );
    assert_eq!(px(&pm, 11, 1), [255, 0, 0, 255]);
    // rotate(90 10 10) maps (0,0)-(2,2) to (18..20, 0..2)
    assert_eq!(px(&pm, 19, 1), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 3, 18), [0, 255, 0, 255]);
}

#[test]
fn skew_transform() {
    let pm = render(
        &format!(r##"<svg {SVG} width="20" height="10"><rect width="4" height="10" transform="skewX(45)"/></svg>"##),
        20,
        10,
    );
    // At row y (center y+0.5) the rect spans x in [y+0.5, y+4.5].
    assert_eq!(px(&pm, 8, 6)[3], 255);
    assert_eq!(px(&pm, 1, 6)[3], 0);
    assert!((alpha_sum(&pm) - 40.0).abs() < 0.5);
}

#[test]
fn fill_rules() {
    let d = "M0 0H20V20H0Z M5 5H15V15H5Z";
    let nz = render(
        &format!(r##"<svg {SVG} width="20" height="20"><path d="{d}"/></svg>"##),
        20,
        20,
    );
    let eo = render(
        &format!(r##"<svg {SVG} width="20" height="20"><path fill-rule="evenodd" d="{d}"/></svg>"##),
        20,
        20,
    );
    assert_eq!(px(&nz, 10, 10)[3], 255);
    assert_eq!(px(&eo, 10, 10)[3], 0);
    assert_eq!(px(&eo, 2, 2)[3], 255);
}

#[test]
fn opacity_and_colors() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="4" height="1">
                <rect x="0" width="1" height="1" fill="#ff0000" fill-opacity="0.5"/>
                <rect x="1" width="1" height="1" fill="rgba(0,0,255,0.5)"/>
                <rect x="2" width="1" height="1" style="fill: lime; opacity: 50%"/>
                <rect x="3" width="1" height="1" fill="#0000ff80"/>
            </svg>"##
        ),
        4,
        1,
    );
    assert!(near(px(&pm, 0, 0), [255, 0, 0, 128], 1));
    assert!(near(px(&pm, 1, 0), [0, 0, 255, 128], 1));
    assert!(near(px(&pm, 2, 0), [0, 255, 0, 128], 1));
    assert!(near(px(&pm, 3, 0), [0, 0, 255, 128], 1));
}

#[test]
fn group_opacity_is_isolated() {
    // Two overlapping opaque rects in a 50% group: the overlap must be 50%,
    // not 75% (which per-element opacity would produce).
    let pm = render(
        &format!(
            r##"<svg {SVG} width="3" height="1"><g opacity="0.5">
                <rect width="2" height="1" fill="red"/><rect x="1" width="2" height="1" fill="blue"/>
            </g></svg>"##
        ),
        3,
        1,
    );
    assert!(near(px(&pm, 1, 0), [0, 0, 255, 128], 1));
}

#[test]
fn current_color_injection_and_override() {
    let doc = SvgDocument::parse(&format!(
        r##"<svg {SVG} width="2" height="1"><rect width="1" height="1" fill="currentColor"/>
           <g color="blue"><rect x="1" width="1" height="1" fill="currentColor"/></g></svg>"##
    ))
    .unwrap();
    let pm = doc.render_rgba(2, 1, Color::rgb(255, 0, 0));
    assert_eq!(px(&pm, 0, 0), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 1, 0), [0, 0, 255, 255]);
}

#[test]
fn display_and_visibility() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="3" height="1">
                <rect width="1" height="1" display="none"/>
                <g visibility="hidden"><rect x="1" width="1" height="1"/><rect x="2" width="1" height="1" visibility="visible"/></g>
            </svg>"##
        ),
        3,
        1,
    );
    assert_eq!(px(&pm, 0, 0)[3], 0);
    assert_eq!(px(&pm, 1, 0)[3], 0);
    assert_eq!(px(&pm, 2, 0)[3], 255);
}

#[test]
fn linear_gradient_values() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="100" height="1"><defs><linearGradient id="g">
                <stop offset="0" stop-color="black"/><stop offset="1" stop-color="white"/>
            </linearGradient></defs><rect width="100" height="1" fill="url(#g)"/></svg>"##
        ),
        100,
        1,
    );
    for x in [0u32, 25, 50, 75, 99] {
        let expected = ((x as f32 + 0.5) / 100.0 * 255.0) as i32;
        let got = px(&pm, x, 0)[0] as i32;
        assert!((got - expected).abs() <= 2, "x={x}: {got} vs {expected}");
        assert_eq!(px(&pm, x, 0)[3], 255);
    }
}

#[test]
fn gradient_spread_and_user_space() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="40" height="1"><linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" x2="10" spreadMethod="reflect">
                <stop offset="0" stop-color="#000"/><stop offset="1" stop-color="#fff"/>
            </linearGradient><rect width="40" height="1" fill="url(#g)"/></svg>"##
        ),
        40,
        1,
    );
    // Reflect: x=9.5 near white, x=10.5 near white, x=19.5 near black.
    assert!(px(&pm, 9, 0)[0] > 230);
    assert!(px(&pm, 10, 0)[0] > 230);
    assert!(px(&pm, 19, 0)[0] < 25);
}

#[test]
fn radial_gradient_center_and_edge() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="100" height="100"><radialGradient id="r">
                <stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/>
            </radialGradient><rect width="100" height="100" fill="url(#r)"/></svg>"##
        ),
        100,
        100,
    );
    let c = px(&pm, 50, 50);
    assert!(c[0] > 245 && c[2] < 10, "{c:?}");
    let e = px(&pm, 99, 50);
    assert!(e[2] > 245 && e[0] < 10, "{e:?}");
    let corner = px(&pm, 0, 0); // pad beyond r
    assert_eq!(corner, [0, 0, 255, 255]);
}

#[test]
fn gradient_href_inheritance_and_stop_opacity() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="10" height="1">
                <linearGradient id="base"><stop offset="0" stop-color="red" stop-opacity="0.5"/><stop offset="1" stop-color="red" stop-opacity="0.5"/></linearGradient>
                <linearGradient id="g" href="#base" x2="0.5"/>
                <rect width="10" height="1" fill="url(#g)"/></svg>"##
        ),
        10,
        1,
    );
    assert!(near(px(&pm, 5, 0), [255, 0, 0, 128], 1));
}

#[test]
fn missing_paint_reference_uses_fallback() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="2" height="1"><rect width="1" height="1" fill="url(#nope) lime"/><rect x="1" width="1" height="1" fill="url(#nope)"/></svg>"##
        ),
        2,
        1,
    );
    assert_eq!(px(&pm, 0, 0), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 1, 0)[3], 0);
}

#[test]
fn clip_path_user_space() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="10" height="10"><clipPath id="c"><rect width="5" height="10"/></clipPath>
               <rect width="10" height="10" fill="red" clip-path="url(#c)"/></svg>"##
        ),
        10,
        10,
    );
    assert_eq!(px(&pm, 2, 5), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 7, 5)[3], 0);
}

#[test]
fn clip_path_bbox_units_and_nested() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="20">
               <clipPath id="outer"><rect y="10" width="20" height="10"/></clipPath>
               <clipPath id="c" clipPathUnits="objectBoundingBox" clip-path="url(#outer)"><rect width="0.5" height="1"/></clipPath>
               <rect x="0" y="0" width="20" height="20" fill="blue" clip-path="url(#c)"/></svg>"##
        ),
        20,
        20,
    );
    assert_eq!(px(&pm, 5, 15), [0, 0, 255, 255]); // left half, bottom half
    assert_eq!(px(&pm, 5, 5)[3], 0); // outside nested clip
    assert_eq!(px(&pm, 15, 15)[3], 0); // outside bbox clip
}

#[test]
fn stroke_width_and_caps() {
    // Horizontal line from x=2 to x=8, width 2 => 6x2 = 12 px with butt caps.
    let mk = |cap: &str| {
        render(
            &format!(
                r##"<svg {SVG} width="10" height="10"><line x1="2" y1="5" x2="8" y2="5" stroke="black" stroke-width="2" stroke-linecap="{cap}"/></svg>"##
            ),
            10,
            10,
        )
    };
    assert!((alpha_sum(&mk("butt")) - 12.0).abs() < 0.05);
    assert!((alpha_sum(&mk("square")) - 16.0).abs() < 0.05);
    let round = alpha_sum(&mk("round"));
    assert!((round - (12.0 + std::f64::consts::PI)).abs() < 0.1, "{round}");
}

#[test]
fn stroke_joins_differ() {
    let mk = |join: &str| {
        alpha_sum(&render(
            &format!(
                r##"<svg {SVG} width="40" height="40"><polyline points="5,35 20,5 35,35" fill="none" stroke="black" stroke-width="6" stroke-linejoin="{join}"/></svg>"##
            ),
            40,
            40,
        ))
    };
    let (miter, round, bevel) = (mk("miter"), mk("round"), mk("bevel"));
    assert!(miter > round && round > bevel, "{miter} {round} {bevel}");
}

#[test]
fn dash_array_reduces_coverage() {
    let mk = |dash: &str| {
        alpha_sum(&render(
            &format!(
                r##"<svg {SVG} width="100" height="4"><line x1="0" y1="2" x2="100" y2="2" stroke="black" stroke-width="2" stroke-dasharray="{dash}"/></svg>"##
            ),
            100,
            4,
        ))
    };
    assert!((mk("none") - 200.0).abs() < 0.1);
    assert!((mk("10 10") - 100.0).abs() < 0.5);
    assert!((mk("5") - 100.0).abs() < 0.5);
    assert!((mk("10 30") - 60.0).abs() < 0.5);
}

#[test]
fn use_symbol_and_nested_svg() {
    let pm = render(
        &format!(
            r##"<svg {SVG} xmlns:xlink="http://www.w3.org/1999/xlink" width="30" height="10">
              <defs><rect id="r" width="5" height="5" fill="red"/>
                <symbol id="s" viewBox="0 0 1 1"><rect width="1" height="1" fill="blue"/></symbol></defs>
              <use xlink:href="#r" x="0" y="0"/>
              <use href="#s" x="10" width="5" height="5"/>
              <svg x="20" width="5" height="5" viewBox="0 0 10 10"><rect width="20" height="20" fill="lime"/></svg>
            </svg>"##
        ),
        30,
        10,
    );
    assert_eq!(px(&pm, 2, 2), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 12, 2), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 22, 2), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 22, 7)[3], 0, "nested svg must clip to its viewport");
}

#[test]
fn use_inherits_style_from_use_element() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="4" height="4"><defs><rect id="r" width="4" height="4"/></defs><use href="#r" fill="blue"/></svg>"##
        ),
        4,
        4,
    );
    assert_eq!(px(&pm, 1, 1), [0, 0, 255, 255]);
}

#[test]
fn polygon_polyline_ellipse_rounded_rect() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="40" height="10">
              <polygon points="0,0 10,0 10,10 0,10"/>
              <ellipse cx="15" cy="5" rx="4" ry="2"/>
              <rect x="20" width="10" height="10" rx="3"/>
              <polyline points="31 0 39 0 39 10" fill="black"/>
            </svg>"##
        ),
        40,
        10,
    );
    assert_eq!(px(&pm, 5, 5)[3], 255);
    assert_eq!(px(&pm, 15, 5)[3], 255);
    assert_eq!(px(&pm, 15, 1)[3], 0);
    assert!(px(&pm, 20, 0)[3] < 40, "rounded corner");
    assert_eq!(px(&pm, 25, 5)[3], 255);
    assert_eq!(px(&pm, 38, 2)[3], 255);
}

#[test]
fn css_stylesheet_classes() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="2" height="1"><style>.a {{ fill: red }} rect.b {{ fill: blue }}</style><rect class="a" width="1" height="1"/><rect class="a b" x="1" width="1" height="1"/></svg>"##
        ),
        2,
        1,
    );
    assert_eq!(px(&pm, 0, 0), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 1, 0), [0, 0, 255, 255]);
}

#[test]
fn feather_style_icon_renders() {
    // A Feather-like "check-circle" icon.
    let svg = format!(
        r##"<svg {SVG} width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <path d="M22 11.08V12a10 10 0 1 1-5.93-9.14"/><polyline points="22 4 12 14.01 9 11.01"/></svg>"##
    );
    let doc = SvgDocument::parse(&svg).unwrap();
    let pm = doc.render_rgba(48, 48, Color::rgb(0, 128, 255));
    let cov = alpha_sum(&pm);
    assert!(cov > 150.0 && cov < 800.0, "{cov}");
    // Every visible pixel uses the injected color.
    // (Compared premultiplied: storage is premultiplied 8-bit, so straight
    // color carries rounding error proportional to 1/alpha.)
    for p in pm.data().as_chunks::<4>().0.iter().filter(|p| p[3] > 0) {
        let pre = |c: u8, k: u32| ((c as u32 * p[3] as u32 + 127) / 255).abs_diff(k * p[3] as u32 / 255);
        assert!(pre(p[0], 0) <= 1 && pre(p[1], 128) <= 1 && pre(p[2], 255) <= 1, "{p:?}");
    }
    // Center of the circle is empty.
    assert_eq!(px(&pm, 20, 30)[3], 0);
}

#[test]
fn material_style_icon_renders() {
    // Material "home" icon (filled).
    let svg = format!(r##"<svg {SVG} viewBox="0 0 24 24"><path d="M10 20v-6h4v6h5v-8h3L12 3 2 12h3v8z"/></svg>"##);
    let pm = SvgDocument::parse(&svg).unwrap().render_rgba(24, 24, Color::BLACK);
    let expected_area = 0.5 * 20.0 * 9.0 + 14.0 * 8.0 - 4.0 * 6.0; // roof + body - door
    assert!((alpha_sum(&pm) - expected_area).abs() < 1.5, "{}", alpha_sum(&pm));
    assert_eq!(px(&pm, 12, 18)[3], 0, "door is open");
}

#[test]
fn scene_output_structure() {
    let doc = SvgDocument::parse(&format!(
        r##"<svg {SVG} viewBox="0 0 10 10"><g opacity="0.5"><rect width="10" height="10" fill="red" stroke="blue"/></g></svg>"##
    ))
    .unwrap();
    let scene = doc.flatten(20, 20, Color::BLACK);
    assert_eq!((scene.width, scene.height), (20, 20));
    let kinds: Vec<&str> = scene
        .commands()
        .iter()
        .map(|c| match c {
            SceneCommand::Fill(_) => "fill",
            SceneCommand::Stroke(_) => "stroke",
            SceneCommand::PushLayer(_) => "push",
            SceneCommand::PopLayer => "pop",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["push", "fill", "stroke", "pop"]);
    if let SceneCommand::Fill(f) = &scene.commands()[1] {
        assert_eq!(f.transform.apply(Point::new(10.0, 10.0)), Point::new(20.0, 20.0));
        assert_eq!(f.paint, Paint::Solid(Color::rgb(255, 0, 0)));
    }
    assert_eq!(scene.render(), doc.render_rgba(20, 20, Color::BLACK));
}

struct BoxOutliner;

impl GlyphOutliner for BoxOutliner {
    /// Every character is a `size/2` wide, `size` tall box above the baseline.
    fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
        let w = req.font_size / 2.0;
        let mut path = Path::new();
        for (i, ch) in req.text.chars().enumerate() {
            if ch != ' ' {
                path.extend(&Path::rect(
                    i as f32 * w,
                    -req.font_size,
                    w * 0.8,
                    req.font_size,
                    0.0,
                    0.0,
                ));
            }
        }
        Some(TextOutline::new(path, w * req.text.chars().count() as f32))
    }
}

#[test]
fn text_via_glyph_outliner() {
    let doc = SvgDocument::parse(&format!(
        r##"<svg {SVG} width="100" height="20"><text x="50" y="15" font-size="10" text-anchor="middle" fill="red">  ab
           <tspan fill="blue">cd</tspan></text></svg>"##
    ))
    .unwrap();
    // Without an outliner text is skipped.
    assert_eq!(alpha_sum(&doc.render_rgba(100, 20, Color::BLACK)), 0.0);
    let opts = RenderOptions::default().glyph_outliner(Some(&BoxOutliner));
    let pm = doc.render_rgba_with_options(100, 20, Color::BLACK, &opts).unwrap();
    // "ab cd" = 5 chars * 5 = 25 wide, centered at 50 => starts at 37.5.
    assert_eq!(px(&pm, 39, 10), [255, 0, 0, 255]); // 'a'
    assert_eq!(px(&pm, 53, 10), [0, 0, 255, 255]); // 'c'
    assert_eq!(px(&pm, 36, 10)[3], 0);
}

#[test]
fn luminance_and_alpha_masks() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="40" height="10">
              <mask id="half" maskUnits="userSpaceOnUse" x="0" y="0" width="40" height="10">
                <rect width="5" height="10" fill="white"/><rect x="5" width="5" height="10" fill="#808080"/>
              </mask>
              <mask id="alpha" style="mask-type: alpha" maskUnits="userSpaceOnUse" x="0" y="0" width="40" height="10">
                <rect x="20" width="10" height="10" fill="black" fill-opacity="0.5"/>
              </mask>
              <rect width="10" height="10" fill="red" mask="url(#half)"/>
              <rect x="20" width="10" height="10" fill="blue" mask="url(#alpha)"/>
            </svg>"##
        ),
        40,
        10,
    );
    assert_eq!(px(&pm, 2, 5), [255, 0, 0, 255]);
    // #808080: luminance 128/255 (coefficients sum to 1).
    assert!(near(px(&pm, 7, 5), [255, 0, 0, 128], 1));
    // A black but half-transparent alpha mask: 50% coverage.
    assert!(near(px(&pm, 25, 5), [0, 0, 255, 128], 1));
    // Black content in a luminance mask hides everything.
    assert_eq!(px(&pm, 15, 5)[3], 0);
}

#[test]
fn mask_bbox_units_and_region() {
    // Default units: region is -10%..120% of the bbox; content in user space.
    // maskContentUnits=objectBoundingBox: content in bbox fractions.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="10">
              <mask id="m" maskContentUnits="objectBoundingBox"><rect width="0.5" height="1" fill="white"/></mask>
              <mask id="r" x="0" y="0" width="0.5" height="1"><rect width="100" height="100" fill="white"/></mask>
              <rect width="10" height="10" fill="lime" mask="url(#m)"/>
              <rect x="10" width="10" height="10" fill="blue" mask="url(#r)"/>
            </svg>"##
        ),
        20,
        10,
    );
    assert_eq!(px(&pm, 2, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 7, 5)[3], 0);
    assert_eq!(px(&pm, 12, 5), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 17, 5)[3], 0, "outside the mask region");
}

#[test]
fn nested_mask_and_group_mask() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="10" height="10">
              <mask id="inner" maskUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><rect width="10" height="5" fill="white"/></mask>
              <mask id="outer" maskUnits="userSpaceOnUse" x="0" y="0" width="10" height="10" mask="url(#inner)"><rect width="5" height="10" fill="white"/></mask>
              <g mask="url(#outer)"><rect width="10" height="10" fill="red"/></g>
            </svg>"##
        ),
        10,
        10,
    );
    assert_eq!(px(&pm, 2, 2)[3], 255);
    assert_eq!(px(&pm, 7, 2)[3], 0);
    assert_eq!(px(&pm, 2, 7)[3], 0);
}

#[test]
fn pattern_checkerboard_user_space() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="8" height="8">
              <pattern id="p" patternUnits="userSpaceOnUse" width="2" height="2">
                <rect width="1" height="1" fill="black"/><rect x="1" y="1" width="1" height="1" fill="red"/>
              </pattern>
              <rect width="8" height="8" fill="url(#p)"/>
            </svg>"##
        ),
        8,
        8,
    );
    for y in 0..8 {
        for x in 0..8 {
            let expect = match (x % 2, y % 2) {
                (0, 0) => [0, 0, 0, 255],
                (1, 1) => [255, 0, 0, 255],
                _ => [0, 0, 0, 0],
            };
            assert!(near(px(&pm, x, y), expect, 2), "({x},{y}) {:?}", px(&pm, x, y));
        }
    }
}

#[test]
fn pattern_bbox_units_viewbox_transform_and_href() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="40" height="10">
              <!-- Default patternUnits=objectBoundingBox: tile is half the bbox wide. -->
              <pattern id="half" width="0.5" height="1"><rect width="2" height="10" fill="lime"/></pattern>
              <!-- viewBox content scaled into a 10x10 tile. -->
              <pattern id="vb" patternUnits="userSpaceOnUse" width="10" height="10" viewBox="0 0 1 1"><rect width="0.5" height="1" fill="blue"/></pattern>
              <!-- Inherits tile and content, shifted by patternTransform. -->
              <pattern id="shift" href="#vb" patternTransform="translate(5 0)"/>
              <rect width="10" height="10" fill="url(#half)"/>
              <rect x="10" width="10" height="10" fill="url(#vb)"/>
              <rect x="20" width="10" height="10" fill="url(#shift)"/>
            </svg>"##
        ),
        40,
        10,
    );
    assert_eq!(px(&pm, 0, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 3, 5)[3], 0);
    assert_eq!(px(&pm, 5, 5), [0, 255, 0, 255], "second tile starts at x=5");
    assert_eq!(px(&pm, 12, 5), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 17, 5)[3], 0);
    assert_eq!(px(&pm, 22, 5)[3], 0, "shifted by 5");
    assert_eq!(px(&pm, 27, 5), [0, 0, 255, 255]);
}

#[test]
fn pattern_opacity_and_fallback() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="2" height="1">
              <pattern id="p" patternUnits="userSpaceOnUse" width="1" height="1"><rect width="1" height="1" fill="blue"/></pattern>
              <pattern id="empty" width="0" height="0"/>
              <rect width="1" height="1" fill="url(#p)" fill-opacity="0.5"/>
              <rect x="1" width="1" height="1" fill="url(#empty) red"/>
            </svg>"##
        ),
        2,
        1,
    );
    assert!(near(px(&pm, 0, 0), [0, 0, 255, 128], 2));
    // A pattern with a zero-size tile disables rendering (no fallback, per spec).
    assert_eq!(px(&pm, 1, 0)[3], 0);
}

#[test]
fn markers_start_mid_end_and_orient() {
    // Markers are 2x2 squares centred on the vertex (refX/refY = 1),
    // markerUnits=userSpaceOnUse so stroke width does not scale them.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="30" height="30">
              <marker id="s" markerUnits="userSpaceOnUse" markerWidth="2" markerHeight="2" refX="1" refY="1"><rect width="2" height="2" fill="red"/></marker>
              <marker id="m" markerUnits="userSpaceOnUse" markerWidth="2" markerHeight="2" refX="1" refY="1"><rect width="2" height="2" fill="lime"/></marker>
              <marker id="e" markerUnits="userSpaceOnUse" markerWidth="2" markerHeight="2" refX="1" refY="1"><rect width="2" height="2" fill="blue"/></marker>
              <polyline points="5,5 15,5 15,15" fill="none" stroke="none" marker-start="url(#s)" marker-mid="url(#m)" marker-end="url(#e)"/>
            </svg>"##
        ),
        30,
        30,
    );
    assert_eq!(px(&pm, 5, 5), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 15, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 15, 15), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 10, 5)[3], 0);
}

#[test]
fn marker_auto_orientation_and_stroke_width_units() {
    // An "arrow" 4 long, 2 wide, starting at the vertex and pointing along the path.
    let marker = r##"<marker id="a" orient="auto" markerWidth="4" markerHeight="2" refX="0" refY="1"><rect width="4" height="2" fill="red"/></marker>"##;
    let pm = render(
        &format!(
            r##"<svg {SVG} width="30" height="30">{marker}
              <line x1="2" y1="2" x2="10" y2="2" stroke="none" marker-end="url(#a)"/>
              <line x1="20" y1="2" x2="20" y2="10" stroke="none" marker-end="url(#a)"/>
              <line x1="2" y1="20" x2="10" y2="20" stroke="black" stroke-width="2" stroke-opacity="0" marker-end="url(#a)"/>
            </svg>"##
        ),
        30,
        30,
    );
    // Horizontal: arrow extends right of (10,2).
    assert_eq!(px(&pm, 12, 2)[3], 255);
    assert_eq!(px(&pm, 8, 2)[3], 0);
    // Vertical: arrow extends below (20,10).
    assert_eq!(px(&pm, 20, 12)[3], 255);
    assert_eq!(px(&pm, 22, 12)[3], 0);
    // markerUnits=strokeWidth (default) with stroke-width 2: arrow is 8 long.
    assert_eq!(px(&pm, 17, 20)[3], 255);
    assert_eq!(px(&pm, 19, 20)[3], 0);
}

#[test]
fn marker_auto_start_reverse_and_closed_path() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="30" height="10">
              <marker id="a" orient="auto-start-reverse" markerUnits="userSpaceOnUse" markerWidth="4" markerHeight="2" refY="1"><rect width="4" height="2" fill="red"/></marker>
              <line x1="10" y1="5" x2="20" y2="5" stroke="none" marker-start="url(#a)" marker-end="url(#a)"/>
            </svg>"##
        ),
        30,
        10,
    );
    assert_eq!(px(&pm, 8, 5)[3], 255, "start marker reversed to point left");
    assert_eq!(px(&pm, 12, 5)[3], 0);
    assert_eq!(px(&pm, 22, 5)[3], 255);
}

#[test]
fn paint_order_stroke_first() {
    // Stroke 4 wide centred on the rect edge: with paint-order=stroke the
    // fill covers the inner half of the stroke.
    let mk = |order: &str| {
        render(
            &format!(
                r#"<svg {SVG} width="20" height="20"><rect x="5" y="5" width="10" height="10" fill="red" stroke="blue" stroke-width="4" paint-order="{order}"/></svg>"#
            ),
            20,
            20,
        )
    };
    assert_eq!(px(&mk("normal"), 6, 10), [0, 0, 255, 255]);
    assert_eq!(px(&mk("stroke"), 6, 10), [255, 0, 0, 255]);
    assert_eq!(
        px(&mk("stroke fill"), 4, 10),
        [0, 0, 255, 255],
        "outer half still stroked"
    );
}

#[test]
fn non_scaling_stroke_uses_device_pixels() {
    let mk = |effect: &str| {
        alpha_sum(&render(
            &format!(
                r#"<svg {SVG} viewBox="0 0 10 10"><line x1="0" y1="5" x2="10" y2="5" stroke="black" stroke-width="0.2" vector-effect="{effect}"/></svg>"#
            ),
            100,
            100,
        ))
    };
    // Scaled: 0.2 user units * 10 = 2 px wide; non-scaling: 0.2 px wide.
    assert!((mk("none") - 200.0).abs() < 1.0);
    // A 0.2 px line hits one of the 8 sub-scanlines in each of two rows,
    // so coverage is quantised to 1/8 vertically: 25 rather than 20.
    let ns = mk("non-scaling-stroke");
    assert!((15.0..=30.0).contains(&ns), "{ns}");
}

#[test]
fn crisp_edges_disable_antialiasing() {
    let pm = render(
        &format!(
            r#"<svg {SVG} width="4" height="1"><rect x="0.4" width="2.2" height="1" shape-rendering="crispEdges"/></svg>"#
        ),
        4,
        1,
    );
    for x in 0..4 {
        let a = px(&pm, x, 0)[3];
        assert!(a == 0 || a == 255, "pixel {x} has partial alpha {a}");
    }
    assert_eq!(px(&pm, 1, 0)[3], 255);
}

#[test]
fn mix_blend_modes() {
    let mk = |mode: &str, top: &str, bottom: &str| {
        let pm = render(
            &format!(
                r#"<svg {SVG} width="1" height="1"><rect width="1" height="1" fill="{bottom}"/><rect width="1" height="1" fill="{top}" style="mix-blend-mode: {mode}"/></svg>"#
            ),
            1,
            1,
        );
        px(&pm, 0, 0)
    };
    assert_eq!(mk("multiply", "blue", "yellow"), [0, 0, 0, 255]);
    assert_eq!(mk("screen", "blue", "yellow"), [255, 255, 255, 255]);
    assert_eq!(mk("difference", "white", "red"), [0, 255, 255, 255]);
    assert_eq!(mk("darken", "#808080", "#ff0000"), [128, 0, 0, 255]);
    assert_eq!(mk("normal", "blue", "yellow"), [0, 0, 255, 255]);
    // Luminosity of white onto red gives white (clipped).
    assert_eq!(mk("luminosity", "white", "red"), [255, 255, 255, 255]);
    // Blending onto transparent behaves like normal.
    let pm = render(
        &format!(
            r#"<svg {SVG} width="1" height="1"><rect width="1" height="1" fill="blue" style="mix-blend-mode: multiply"/></svg>"#
        ),
        1,
        1,
    );
    assert_eq!(px(&pm, 0, 0), [0, 0, 255, 255]);
}

#[test]
fn css_combinators_attributes_and_pseudos() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="6" height="1">
              <style>
                g > rect {{ fill: red }}
                g rect + rect {{ fill: blue }}
                rect ~ circle {{ fill: lime }}
                [data-k="v"] {{ fill: yellow }}
                svg > rect:last-child {{ fill: aqua }}
                g.x rect:first-child {{ fill: fuchsia }}
              </style>
              <g><rect width="1" height="1"/><rect x="1" width="1" height="1"/></g>
              <g><rect x="2" width="1" height="1" fill="black"/><circle cx="3.5" cy="0.5" r="0.5"/></g>
              <g class="x"><rect x="4" width="1" height="1" data-k="v"/></g>
              <rect x="5" width="1" height="1"/>
            </svg>"##
        ),
        6,
        1,
    );
    assert_eq!(px(&pm, 0, 0), [255, 0, 0, 255], "g > rect");
    assert_eq!(px(&pm, 1, 0), [0, 0, 255, 255], "adjacent sibling");
    assert_eq!(
        px(&pm, 2, 0),
        [255, 0, 0, 255],
        "stylesheet beats presentation attribute"
    );
    assert!(px(&pm, 3, 0)[1] > 200, "general sibling");
    // [data-k] (0,1,0) < g.x rect:first-child (0,2,1): fuchsia wins.
    assert_eq!(px(&pm, 4, 0), [255, 0, 255, 255]);
    assert_eq!(px(&pm, 5, 0), [0, 255, 255, 255], ":last-child");
}

#[test]
fn css_important_precedence() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="3" height="1">
              <style>#a {{ fill: red }} .b {{ fill: lime !important }} #c {{ fill: red !important }}</style>
              <rect id="a" width="1" height="1" style="fill: blue"/>
              <rect class="b" x="1" width="1" height="1" style="fill: blue"/>
              <rect id="c" x="2" width="1" height="1" style="fill: blue !important"/>
            </svg>"##
        ),
        3,
        1,
    );
    assert_eq!(px(&pm, 0, 0), [0, 0, 255, 255], "inline beats stylesheet");
    assert_eq!(px(&pm, 1, 0), [0, 255, 0, 255], "!important beats inline");
    assert_eq!(
        px(&pm, 2, 0),
        [0, 0, 255, 255],
        "inline !important beats stylesheet !important"
    );
}

#[test]
fn css_transform_property_and_origin() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="10">
              <style>.t {{ transform: translateX(10px) }} .r {{ transform: rotate(180deg); transform-origin: 5px 5px }}</style>
              <rect class="t" width="2" height="2" fill="red" transform="translate(100 100)"/>
              <rect class="r" width="2" height="2" fill="blue"/>
            </svg>"##
        ),
        20,
        10,
    );
    assert_eq!(
        px(&pm, 11, 1),
        [255, 0, 0, 255],
        "CSS transform overrides the attribute"
    );
    // rotate 180 around (5,5): (0..2, 0..2) -> (8..10, 8..10)
    assert_eq!(px(&pm, 9, 9), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 1, 1)[3], 0);
}

#[test]
fn switch_and_conditional_processing() {
    let svg = format!(
        r##"<svg {SVG} width="3" height="1">
          <switch>
            <rect width="1" height="1" fill="red" requiredExtensions="http://example.org/ext"/>
            <rect width="1" height="1" fill="blue" systemLanguage="fr, de"/>
            <rect width="1" height="1" fill="lime" systemLanguage="en"/>
            <rect width="1" height="1" fill="black"/>
          </switch>
          <rect x="1" width="1" height="1" fill="red" systemLanguage="ja"/>
          <rect x="2" width="1" height="1" fill="blue" systemLanguage="en-GB, ja"/>
        </svg>"##
    );
    let doc = SvgDocument::parse(&svg).unwrap();
    let pm = doc.render_rgba(3, 1, Color::BLACK);
    assert_eq!(px(&pm, 0, 0), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 1, 0)[3], 0, "systemLanguage applies outside <switch> too");
    assert_eq!(px(&pm, 2, 0), [0, 0, 255, 255], "user 'en' matches 'en-GB'");
    let fr = RenderOptions::default().languages(&["fr-CA"]);
    let pm = doc.render_rgba_with_options(3, 1, Color::BLACK, &fr).unwrap();
    assert_eq!(px(&pm, 0, 0), [0, 0, 255, 255], "fr-CA matches 'fr'");
}

/// Glyph boxes 5 wide (advance 5) for every character, 10 tall.
fn box_opts() -> RenderOptions<'static> {
    RenderOptions::default().glyph_outliner(Some(&BoxOutliner))
}

#[test]
fn text_per_glyph_lists_and_spacing() {
    let doc = SvgDocument::parse(&format!(
        r#"<svg {SVG} width="100" height="40">
          <text x="10 30 50" y="15" font-size="10" fill="red">abcd</text>
          <text x="10" y="35" dx="0 5" font-size="10" letter-spacing="2" fill="blue">ab</text>
        </svg>"#
    ))
    .unwrap();
    let pm = doc
        .render_rgba_with_options(100, 40, Color::BLACK, &box_opts())
        .unwrap();
    // a at 10, b at 30, c at 50, d follows c at 55.
    assert_eq!(px(&pm, 11, 10), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 31, 10), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 51, 10), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 56, 10), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 21, 10)[3], 0);
    // a at 10; b at 10 + 5 (advance) + 2 (letter-spacing) + 5 (dx) = 22.
    assert_eq!(px(&pm, 11, 30), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 16, 30)[3], 0);
    assert_eq!(px(&pm, 23, 30), [0, 0, 255, 255]);
}

#[test]
fn text_rotate_and_text_path() {
    let doc = SvgDocument::parse(&format!(
        r##"<svg {SVG} width="60" height="60">
          <path id="down" d="M 40 0 V 60"/>
          <text font-size="10" fill="lime"><textPath href="#down" startOffset="20">a</textPath></text>
          <text x="10" y="50" rotate="90" font-size="10" fill="red">a</text>
        </svg>"##
    ))
    .unwrap();
    let pm = doc.render_rgba_with_options(60, 60, Color::BLACK, &box_opts()).unwrap();
    // Along a downward path glyphs turn 90° clockwise: the 10-tall box
    // (which sits above the baseline) now extends to the right of x=40,
    // centred on arc length 20 + 2.5.
    assert_eq!(px(&pm, 45, 22), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 35, 22)[3], 0);
    // rotate=90 turns the box clockwise around the pen at (10, 50): it
    // ends up right of the pen and just below the baseline.
    assert_eq!(px(&pm, 15, 52), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 12, 45)[3], 0);
}

#[test]
fn text_preserve_whitespace() {
    let doc = SvgDocument::parse(&format!(
        r#"<svg {SVG} width="100" height="20"><text x="0" y="15" font-size="10" xml:space="preserve">  a</text></svg>"#
    ))
    .unwrap();
    let pm = doc
        .render_rgba_with_options(100, 20, Color::BLACK, &box_opts())
        .unwrap();
    // Two preserved spaces (5 each) before "a".
    assert_eq!(px(&pm, 2, 10)[3], 0);
    assert_eq!(px(&pm, 11, 10)[3], 255);
}

#[test]
fn filter_flood_offset_and_composite() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="30" height="10">
              <filter id="flood" filterUnits="userSpaceOnUse" x="0" y="0" width="10" height="10">
                <feFlood flood-color="lime" flood-opacity="0.5"/>
              </filter>
              <filter id="off" filterUnits="userSpaceOnUse" x="10" y="0" width="10" height="10"><feOffset dx="3" dy="0"/></filter>
              <filter id="in" filterUnits="userSpaceOnUse" x="20" y="0" width="10" height="10">
                <feFlood flood-color="blue" result="f"/>
                <feComposite in="f" in2="SourceAlpha" operator="in"/>
              </filter>
              <rect x="4" y="4" width="2" height="2" fill="red" filter="url(#flood)"/>
              <rect x="10" width="2" height="10" fill="red" filter="url(#off)"/>
              <rect x="22" width="3" height="10" fill="red" filter="url(#in)"/>
            </svg>"##
        ),
        30,
        10,
    );
    // The flood replaces the source and fills the whole filter region.
    assert!(near(px(&pm, 1, 1), [0, 255, 0, 128], 1));
    assert!(near(px(&pm, 5, 5), [0, 255, 0, 128], 1));
    // Offset moves the rect right by 3.
    assert_eq!(px(&pm, 10, 5)[3], 0);
    assert_eq!(px(&pm, 13, 5), [255, 0, 0, 255]);
    // Flood clipped to the source alpha: a blue rect where the red one was.
    assert_eq!(px(&pm, 23, 5), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 27, 5)[3], 0);
}

#[test]
fn filter_blur_conserves_coverage_and_spreads() {
    let mk = |filter: &str| {
        render(
            &format!(
                r#"<svg {SVG} width="60" height="60"><filter id="b" filterUnits="userSpaceOnUse" x="0" y="0" width="60" height="60">{filter}</filter>
                   <rect x="25" y="25" width="10" height="10" filter="url(#b)"/></svg>"#
            ),
            60,
            60,
        )
    };
    let sharp = mk(r#"<feOffset/>"#);
    for sd in ["1", "4"] {
        let blurred = mk(&format!(r#"<feGaussianBlur stdDeviation="{sd}"/>"#));
        assert!((alpha_sum(&blurred) - alpha_sum(&sharp)).abs() < 2.0, "sd {sd}");
        assert!(px(&blurred, 22, 30)[3] > 0, "spreads outside the rect");
        assert!(px(&blurred, 30, 30)[3] < 255 || sd == "1");
        // Symmetric.
        assert_eq!(px(&blurred, 20, 30)[3], px(&blurred, 39, 30)[3]);
    }
}

#[test]
fn filter_color_matrix_morphology_and_merge() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="40" height="10">
              <filter id="gray" color-interpolation-filters="sRGB"><feColorMatrix type="saturate" values="0"/></filter>
              <filter id="grow" filterUnits="userSpaceOnUse" x="10" y="0" width="10" height="10"><feMorphology operator="dilate" radius="2"/></filter>
              <filter id="merge" filterUnits="userSpaceOnUse" x="20" y="0" width="20" height="10">
                <feFlood flood-color="blue" result="bg"/>
                <feMerge><feMergeNode in="bg"/><feMergeNode in="SourceGraphic"/></feMerge>
              </filter>
              <rect width="10" height="10" fill="red" filter="url(#gray)"/>
              <rect x="14" y="4" width="2" height="2" fill="lime" filter="url(#grow)"/>
              <rect x="25" width="5" height="10" fill="red" filter="url(#merge)"/>
            </svg>"##
        ),
        40,
        10,
    );
    // saturate(0) of red = 0.213 * 255 ≈ 54 gray.
    assert!(near(px(&pm, 5, 5), [54, 54, 54, 255], 2));
    // Dilate by 2: the 2x2 square becomes 6x6 (x 12..18).
    assert_eq!(px(&pm, 12, 5)[1], 255);
    assert_eq!(px(&pm, 11, 5)[3], 0);
    // Merge: source over flood.
    assert_eq!(px(&pm, 22, 5), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 27, 5), [255, 0, 0, 255]);
}

#[test]
fn css_filter_functions() {
    let mk = |f: &str| {
        let pm = render(
            &format!(
                r#"<svg {SVG} width="10" height="10"><rect width="10" height="10" fill="red" style="filter: {f}"/></svg>"#
            ),
            10,
            10,
        );
        px(&pm, 5, 5)
    };
    assert!(near(mk("invert(1)"), [0, 255, 255, 255], 1));
    assert!(near(mk("opacity(0.5)"), [255, 0, 0, 128], 1));
    assert!(near(mk("grayscale(1)"), [54, 54, 54, 255], 2));
    assert!(near(mk("brightness(0.5)"), [128, 0, 0, 255], 1));
    assert!(near(mk("grayscale(1) invert(1)"), [201, 201, 201, 255], 2), "chained");
    assert!(near(mk("none"), [255, 0, 0, 255], 0));
    // drop-shadow extends beyond the element.
    let pm = render(
        &format!(
            r#"<svg {SVG} width="20" height="20"><rect width="10" height="10" fill="red" style="filter: drop-shadow(5px 5px blue)"/></svg>"#
        ),
        20,
        20,
    );
    assert_eq!(px(&pm, 12, 12), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 5, 5), [255, 0, 0, 255]);
}

#[test]
fn filter_turbulence_is_deterministic_and_invalid_refs_hide() {
    let svg = format!(
        r##"<svg {SVG} width="32" height="32">
          <filter id="t" filterUnits="userSpaceOnUse" x="0" y="0" width="32" height="32"><feTurbulence baseFrequency="0.1" numOctaves="3" seed="7"/></filter>
          <rect width="32" height="32" filter="url(#t)"/>
          <rect width="32" height="32" fill="red" filter="url(#missing)"/>
        </svg>"##
    );
    let a = render(&svg, 32, 32);
    let b = render(&svg, 32, 32);
    assert_eq!(a, b);
    assert!(alpha_sum(&a) > 10.0);
    // The red rect with a missing filter is not rendered.
    assert!(
        a.data()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| !(p[0] > 200 && p[1] < 50 && p[3] == 255))
    );
}

#[test]
fn large_coordinate_offsets_stay_precise() {
    // Map-style data: integer coordinates around 1e7, a viewBox zooming
    // into a 10-unit window. In f32, `a*x + e` cancels catastrophically
    // (5e8 - 5e8) and shapes land tens of pixels off.
    let svg = format!(
        r#"<svg {SVG} viewBox="10000000 20000000 10 10" width="512" height="512">
             <rect x="10000002" y="20000002" width="4" height="4" fill="red"/>
           </svg>"#
    );
    let pm = render(&svg, 512, 512);
    // The rect spans 2..6 units = 102.4..307.2 px on both axes.
    assert_eq!(px(&pm, 104, 104), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 305, 305), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 100, 200)[3], 0);
    assert_eq!(px(&pm, 310, 200)[3], 0);
}

#[test]
fn gradient_stops_interpolate_unpremultiplied() {
    // Transparent white fading to opaque blue: half-way the color is the
    // mean of white and blue (light blue) at 50% alpha, not pure blue.
    let pm = render(
        &format!(
            r#"<svg {SVG} width="101" height="1"><linearGradient id="g" gradientUnits="userSpaceOnUse" x2="101">
                 <stop offset="0" stop-color="white" stop-opacity="0"/><stop offset="1" stop-color="blue"/>
               </linearGradient><rect width="101" height="1" fill="url(#g)"/></svg>"#
        ),
        101,
        1,
    );
    assert!(near(px(&pm, 50, 0), [128, 128, 255, 128], 3), "{:?}", px(&pm, 50, 0));
}

#[test]
fn css_only_properties_ignore_attributes() {
    // `mix-blend-mode` and `isolation` are CSS properties, not presentation
    // attributes: as attributes they must have no effect.
    let mk = |attr: &str| {
        let pm = render(
            &format!(
                r#"<svg {SVG} width="1" height="1"><rect width="1" height="1" fill="yellow"/><rect width="1" height="1" fill="blue" {attr}/></svg>"#
            ),
            1,
            1,
        );
        px(&pm, 0, 0)
    };
    assert_eq!(
        mk(r#"mix-blend-mode="multiply""#),
        [0, 0, 255, 255],
        "attribute ignored"
    );
    assert_eq!(
        mk(r#"style="mix-blend-mode: multiply""#),
        [0, 0, 0, 255],
        "property applies"
    );
    // An `isolation` attribute does not isolate: the child still blends
    // with the backdrop outside the group.
    let pm = render(
        &format!(
            r#"<svg {SVG} width="1" height="1"><rect width="1" height="1" fill="yellow"/><g isolation="isolate"><rect width="1" height="1" fill="blue" style="mix-blend-mode: multiply"/></g></svg>"#
        ),
        1,
        1,
    );
    assert_eq!(px(&pm, 0, 0), [0, 0, 0, 255]);
}

#[test]
fn transform_origin_keywords_and_paint_servers() {
    // One-value `center` centers on both axes; `bottom` alone sets y.
    let rotate = |origin: &str| {
        render(
            &format!(
                r#"<svg {SVG} width="20" height="20"><rect x="8" y="8" width="4" height="2" transform="rotate(180)" transform-origin="{origin}"/></svg>"#
            ),
            20,
            20,
        )
    };
    // rotate(180) around (10, 10): (8..12, 8..10) -> (8..12, 10..12)
    let c = rotate("center");
    assert_eq!(px(&c, 10, 11)[3], 255);
    assert_eq!(px(&c, 10, 9)[3], 0);
    // around (10, 20) ("bottom" = center bottom): -> (8..12, 30..32), off canvas
    assert!(rotate("bottom").data().iter().all(|&b| b == 0));
    // around (0, 10) ("left"): -> (-12..-8, 10..12), off canvas
    assert!(rotate("left").data().iter().all(|&b| b == 0));
    // keyword order may be swapped: "top left" == "left top" == (0, 0)
    assert_eq!(rotate("top left"), rotate("left top"));

    // On a gradient in bounding-box units, "center" is the middle of the box:
    // a horizontal ramp flipped by scale(-1, 1) around it runs right to left.
    let pm = render(
        &format!(
            r#"<svg {SVG} width="10" height="1"><linearGradient id="g" gradientTransform="scale(-1 1)" transform-origin="center">
                 <stop offset="0" stop-color="black"/><stop offset="1" stop-color="white"/></linearGradient>
               <rect width="10" height="1" fill="url(#g)"/></svg>"#
        ),
        10,
        1,
    );
    assert!(
        px(&pm, 0, 0)[0] > 200 && px(&pm, 9, 0)[0] < 55,
        "{:?} {:?}",
        px(&pm, 0, 0),
        px(&pm, 9, 0)
    );
}

#[test]
fn ellipse_auto_radius() {
    // A missing or negative radius is `auto` (SVG 2) and takes the other one.
    for e in [r#"rx="5""#, r#"ry="5""#, r#"rx="-1" ry="5""#, r#"rx="5" ry="auto""#] {
        let pm = render(
            &format!(r#"<svg width="20" height="20"><ellipse cx="10" cy="10" {e}/></svg>"#),
            20,
            20,
        );
        assert_eq!(px(&pm, 10, 10)[3], 255, "{e}");
        assert_eq!(px(&pm, 10, 6)[3], 255, "{e}");
        assert_eq!(px(&pm, 6, 10)[3], 255, "{e}");
        assert_eq!(px(&pm, 10, 2)[3], 0, "{e}");
        assert_eq!(px(&pm, 2, 10)[3], 0, "{e}");
    }
    // No radius at all, both negative, or an explicit zero: nothing.
    for e in ["", r#"rx="-1" ry="-1""#, r#"rx="0" ry="5""#, r#"rx="5" ry="0""#] {
        let pm = render(
            &format!(r#"<svg width="20" height="20"><ellipse cx="10" cy="10" {e}/></svg>"#),
            20,
            20,
        );
        assert_eq!(alpha_sum(&pm), 0.0, "{e}");
    }
}

#[test]
fn symbol_group_effects_apply() {
    let svg = r##"<svg width="10" height="10"><symbol id="s" opacity="0.5"><rect width="10" height="10" fill="#000"/></symbol><use href="#s"/></svg>"##;
    let a = px(&render(svg, 10, 10), 5, 5)[3];
    assert!((126..=129).contains(&a), "{a}");
    let svg = r##"<svg width="10" height="10"><clipPath id="c"><rect width="5" height="10"/></clipPath><symbol id="s" clip-path="url(#c)"><rect width="10" height="10"/></symbol><use href="#s"/></svg>"##;
    let pm = render(svg, 10, 10);
    assert_eq!(px(&pm, 2, 5)[3], 255);
    assert_eq!(px(&pm, 7, 5)[3], 0);
}

#[test]
fn invalid_filter_function_list_is_ignored() {
    let draw = |f: &str| {
        let svg = format!(
            r#"<svg width="10" height="10"><rect width="10" height="10" fill="rgb(46,139,87)" filter="{f}"/></svg>"#
        );
        px(&render(&svg, 10, 10), 5, 5)
    };
    let plain = [46, 139, 87, 255];
    for f in [
        "hue-rotate(45)",
        "grayscale() hue-rotate(random) opacity(0.5)",
        "opacity(-1)",
        "frobnicate(1)",
        "blur(-2)",
        "drop-shadow()",
        "drop-shadow(4)",
        "drop-shadow(red, 1, 2)",
        "drop-shadow(1 2 3 4)",
        "drop-shadow(1 2 red blue)",
    ] {
        assert!(near(draw(f), plain, 1), "{f}: {:?}", draw(f));
    }
    for f in [
        "hue-rotate(45deg)",
        "grayscale()",
        "opacity(50%)",
        "hue-rotate(0) invert()",
        "drop-shadow(1 2 3 red) invert()",
    ] {
        assert!(!near(draw(f), plain, 4), "{f}");
    }
}

#[test]
fn singular_paint_server_transforms_are_ignored() {
    let svg = r##"<svg width="10" height="10"><linearGradient id="g" gradientTransform="matrix(0 0 0 0 0 0)"><stop stop-color="#f00"/><stop offset="1" stop-color="#00f"/></linearGradient><rect width="10" height="10" fill="url(#g)"/></svg>"##;
    let pm = render(svg, 10, 10);
    assert!(px(&pm, 0, 5)[0] > 200 && px(&pm, 9, 5)[2] > 200);
    let svg = r##"<svg width="10" height="10"><pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse" patternTransform="scale(0)"><rect width="10" height="10" fill="#0f0"/></pattern><rect width="10" height="10" fill="url(#p)"/></svg>"##;
    assert!(near(px(&render(svg, 10, 10), 5, 5), [0, 255, 0, 255], 1));
}

#[test]
fn mask_color_interpolation_linear_rgb() {
    let draw = |ci: &str| {
        let svg = format!(
            r##"<svg width="10" height="10"><mask id="m" {ci}><rect width="10" height="10" fill="rgb(128,128,128)"/></mask><rect width="10" height="10" mask="url(#m)"/></svg>"##
        );
        px(&render(&svg, 10, 10), 5, 5)[3]
    };
    assert!((126..=130).contains(&draw("")), "{}", draw(""));
    assert!((126..=130).contains(&draw(r#"color-interpolation="sRGB""#)));
    // sRGB 128 is 21.6% linear light.
    let lin = draw(r#"color-interpolation="linearRGB""#);
    assert!((53..=57).contains(&lin), "{lin}");
}

#[test]
fn root_transform_applies_after_view_box_about_center() {
    // scale(0.5) about the canvas center: the 20×20 canvas content shrinks to 5..15.
    let svg = r#"<svg width="20" height="20" viewBox="0 0 10 10" transform="scale(0.5)"><rect width="10" height="10"/></svg>"#;
    let pm = render(svg, 20, 20);
    assert_eq!(px(&pm, 4, 10)[3], 0);
    assert_eq!(px(&pm, 6, 10)[3], 255);
    assert_eq!(px(&pm, 14, 14)[3], 255);
    assert_eq!(px(&pm, 16, 10)[3], 0);
    let svg = r#"<svg width="20" height="20" transform="translate(5 0)" transform-origin="0 0"><rect width="5" height="5"/></svg>"#;
    let pm = render(svg, 40, 40);
    assert_eq!(px(&pm, 5, 5)[3], 0);
    assert_eq!(px(&pm, 15, 5)[3], 255);
}

#[test]
fn nested_svg_transform_applies() {
    let svg = r#"<svg width="20" height="20"><svg width="5" height="5" transform="translate(10 10)"><rect width="10" height="10"/></svg></svg>"#;
    let pm = render(svg, 20, 20);
    assert_eq!(px(&pm, 2, 2)[3], 0);
    assert_eq!(px(&pm, 12, 12)[3], 255);
    assert_eq!(px(&pm, 16, 16)[3], 0); // clipped to the 5×5 viewport
}

#[test]
fn use_of_svg_keeps_its_position() {
    let svg = r##"<svg width="20" height="20"><defs><svg id="s" x="10" y="10" width="5" height="5"><rect width="20" height="20"/></svg></defs><use href="#s" width="8" height="8"/></svg>"##;
    let pm = render(svg, 20, 20);
    assert_eq!(px(&pm, 5, 5)[3], 0);
    assert_eq!(px(&pm, 11, 11)[3], 255);
    assert_eq!(px(&pm, 17, 17)[3], 255); // use width/height override the svg's
    assert_eq!(px(&pm, 19, 19)[3], 0);
}

#[test]
fn clip_path_on_clip_path_children() {
    // Each child is clipped to the top half of its own bounding box.
    let svg = r##"<svg width="20" height="20"><clipPath id="half" clipPathUnits="objectBoundingBox"><rect width="1" height="0.5"/></clipPath><clipPath id="c"><rect width="8" height="20" clip-path="url(#half)"/><rect x="12" width="8" height="20" clip-path="url(#half)"/></clipPath><rect width="20" height="20" clip-path="url(#c)"/></svg>"##;
    let pm = render(svg, 20, 20);
    assert_eq!(px(&pm, 4, 5)[3], 255);
    assert_eq!(px(&pm, 16, 5)[3], 255);
    assert_eq!(px(&pm, 10, 5)[3], 0);
    assert_eq!(px(&pm, 4, 15)[3], 0);
    assert_eq!(px(&pm, 16, 15)[3], 0);
    // A child clipped by an empty clip path contributes nothing.
    let svg = r##"<svg width="20" height="20"><clipPath id="e"/><clipPath id="c"><rect width="20" height="20" clip-path="url(#e)"/></clipPath><rect width="20" height="20" clip-path="url(#c)"/></svg>"##;
    assert_eq!(alpha_sum(&render(svg, 20, 20)), 0.0);
}

#[test]
fn clip_children_alternating_own_clips() {
    // Children alternate between two user-space clips (top half, left
    // half) at different positions, so each own clip is rendered over a
    // different part of the canvas.
    let svg = r##"<svg width="20" height="20"><clipPath id="a"><rect width="20" height="10"/></clipPath><clipPath id="b"><rect width="10" height="20"/></clipPath><clipPath id="c"><rect width="4" height="20" clip-path="url(#a)"/><rect x="16" width="4" height="20" clip-path="url(#b)"/><rect x="6" width="4" height="20" clip-path="url(#a)"/><rect y="16" width="20" height="4" clip-path="url(#b)"/><rect x="2" width="1" height="20"/></clipPath><rect width="20" height="20" clip-path="url(#c)"/></svg>"##;
    let pm = render(svg, 20, 20);
    let inside = [(1, 1), (7, 5), (3, 18), (9, 17), (2, 12)];
    let outside = [(1, 15), (17, 5), (7, 15), (5, 5), (15, 18), (12, 2)];
    for (x, y) in inside {
        assert_eq!(px(&pm, x, y)[3], 255, "({x}, {y})");
    }
    for (x, y) in outside {
        assert_eq!(px(&pm, x, y)[3], 0, "({x}, {y})");
    }
}

#[test]
fn clip_of_many_overlapping_shapes_is_their_union() {
    // Repeated shapes with fractional edges: the union saturates instead
    // of creeping towards full coverage, and anti-aliased edges match a
    // single copy of the shape.
    let mut many = String::from(r#"<svg width="20" height="20"><clipPath id="c">"#);
    for _ in 0..200 {
        many.push_str(r#"<rect x="2.25" y="3.5" width="10" height="10"/>"#);
    }
    many.push_str(
        r#"<rect x="15" width="3" height="20"/></clipPath><rect width="20" height="20" clip-path="url(#c)"/></svg>"#,
    );
    let pm = render(&many, 20, 20);
    assert_eq!(px(&pm, 5, 8)[3], 255);
    assert_eq!(px(&pm, 16, 1)[3], 255);
    assert_eq!(px(&pm, 13, 8)[3], 0);
    assert_eq!(px(&pm, 5, 1)[3], 0);
    // Edge pixels: one copy covers 0.75 (x) and 0.5 (y); 200 copies union
    // to full coverage, as a browser's union of identical geometry is the
    // geometry itself only up to anti-aliasing.
    let one = render(
        r#"<svg width="20" height="20"><clipPath id="c"><rect x="2.25" y="3.5" width="10" height="10"/></clipPath><rect width="20" height="20" clip-path="url(#c)"/></svg>"#,
        20,
        20,
    );
    assert!(px(&one, 2, 8)[3].abs_diff(191) <= 1);
    assert!(px(&one, 5, 3)[3].abs_diff(128) <= 1);
    assert!(px(&pm, 2, 8)[3] >= px(&one, 2, 8)[3]);
}

#[test]
fn untyped_data_uri_svg_image_is_sniffed() {
    let inner = "%3Csvg xmlns='http://www.w3.org/2000/svg' width='10' height='10'%3E%3Crect width='10' height='10'/%3E%3C/svg%3E";
    for uri in [format!("data:,{inner}"), format!("data:image/svg+xml,{inner}")] {
        let svg = format!(r#"<svg width="10" height="10"><image width="10" height="10" href="{uri}"/></svg>"#);
        assert_eq!(px(&render(&svg, 10, 10), 5, 5)[3], 255, "{uri}");
    }
    // Plain text is not an image.
    let svg = r#"<svg width="10" height="10"><image width="10" height="10" href="data:,hello%20svg"/></svg>"#;
    assert_eq!(alpha_sum(&render(svg, 10, 10)), 0.0);
}

#[test]
fn css_logical_and_nth_selectors() {
    // Ten 1px columns; style odd ones, skip the third via :not, and mark
    // the last <rect> of its type.
    let mut svg = String::from(
        r#"<svg width="10" height="1"><style>rect { fill: #000 } rect:nth-child(odd):not(:nth-child(3)) { fill: #f00 } rect:last-of-type { fill: #00f } :is(circle, rect)#r5 { fill: #0f0 }</style><circle r="0"/>"#,
    );
    for i in 0..10 {
        svg.push_str(&format!(r#"<rect id="r{i}" x="{i}" width="1" height="1"/>"#));
    }
    svg.push_str("</svg>");
    let pm = render(&svg, 10, 1);
    // rect i is child i + 3 (<style> and <circle> come first).
    let red = [255, 0, 0, 255];
    let black = [0, 0, 0, 255];
    assert_eq!(px(&pm, 0, 0), black); // child 3: excluded by :not
    assert_eq!(px(&pm, 1, 0), black); // child 4
    assert_eq!(px(&pm, 2, 0), red); // child 5
    assert_eq!(px(&pm, 4, 0), red); // child 7
    assert_eq!(px(&pm, 5, 0), [0, 255, 0, 255]); // #r5 (higher specificity)
    assert_eq!(px(&pm, 8, 0), red); // child 11
    assert_eq!(px(&pm, 9, 0), [0, 0, 255, 255]); // last rect
}

#[test]
fn media_prefers_color_scheme() {
    use svg_flat::{ColorScheme, ParseOptions, SvgDocument};
    let svg = r#"<svg width="4" height="4"><style>rect { fill: #000 } @media (prefers-color-scheme: dark) { rect { fill: #fff } }</style><rect width="4" height="4"/></svg>"#;
    let light = SvgDocument::parse(svg).unwrap().render_rgba(4, 4, Color::BLACK);
    assert_eq!(px(&light, 2, 2), [0, 0, 0, 255]);
    let opts = ParseOptions::default().color_scheme(ColorScheme::Dark);
    let dark = SvgDocument::parse_with_options(svg, &opts)
        .unwrap()
        .render_rgba(4, 4, Color::BLACK);
    assert_eq!(px(&dark, 2, 2), [255, 255, 255, 255]);
}

#[test]
fn gradient_color_interpolation_linear_rgb() {
    let draw = |ci: &str| {
        let svg = format!(
            r##"<svg width="101" height="1"><linearGradient id="g" gradientUnits="userSpaceOnUse" x2="101" {ci}><stop stop-color="#000"/><stop offset="1" stop-color="#fff"/></linearGradient><rect width="101" height="1" fill="url(#g)"/></svg>"##
        );
        px(&render(&svg, 101, 1), 50, 0)[0]
    };
    let srgb = draw("");
    assert!((125..=130).contains(&srgb), "{srgb}");
    // Halfway in linear light is sRGB 188.
    let lin = draw(r#"color-interpolation="linearRGB""#);
    assert!((185..=191).contains(&lin), "{lin}");
}

#[test]
fn lighting_filters() {
    let lit = |prim: &str| {
        let svg = format!(
            r#"<svg width="20" height="20"><filter id="f" x="0" y="0" width="1" height="1" color-interpolation-filters="sRGB">{prim}</filter><rect width="20" height="20" filter="url(#f)"/></svg>"#
        );
        px(&render(&svg, 20, 20), 10, 10)
    };
    // A flat surface lit from straight above: full diffuse light.
    assert_eq!(
        lit(r#"<feDiffuseLighting><feDistantLight elevation="90"/></feDiffuseLighting>"#),
        [255, 255, 255, 255]
    );
    // Grazing light on a flat surface: black, but opaque.
    assert_eq!(
        lit(r#"<feDiffuseLighting><feDistantLight elevation="0"/></feDiffuseLighting>"#),
        [0, 0, 0, 255]
    );
    // lighting-color and diffuseConstant scale the result.
    let c = lit(
        r#"<feDiffuseLighting lighting-color="red" diffuseConstant="0.5"><feDistantLight elevation="90"/></feDiffuseLighting>"#,
    );
    assert!(near(c, [128, 0, 0, 255], 1), "{c:?}");
    // Specular: alpha is the brightest channel.
    let s = lit(r#"<feSpecularLighting lighting-color="lime"><feDistantLight elevation="90"/></feSpecularLighting>"#);
    assert_eq!(s, [0, 255, 0, 255]);
    // A spot light pointing away lights nothing.
    let s = lit(
        r#"<feDiffuseLighting><feSpotLight x="10" y="10" z="10" pointsAtX="10" pointsAtY="10" pointsAtZ="20"/></feDiffuseLighting>"#,
    );
    assert_eq!(s, [0, 0, 0, 255]);
    // No light source: transparent.
    assert_eq!(lit(r#"<feDiffuseLighting/>"#)[3], 0);
}

#[test]
fn flood_current_color_comes_from_the_filter() {
    let svg = r#"<svg width="4" height="4"><filter id="f" color="lime"><feFlood flood-color="currentColor"/></filter><rect width="4" height="4" color="red" filter="url(#f)"/></svg>"#;
    assert_eq!(px(&render(svg, 4, 4), 2, 2), [0, 255, 0, 255]);
}

#[test]
fn fe_image_renders_elements_and_embedded_images() {
    // An element, placed at the subregion origin.
    let svg = r##"<svg width="20" height="20"><defs><rect id="r" width="5" height="5" fill="lime"/></defs><filter id="f" x="0" y="0" width="20" height="20" filterUnits="userSpaceOnUse"><feImage href="#r" x="10" y="10"/></filter><rect width="20" height="20" filter="url(#f)"/></svg>"##;
    let pm = render(svg, 20, 20);
    assert_eq!(px(&pm, 12, 12), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 2, 2)[3], 0);
    // An embedded SVG image fitted into the subregion.
    let img = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='4' height='4'%3E%3Crect width='4' height='4' fill='blue'/%3E%3C/svg%3E";
    let svg = format!(
        r#"<svg width="20" height="20"><filter id="f" x="0" y="0" width="20" height="20" filterUnits="userSpaceOnUse"><feImage href="{img}" preserveAspectRatio="none"/></filter><rect width="20" height="20" filter="url(#f)"/></svg>"#
    );
    let pm = render(&svg, 20, 20);
    assert_eq!(px(&pm, 3, 17), [0, 0, 255, 255]);
    // A self-referencing feImage is a cycle.
    let svg = r##"<svg><filter id="f"><feImage href="#r"/></filter><rect id="r" width="5" height="5" filter="url(#f)"/></svg>"##;
    assert!(SvgDocument::parse(svg).is_err());
}

#[test]
fn opacity_applies_after_filters_and_once_with_blending() {
    // feFlood ignores its source: element opacity must still apply after it.
    let svg = r#"<svg width="4" height="4"><filter id="f" x="0" y="0" width="1" height="1"><feFlood flood-color="lime"/></filter><rect width="4" height="4" opacity="0.5" filter="url(#f)"/></svg>"#;
    let a = px(&render(svg, 4, 4), 2, 2)[3];
    assert!((126..=129).contains(&a), "{a}");
    // A blended shape is one group: opacity is applied once, not twice.
    let svg = r#"<svg width="4" height="4"><rect width="4" height="4" opacity="0.5" mix-blend-mode="multiply"/></svg>"#;
    let svg = svg.replace(r#"mix-blend-mode="multiply""#, r#"style="mix-blend-mode: multiply""#);
    let a = px(&render(&svg, 4, 4), 2, 2)[3];
    assert!((126..=129).contains(&a), "{a}");
}

#[test]
fn unknown_filter_input_falls_back_to_the_default() {
    let svg = r#"<svg width="4" height="4"><filter id="f" x="0" y="0" width="1" height="1"><feOffset in="nope"/></filter><rect width="4" height="4" fill="red" filter="url(#f)"/></svg>"#;
    assert_eq!(px(&render(svg, 4, 4), 2, 2), [255, 0, 0, 255]);
}

#[test]
fn color_matrix_saturate_is_clamped() {
    let draw = |v: &str| {
        let svg = format!(
            r#"<svg width="4" height="4"><filter id="f" color-interpolation-filters="sRGB"><feColorMatrix type="saturate" values="{v}"/></filter><rect width="4" height="4" fill="rgb(200,100,50)" filter="url(#f)"/></svg>"#
        );
        px(&render(&svg, 4, 4), 2, 2)
    };
    assert!(near(draw("99999"), [200, 100, 50, 255], 1), "{:?}", draw("99999"));
    assert_eq!(draw("-5"), draw("0"));
}

#[test]
fn composite_lighter_adds() {
    let svg = r#"<svg width="4" height="4"><filter id="f" x="0" y="0" width="1" height="1" color-interpolation-filters="sRGB"><feFlood flood-color="rgb(0,128,0)"/><feComposite operator="lighter" in2="SourceGraphic"/></filter><rect width="4" height="4" fill="red" filter="url(#f)"/></svg>"#;
    assert!(near(px(&render(svg, 4, 4), 2, 2), [255, 128, 0, 255], 1));
}

#[test]
fn convolve_matrix_errors_are_transparent() {
    for attrs in [
        r#"divisor="0""#,
        r#"targetX="-1""#,
        r#"targetY="3""#,
        r#"targetX="1.5""#,
    ] {
        let svg = format!(
            r#"<svg width="4" height="4"><filter id="f" x="0" y="0" width="1" height="1"><feConvolveMatrix kernelMatrix="0 0 0 0 1 0 0 0 0" {attrs}/></filter><rect width="4" height="4" filter="url(#f)"/></svg>"#
        );
        assert_eq!(px(&render(&svg, 4, 4), 2, 2)[3], 0, "{attrs}");
    }
}

#[test]
fn convolve_matrix_overflowing_kernel_sum_divides_by_one() {
    // The kernel sum overflows to +inf, so the default divisor falls back to
    // 1 (as for a zero sum) and the huge weighted sums saturate: red stays
    // opaque red. This once panicked on a NaN clamp bound.
    let svg = r#"<svg width="4" height="4"><filter id="f" x="0" y="0" width="1" height="1" color-interpolation-filters="sRGB"><feConvolveMatrix order="2" kernelMatrix="3e38 3e38 0 0"/></filter><rect width="4" height="4" fill="red" filter="url(#f)"/></svg>"#;
    assert_eq!(px(&render(svg, 4, 4), 2, 2), [255, 0, 0, 255]);
}

#[test]
fn zero_morphology_radius_passes_the_input_through() {
    for r in ["0", "-1", ""] {
        let svg = format!(
            r#"<svg width="4" height="4"><filter id="f" x="0" y="0" width="1" height="1"><feMorphology radius="{r}"/></filter><rect width="4" height="4" fill="red" filter="url(#f)"/></svg>"#
        );
        assert_eq!(px(&render(&svg, 4, 4), 2, 2), [255, 0, 0, 255], "{r:?}");
    }
}

#[test]
fn filters_see_content_beyond_the_canvas() {
    // A rect entirely left of the canvas, shifted in by `feOffset`: the
    // first 5 columns are covered exactly.
    let filter = r#"<filter id="f" filterUnits="userSpaceOnUse" x="-20" y="-20" width="50" height="50">"#;
    let pm = render(
        &format!(
            r#"<svg {SVG} width="10" height="10">{filter}<feOffset dx="5"/></filter><rect x="-10" width="10" height="10" fill="blue" filter="url(#f)"/></svg>"#
        ),
        10,
        10,
    );
    for y in [0, 5, 9] {
        assert_eq!(px(&pm, 0, y), [0, 0, 255, 255]);
        assert_eq!(px(&pm, 4, y), [0, 0, 255, 255]);
        assert_eq!(px(&pm, 5, y), [0, 0, 0, 0]);
    }
    assert!((alpha_sum(&pm) - 50.0).abs() < 1e-3);

    // The same past the bottom-right corner, shifted up and left.
    let pm = render(
        &format!(
            r#"<svg {SVG} width="10" height="10">{filter}<feOffset dx="-4" dy="-3"/></filter><rect x="10" y="10" width="10" height="10" fill="blue" filter="url(#f)"/></svg>"#
        ),
        10,
        10,
    );
    assert_eq!(px(&pm, 6, 7), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 9, 9), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 5, 9), [0, 0, 0, 0]);
    assert_eq!(px(&pm, 9, 6), [0, 0, 0, 0]);
    assert!((alpha_sum(&pm) - 12.0).abs() < 1e-3);

    // The filtered element's clip still applies to the result.
    let pm = render(
        &format!(
            r#"<svg {SVG} width="10" height="10">{filter}<feOffset dx="5"/></filter><clipPath id="c"><rect x="3" width="10" height="10"/></clipPath><g clip-path="url(#c)"><rect x="-10" width="10" height="10" fill="blue" filter="url(#f)"/></g></svg>"#
        ),
        10,
        10,
    );
    assert_eq!(px(&pm, 2, 5), [0, 0, 0, 0]);
    assert_eq!(px(&pm, 3, 5), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 5, 5), [0, 0, 0, 0]);
    assert!((alpha_sum(&pm) - 20.0).abs() < 1e-3);
}

#[test]
fn blur_at_the_canvas_edge_includes_offscreen_content() {
    // A half-plane x < 10 that extends far past the left edge, blurred
    // with σ = 2: at the canvas edge (9.5 px inside the content) a Gaussian
    // gives Φ(4.75) ≈ 1, and the edge column itself gives 1/2. Clipping the
    // content at the canvas would have made the left edge fade instead.
    let pm = render(
        &format!(
            r#"<svg {SVG} width="20" height="20"><filter id="f" filterUnits="userSpaceOnUse" x="-40" y="-40" width="100" height="100"><feGaussianBlur stdDeviation="2"/></filter><rect x="-40" y="-40" width="50" height="100" fill="blue" filter="url(#f)"/></svg>"#
        ),
        20,
        20,
    );
    for y in [0, 10, 19] {
        assert!(px(&pm, 0, y)[3] >= 253, "{:?}", px(&pm, 0, y));
        assert!(px(&pm, 2, y)[3] >= 250, "{:?}", px(&pm, 2, y));
        // Symmetry about the edge at x = 10: α(9 − k) + α(10 + k) ≈ 1.
        for k in 0..6 {
            let s = u32::from(px(&pm, 9 - k, y)[3]) + u32::from(px(&pm, 10 + k, y)[3]);
            assert!(s.abs_diff(255) <= 3, "k={k}: {s}");
        }
    }
}

/// A cluster-aware fake shaper: combining marks (U+0300..U+036F) and ZWJ
/// sequences join the previous character's cluster; every cluster is a
/// `size/2` wide box with advance `size/2`.
struct ClusterOutliner;

fn fake_clusters(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut prev = None;
    for (i, ch) in text.char_indices() {
        let joins = matches!(ch, '\u{300}'..='\u{36f}' | '\u{200d}') || prev == Some('\u{200d}');
        if !joins {
            out.push(i);
        }
        prev = Some(ch);
    }
    out
}

impl GlyphOutliner for ClusterOutliner {
    fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
        let w = req.font_size / 2.0;
        let mut path = Path::new();
        let starts = fake_clusters(req.text);
        for (i, &s) in starts.iter().enumerate() {
            if !req.text[s..].starts_with([' ', '\u{a0}']) {
                path.extend(&Path::rect(
                    i as f32 * w,
                    -req.font_size,
                    w * 0.8,
                    req.font_size,
                    0.0,
                    0.0,
                ));
            }
        }
        Some(TextOutline::new(path, w * starts.len() as f32))
    }

    fn grapheme_boundaries(&self, text: &str) -> Vec<usize> {
        fake_clusters(text)
    }
}

fn cluster_opts() -> RenderOptions<'static> {
    RenderOptions::default().glyph_outliner(Some(&ClusterOutliner))
}

#[test]
fn text_positions_apply_per_cluster() {
    // "e + combining acute" is one cluster: the x value of the mark is
    // consumed but ignored (SVG 2), so "b" takes the third value. A ZWJ
    // emoji sequence is 5 UTF-16 code units and one cluster.
    let doc = SvgDocument::parse(&format!(
        "<svg {SVG} width=\"100\" height=\"40\">\
           <text x=\"10 30 50\" y=\"15\" font-size=\"10\" fill=\"red\">e\u{301}b</text>\
           <text x=\"0 10 20 30 40 60\" y=\"35\" font-size=\"10\" fill=\"blue\">\u{1f469}\u{200d}\u{1f4bb}c</text>\
         </svg>"
    ))
    .unwrap();
    let pm = doc
        .render_rgba_with_options(100, 40, Color::BLACK, &cluster_opts())
        .unwrap();
    assert_eq!(px(&pm, 11, 10), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 31, 10)[3], 0, "the mark is not moved to x=30");
    assert_eq!(px(&pm, 51, 10), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 1, 30), [0, 0, 255, 255]);
    for x in [11, 21, 31, 41] {
        assert_eq!(px(&pm, x, 30)[3], 0, "no glyph at {x}");
    }
    assert_eq!(px(&pm, 61, 30), [0, 0, 255, 255]);
}

#[test]
fn text_spacing_counts_clusters_and_word_separators() {
    let doc = SvgDocument::parse(&format!(
        "<svg {SVG} width=\"100\" height=\"40\">\
           <text x=\"10\" y=\"15\" font-size=\"10\" letter-spacing=\"3\" fill=\"red\">e\u{301}e\u{301}b</text>\
           <text x=\"10\" y=\"35\" font-size=\"10\" word-spacing=\"20\" fill=\"blue\">a\u{a0}b\u{1361}c</text>\
         </svg>"
    ))
    .unwrap();
    let pm = doc
        .render_rgba_with_options(100, 40, Color::BLACK, &cluster_opts())
        .unwrap();
    // Clusters at 10, 18, 26 (advance 5 + spacing 3), not 10, 16, …
    assert_eq!(px(&pm, 19, 10), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 27, 10), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 25, 10)[3], 0);
    // a at 10; NBSP at 15 advances 5 + 20; b at 40; U+1361 at 45; c at 70.
    assert_eq!(px(&pm, 41, 30), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 71, 30), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 21, 30)[3], 0);
    assert_eq!(px(&pm, 66, 30)[3], 0);
}

/// A fake bidi algorithm: Hebrew letters are strong right-to-left,
/// everything else strong left-to-right; RLO / LRO force a direction up
/// to the next PDF. Shapes like `ClusterOutliner`.
struct BidiOutliner;

impl GlyphOutliner for BidiOutliner {
    fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
        let is_hebrew = req.text.chars().any(|c| ('\u{5d0}'..='\u{5ea}').contains(&c));
        // Runs are split by level, so Hebrew always arrives as an RTL run.
        assert!(req.rtl || !is_hebrew, "{:?}", req.text);
        ClusterOutliner.outline(req)
    }

    fn bidi_levels(&self, text: &str, rtl: bool) -> Vec<u8> {
        let base = u8::from(rtl);
        let mut forced: Vec<bool> = Vec::new();
        text.chars()
            .map(|c| match c {
                '\u{202e}' | '\u{202d}' => {
                    forced.push(c == '\u{202e}');
                    base
                }
                '\u{202c}' => {
                    forced.pop();
                    base
                }
                _ => {
                    let want_rtl = forced.last().copied().unwrap_or(('\u{5d0}'..='\u{5ea}').contains(&c));
                    if want_rtl == (base % 2 == 1) { base } else { base + 1 }
                }
            })
            .collect()
    }
}

#[test]
fn text_bidi_reorders_runs() {
    let doc = SvgDocument::parse(&format!(
        "<svg {SVG} width=\"100\" height=\"60\" font-size=\"10\">\
           <text x=\"10\" y=\"15\"><tspan fill=\"red\">a</tspan><tspan fill=\"blue\">\u{5d0}</tspan><tspan fill=\"lime\">\u{5d1}</tspan></text>\
           <text x=\"90\" y=\"35\" direction=\"rtl\"><tspan fill=\"red\">\u{5d0}\u{5d1}</tspan><tspan fill=\"blue\">ab</tspan></text>\
           <text x=\"30\" y=\"55\" direction=\"rtl\" text-anchor=\"end\">a<tspan fill=\"blue\" unicode-bidi=\"bidi-override\" direction=\"rtl\">b<tspan fill=\"red\">c</tspan></tspan></text>\
         </svg>"
    ))
    .unwrap();
    let opts = RenderOptions::default().glyph_outliner(Some(&BidiOutliner));
    let pm = doc.render_rgba_with_options(100, 60, Color::BLACK, &opts).unwrap();
    // "a" then the Hebrew run reversed: a, bet (lime), alef (blue).
    assert_eq!(px(&pm, 11, 10), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 16, 10), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 21, 10), [0, 0, 255, 255]);
    // Right-to-left paragraph anchored at its start (the right end, 90):
    // the Latin run sits left of the Hebrew run.
    assert_eq!(px(&pm, 71, 30), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 81, 30), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 86, 30)[3], 255);
    assert_eq!(px(&pm, 91, 30)[3], 0);
    // The override reverses "bc"; text-anchor end in rtl is the left end
    // (30): c (red), b (blue), then "a" (black) at the right.
    assert_eq!(px(&pm, 31, 50), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 36, 50), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 41, 50), [0, 0, 0, 255]);
    assert_eq!(px(&pm, 29, 50)[3], 0);
}

#[test]
fn text_baseline_shift() {
    let doc = SvgDocument::parse(&format!(
        r#"<svg {SVG} width="100" height="60" font-size="10">
          <text x="10" y="30">a<tspan baseline-shift="super">b<tspan baseline-shift="-5">c</tspan></tspan><tspan baseline-shift="sub">d</tspan><tspan baseline-shift="100%">e</tspan></text>
        </svg>"#
    ))
    .unwrap();
    let pm = doc
        .render_rgba_with_options(100, 60, Color::BLACK, &box_opts())
        .unwrap();
    // a: rows 20..30. b: up 4 (0.4em): 16..26. c: b's shift then down 5:
    // 21..31. d: down 2: 22..32. e: up 10: 10..20.
    let column = |x: u32| (0..60u32).filter(|&y| px(&pm, x, y)[3] == 255).collect::<Vec<_>>();
    assert_eq!(column(11), (20..30).collect::<Vec<_>>());
    assert_eq!(column(16), (16..26).collect::<Vec<_>>());
    assert_eq!(column(21), (21..31).collect::<Vec<_>>());
    assert_eq!(column(26), (22..32).collect::<Vec<_>>());
    assert_eq!(column(31), (10..20).collect::<Vec<_>>());
}

/// Vertical requests: each cluster is a box centred on x = 0, `0.8 * size`
/// wide (`0.6 * size` when upright is forced) and `0.8 * size` tall, with a
/// vertical advance of `size`. Horizontal requests shape like
/// `ClusterOutliner`.
struct VerticalOutliner;

impl GlyphOutliner for VerticalOutliner {
    fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
        let fs = req.font_size;
        let half = match req.orientation {
            TextOrientation::Horizontal => return ClusterOutliner.outline(req),
            TextOrientation::Upright => 0.3 * fs,
            _ => 0.4 * fs,
        };
        let n = fake_clusters(req.text).len();
        let mut path = Path::new();
        for i in 0..n {
            path.extend(&Path::rect(-half, i as f32 * fs, 2.0 * half, 0.8 * fs, 0.0, 0.0));
        }
        Some(TextOutline::new(path, fs * n as f32))
    }

    fn grapheme_boundaries(&self, text: &str) -> Vec<usize> {
        fake_clusters(text)
    }
}

#[test]
fn text_vertical_writing_modes() {
    let doc = SvgDocument::parse(&format!(
        r#"<svg {SVG} width="100" height="100" font-size="10">
          <text x="50" y="10" writing-mode="tb" fill="red">ab<tspan baseline-shift="super" fill="blue">c</tspan></text>
          <text x="80" y="60" writing-mode="vertical-rl" text-anchor="middle" letter-spacing="2" glyph-orientation-vertical="0" fill="lime">ab</text>
          <text x="20" y="10" style="writing-mode: vertical-lr; text-orientation: sideways">ab</text>
        </svg>"#
    ))
    .unwrap();
    let opts = RenderOptions::default().glyph_outliner(Some(&VerticalOutliner));
    let pm = doc.render_rgba_with_options(100, 100, Color::BLACK, &opts).unwrap();
    let column = |x: u32| (0..100u32).filter(|&y| px(&pm, x, y)[3] == 255).collect::<Vec<_>>();
    let row = |y: u32| (0..100u32).filter(|&x| px(&pm, x, y)[3] == 255).collect::<Vec<_>>();
    // Mixed: boxes 46..54 wide, at y 10..18 and 20..28; "c" moves 4
    // right (super = 0.4em toward the over side) at y 30..38.
    assert_eq!(px(&pm, 47, 12), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 47, 22), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 47, 19)[3], 0);
    assert_eq!(
        row(32).into_iter().filter(|x| (40..60).contains(x)).collect::<Vec<_>>(),
        (50..58).collect::<Vec<_>>()
    );
    assert_eq!(px(&pm, 51, 32), [0, 0, 255, 255]);
    // Upright: 6 wide, advance 10 + 2; text-anchor middle along y around
    // 60: the chunk is 24 tall, so it starts at 48.
    assert_eq!(
        row(50).into_iter().filter(|x| *x > 70).collect::<Vec<_>>(),
        (77..83).collect::<Vec<_>>()
    );
    assert_eq!(
        column(80).into_iter().filter(|y| *y > 40).collect::<Vec<_>>(),
        [48..56, 60..68].into_iter().flatten().collect::<Vec<_>>()
    );
    // Sideways: the horizontal run turns clockwise around the pen (20, 10)
    // and moves 3.5 left: x 16.5..26.5, y 10..14 and 15..19.
    assert_eq!(px(&pm, 21, 12)[3], 255);
    assert_eq!(px(&pm, 21, 17)[3], 255);
    assert_eq!(px(&pm, 21, 14)[3], 0);
    assert_eq!(px(&pm, 15, 12)[3], 0);
    assert_eq!(px(&pm, 27, 12)[3], 0);
}

#[test]
fn text_decorations_are_geometry() {
    // font-size 16: lines are 1 thick, centred 2 below (underline), 5
    // above (line-through) and 14 above (overline) the baseline. Glyph
    // boxes are 6.4 wide on an 8 advance, rows 14..29 for y = 29.5.
    let doc = SvgDocument::parse(&format!(
        r#"<svg {SVG} width="60" height="80" font-size="16">
          <text x="10" y="29.5" fill="red" text-decoration="underline">ab<tspan fill="blue" text-decoration="line-through"><tspan fill="lime">c</tspan></tspan></text>
          <text x="10" y="69.5" fill="blue" text-decoration="overline">ab</text>
        </svg>"#
    ))
    .unwrap();
    let pm = doc.render_rgba_with_options(60, 80, Color::BLACK, &box_opts()).unwrap();
    // The underline (the text's red) runs under all three glyphs.
    for x in [10, 17, 30, 33] {
        assert_eq!(px(&pm, x, 31), [255, 0, 0, 255], "underline at {x}");
    }
    assert_eq!(px(&pm, 34, 31)[3], 0);
    assert_eq!(px(&pm, 12, 30)[3], 0);
    // The line-through is drawn over the lime glyph in the tspan's blue.
    assert_eq!(px(&pm, 28, 24), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 28, 20), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 20, 24), [255, 0, 0, 255], "only over its own text");
    // The overline sits under the glyphs: visible in the gap between them.
    assert_eq!(px(&pm, 17, 55), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 17, 50)[3], 0);
}

#[test]
fn single_child_group_opacity_folds_into_the_child() {
    use svg_flat::{Paint, SceneCommand};
    let layers = |scene: &svg_flat::VectorScene| {
        scene
            .commands()
            .iter()
            .filter(|c| matches!(c, SceneCommand::PushLayer(_)))
            .count()
    };
    let one = SvgDocument::parse(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">
        <linearGradient id="g"><stop stop-color="#00f"/></linearGradient>
        <g opacity="0.5"><rect width="4" height="2" fill="#f00"/></g>
        <g opacity="0.5"><rect y="2" width="4" height="2" fill="url(#g)"/></g></svg>"##,
    )
    .unwrap();
    let scene = one.flatten(4, 4, Color::BLACK);
    assert_eq!(layers(&scene), 0, "{:?}", scene.commands());
    // Red at half alpha (rounded once) and blue through the gradient opacity.
    assert_eq!(scene.render().pixel(1, 0), Some(Color::rgba(255, 0, 0, 128)));
    assert_eq!(scene.render().pixel(1, 3), Some(Color::rgba(0, 0, 255, 128)));
    assert!(scene.commands().iter().any(|c| matches!(
        c,
        SceneCommand::Fill(f) if matches!(&f.paint, Paint::LinearGradient(g) if g.opacity == 0.5)
    )));
    // Nested groups fold an opaque color once; the outer group keeps its
    // 16-bit layer, so deep chains never stall on 8-bit rounding.
    let nested = SvgDocument::parse(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">
        <g opacity="0.5"><g opacity="0.5"><rect width="4" height="4"/></g></g></svg>"#,
    )
    .unwrap();
    let scene = nested.flatten(4, 4, Color::BLACK);
    assert_eq!(layers(&scene), 1);
    assert_eq!(scene.render().pixel(1, 1).map(|c| c.a), Some(64));
    // Two overlapping children must stay a group: folding would double-blend.
    let two = SvgDocument::parse(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">
        <g opacity="0.5"><rect width="4" height="4"/><rect width="4" height="4"/></g></svg>"#,
    )
    .unwrap();
    let scene = two.flatten(4, 4, Color::BLACK);
    assert_eq!(layers(&scene), 1);
    assert_eq!(scene.render().pixel(1, 1).map(|c| c.a), Some(128));
}

#[test]
fn context_fill_and_stroke() {
    // `<use>` is the context element: its fill and stroke (even through a
    // nested `<use>` that forwards them) reach the referenced shape.
    let pm = render(
        &format!(
            r##"<svg {SVG} xmlns:xlink="http://www.w3.org/1999/xlink" width="20" height="10">
            <defs><rect id="r" width="10" height="10" fill="context-stroke" stroke="context-fill"/>
            <use id="u" href="#r" fill="context-fill" stroke="context-stroke"/></defs>
            <use href="#u" fill="blue" stroke="lime" stroke-width="0"/>
            <rect x="10" width="10" height="10" fill="context-fill"/></svg>"##
        ),
        20,
        10,
    );
    assert_eq!(px(&pm, 5, 5), [0, 255, 0, 255]);
    // Without a context element the paint is `none`.
    assert_eq!(px(&pm, 15, 5), [0, 0, 0, 0]);
}

#[test]
fn context_gradient_uses_context_element_space() {
    // The gradient is resolved against the `<use>` bounding box (0..20), not
    // the 10-unit rect it is drawn on: the left half is red to purple only.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="10">
            <linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient>
            <defs><g id="p"><rect width="10" height="10" fill="context-fill"/>
            <rect x="10" width="10" height="10" fill="none"/></g></defs>
            <use href="#p" fill="url(#g)"/></svg>"##
        ),
        20,
        10,
    );
    let [r, _, b, a] = px(&pm, 9, 5);
    assert_eq!(a, 255);
    assert!(r > b, "left half stays red-ish, got r={r} b={b}");
    assert_eq!(px(&pm, 15, 5), [0, 0, 0, 0]);
}

#[test]
fn context_fill_on_marker() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="10" height="10">
            <marker id="m" markerWidth="4" markerHeight="4" refX="2" refY="2" markerUnits="userSpaceOnUse">
            <rect width="4" height="4" fill="context-stroke"/></marker>
            <path d="M 5 5 h 0.001" stroke="lime" stroke-width="0.001" marker-start="url(#m)"/></svg>"##
        ),
        10,
        10,
    );
    assert_eq!(px(&pm, 4, 4), [0, 255, 0, 255]);
}

#[test]
fn stop_color_inherit_and_current_color_follow_the_gradient_tree() {
    // `currentColor` takes the color of the gradient's ancestors, not the
    // referencing element's; `inherit` takes the parent's (non-inherited)
    // stop-color only.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="30" height="10">
            <g color="lime"><linearGradient id="a"><stop stop-color="currentColor"/></linearGradient></g>
            <linearGradient id="b" stop-color="blue"><stop stop-color="inherit"/></linearGradient>
            <g stop-color="blue"><linearGradient id="c"><stop stop-color="inherit"/></linearGradient></g>
            <rect width="10" height="10" fill="url(#a)" color="red"/>
            <rect x="10" width="10" height="10" fill="url(#b)"/>
            <rect x="20" width="10" height="10" fill="url(#c)"/></svg>"##
        ),
        30,
        10,
    );
    assert_eq!(px(&pm, 5, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 15, 5), [0, 0, 255, 255]);
    assert_eq!(px(&pm, 25, 5), [0, 0, 0, 255]);
}

#[test]
fn gradient_href_skips_invalid_and_foreign_attributes() {
    // Invalid values and `none` fall back to the referenced gradient; a
    // radial gradient's `y2`-like attributes never reach a linear one.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="10">
            <linearGradient id="base" x2="0" y2="1" gradientTransform="translate(0 0)">
            <stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient>
            <linearGradient id="a" href="#base" x2="invalid" y2="nope" gradientTransform="none"/>
            <radialGradient id="r" x2="0" y2="1"/>
            <linearGradient id="b" href="#r"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient>
            <rect width="10" height="10" fill="url(#a)"/>
            <rect x="10" width="10" height="10" fill="url(#b)"/></svg>"##
        ),
        20,
        10,
    );
    // Vertical: the top row is red, the bottom row blue, at any x.
    let (top, bottom) = (px(&pm, 5, 0), px(&pm, 5, 9));
    assert!(top[0] > 200 && bottom[2] > 200, "{top:?} {bottom:?}");
    // Horizontal (default x2 = 100%): the left column is red.
    let (left, right) = (px(&pm, 10, 5), px(&pm, 19, 5));
    assert!(left[0] > 200 && right[2] > 200, "{left:?} {right:?}");
}

#[test]
fn radial_gradient_svg2_focal_radius_and_cone() {
    let stops = r##"<stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/>"##;
    let pm = render(
        &format!(
            r##"<svg {SVG} width="40" height="10">
            <radialGradient id="eq" fr="0.5">{stops}</radialGradient>
            <radialGradient id="neg" r="-1">{stops}</radialGradient>
            <radialGradient id="cone" gradientUnits="userSpaceOnUse" cx="25" cy="5" r="2" fx="35" fy="5">{stops}</radialGradient>
            <rect width="10" height="10" fill="url(#eq)"/>
            <rect x="10" width="10" height="10" fill="url(#neg)"/>
            <rect x="20" width="20" height="10" fill="url(#cone)"/></svg>"##
        ),
        40,
        10,
    );
    // fr = r: inside the circle is before the start, the corners past the end.
    assert_eq!(px(&pm, 5, 5), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 0, 0), [0, 0, 255, 255]);
    // A negative r draws as r = 0: the last stop.
    assert_eq!(px(&pm, 15, 5), [0, 0, 255, 255]);
    // A focal point outside the end circle makes a cone: off it, nothing.
    assert_eq!(px(&pm, 30, 0), [0, 0, 0, 0]);
    assert_eq!(px(&pm, 21, 5)[3], 255);
}

#[test]
fn invalid_filter_url_is_skipped_inside_a_list() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="10">
            <rect width="10" height="10" fill="red" filter="url(#missing) opacity(0.5)"/>
            <rect x="10" width="10" height="10" fill="red" filter="url(#missing)"/></svg>"##
        ),
        20,
        10,
    );
    assert!(near(px(&pm, 5, 5), [255, 0, 0, 128], 2), "{:?}", px(&pm, 5, 5));
    // A lone invalid reference still disables rendering.
    assert_eq!(px(&pm, 15, 5), [0, 0, 0, 0]);
}

#[test]
fn unusable_paint_server_falls_back() {
    // No stops, or objectBoundingBox units on a zero-height line: the
    // fallback color is used.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="10">
            <linearGradient id="empty"/>
            <linearGradient id="g"><stop stop-color="red"/></linearGradient>
            <rect width="10" height="10" fill="url(#empty) lime"/>
            <path d="M 10 5 H 20" stroke="url(#g) blue" stroke-width="4"/></svg>"##
        ),
        20,
        10,
    );
    assert_eq!(px(&pm, 5, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 15, 5), [0, 0, 255, 255]);
}

#[test]
fn number_pair_with_too_many_values_is_invalid() {
    // stdDeviation="2 2 2" is invalid: the default (0) disables the blur
    // and the input passes through with crisp edges.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="20">
            <filter id="f"><feGaussianBlur stdDeviation="2 2 2"/></filter>
            <rect x="5" y="5" width="10" height="10" fill="red" filter="url(#f)"/></svg>"##
        ),
        20,
        20,
    );
    assert_eq!(px(&pm, 5, 10), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 4, 10), [0, 0, 0, 0]);
}

#[test]
fn primitive_subregion_defaults_to_its_inputs() {
    // The offset result keeps the flood's 4x4 subregion: shifted by 4 it
    // leaves that subregion entirely, so nothing is drawn.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="20">
            <filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="20" height="20">
            <feFlood flood-color="red" x="2" y="2" width="4" height="4"/><feOffset dx="4"/></filter>
            <filter id="g" filterUnits="userSpaceOnUse" x="0" y="0" width="20" height="20">
            <feFlood flood-color="red" x="2" y="12" width="4" height="4" result="a"/><feOffset in="SourceGraphic" dx="4"/></filter>
            <rect width="20" height="10" filter="url(#f)"/>
            <rect y="10" width="2" height="10" fill="lime" filter="url(#g)"/></svg>"##
        ),
        20,
        20,
    );
    assert_eq!(pm.data().chunks(4).take(200).filter(|p| p[3] != 0).count(), 0);
    // A standard input keeps the filter region as the default.
    assert_eq!(px(&pm, 5, 15), [0, 255, 0, 255]);
}

#[test]
fn style_type_is_case_insensitive() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="2" height="1"><style type="TEXT/CSS">.a {{ fill: lime }}</style>
            <style type="text/x-other">.b {{ fill: lime }}</style>
            <rect class="a" width="1" height="1" fill="red"/><rect class="b" x="1" width="1" height="1" fill="red"/></svg>"##
        ),
        2,
        1,
    );
    assert_eq!(px(&pm, 0, 0), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 1, 0), [255, 0, 0, 255]);
}

#[test]
fn switch_chooses_a_display_none_child() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="1" height="1"><switch>
            <rect width="1" height="1" fill="red" display="none"/>
            <rect width="1" height="1" fill="red"/></switch></svg>"##
        ),
        1,
        1,
    );
    assert_eq!(px(&pm, 0, 0), [0, 0, 0, 0]);
}

#[test]
fn conditional_attributes_on_the_root() {
    let svg = |cond: &str| format!(r##"<svg {SVG} width="1" height="1" {cond}><rect width="1" height="1"/></svg>"##);
    assert_eq!(px(&render(&svg(r#"requiredExtensions="x""#), 1, 1), 0, 0)[3], 0);
    assert_eq!(px(&render(&svg(""), 1, 1), 0, 0)[3], 255);
}

#[test]
fn symbol_x_and_y_position_its_viewport() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="10" height="10"><symbol id="s" x="4" y="4" width="2" height="2" overflow="hidden">
            <rect width="10" height="10" fill="lime"/></symbol><use href="#s" x="1"/></svg>"##
        ),
        10,
        10,
    );
    assert_eq!(px(&pm, 5, 4), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 6, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 4, 4)[3], 0);
    assert_eq!(px(&pm, 7, 5)[3], 0);
}

#[test]
fn image_bounding_box_is_its_viewport() {
    // An objectBoundingBox clip keeps the left half of the image viewport.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="10" height="10">
            <clipPath id="c" clipPathUnits="objectBoundingBox"><rect width="0.5" height="1"/></clipPath>
            <image width="10" height="10" clip-path="url(#c)" href="data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSIxMCIgaGVpZ2h0PSIxMCI+PHJlY3Qgd2lkdGg9IjEwIiBoZWlnaHQ9IjEwIiBmaWxsPSIjMGYwIi8+PC9zdmc+"/></svg>"##
        ),
        10,
        10,
    );
    assert_eq!(px(&pm, 2, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 7, 5)[3], 0);
}

#[test]
fn pattern_href_skips_invalid_attributes() {
    // The invalid patternTransform and width fall back to the referenced
    // pattern's: the 2-unit tile is shifted by 1, so x = 0 is red.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="4" height="1">
            <pattern id="base" patternUnits="userSpaceOnUse" width="2" height="1" patternTransform="translate(1 0)">
            <rect width="1" height="1" fill="lime"/><rect x="1" width="1" height="1" fill="red"/></pattern>
            <pattern id="p" href="#base" width="bogus" patternTransform="nonsense(1)"/>
            <rect width="4" height="1" fill="url(#p)"/></svg>"##
        ),
        4,
        1,
    );
    assert_eq!(px(&pm, 0, 0), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 1, 0), [0, 255, 0, 255]);
}

#[test]
fn gradient_inherits_color_interpolation_from_ancestors() {
    // linearRGB on <defs>: the red-to-lime midpoint is lighter than the
    // sRGB one (128).
    let pm = render(
        &format!(
            r##"<svg {SVG} width="11" height="1"><defs color-interpolation="linearRGB">
            <linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="lime"/></linearGradient></defs>
            <rect width="11" height="1" fill="url(#g)"/></svg>"##
        ),
        11,
        1,
    );
    let [r, g, _, _] = px(&pm, 5, 0);
    assert!(r > 170 && g > 170, "r={r} g={g}");
}

#[test]
fn flood_color_inherit_takes_the_filter_value() {
    let pm = render(
        &format!(
            r##"<svg {SVG} width="1" height="1">
            <filter id="f" flood-color="lime" flood-opacity="0.5"><feFlood flood-color="inherit" flood-opacity="inherit"/></filter>
            <rect width="1" height="1" fill="red" filter="url(#f)"/></svg>"##
        ),
        1,
        1,
    );
    assert!(near(px(&pm, 0, 0), [0, 255, 0, 128], 2), "{:?}", px(&pm, 0, 0));
}

#[test]
fn clip_rule_is_inherited_from_the_clip_path_ancestors() {
    // Two nested squares with the same winding: evenodd (from the <g>
    // around the clipPath) leaves a hole in the middle.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="10" height="10"><g clip-rule="evenodd"><clipPath id="c">
            <path d="M 0 0 H 10 V 10 H 0 Z M 3 3 H 7 V 7 H 3 Z"/></clipPath></g>
            <rect width="10" height="10" fill="lime" clip-path="url(#c)" clip-rule="nonzero"/></svg>"##
        ),
        10,
        10,
    );
    assert_eq!(px(&pm, 1, 1), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 5, 5)[3], 0);
}

#[test]
fn marker_overflow_inherit_takes_the_parent_value() {
    // The 2x2 marker draws a 6x6 square around the vertex: clipped by
    // default, not with inherit (the root's overflow is visible), clipped
    // again when the parent says hidden.
    let marker = |id: &str| {
        format!(
            r##"<marker id="{id}" markerWidth="2" markerHeight="2" refX="1" refY="1" markerUnits="userSpaceOnUse" overflow="inherit">
            <rect x="-2" y="-2" width="6" height="6" fill="lime"/></marker>"##
        )
    };
    let (a, b) = (marker("a"), marker("b"));
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="10">{a}<g overflow="hidden">{b}</g>
            <path d="M 5 5 h 0.001" marker-start="url(#a)"/><path d="M 15 5 h 0.001" marker-start="url(#b)"/></svg>"##
        ),
        20,
        10,
    );
    assert_eq!(px(&pm, 3, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 13, 5)[3], 0);
    assert_eq!(px(&pm, 15, 5), [0, 255, 0, 255]);
}

#[test]
fn drop_shadow_function_color_units_and_deviation() {
    // currentColor (and the default color) is the element's color; em
    // lengths use its font size.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="40" height="10" font-size="8">
            <rect width="4" height="4" fill="red" color="lime" filter="drop-shadow(currentColor 0.5em 0)"/>
            <rect x="20" width="4" height="4" fill="red" color="blue" filter="drop-shadow(4 0)"/></svg>"##
        ),
        40,
        10,
    );
    assert_eq!(px(&pm, 6, 2), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 26, 2), [0, 0, 255, 255]);
    // The third length is the standard deviation: with 2, a point 6 units
    // (3 deviations) past the shadow edge still has a trace of it.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="40" height="20">
            <rect x="10" width="10" height="20" fill="red" filter="drop-shadow(blue 0 0 2)"/></svg>"##
        ),
        40,
        20,
    );
    let a = px(&pm, 24, 10)[3];
    assert!(a > 0 && a < 40, "alpha {a}");
}

#[test]
fn markers_on_basic_shapes() {
    // SVG 2: a rect's path starts at its top-left corner.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="20">
            <marker id="m" markerWidth="4" markerHeight="4" refX="2" refY="2" markerUnits="userSpaceOnUse">
            <rect width="4" height="4" fill="lime"/></marker>
            <rect x="5" y="5" width="10" height="10" fill="none" marker-start="url(#m)"/></svg>"##
        ),
        20,
        20,
    );
    assert_eq!(px(&pm, 4, 4), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 10, 10)[3], 0);
}

#[test]
fn marker_shorthand_is_css_only() {
    let doc = |how: &str| {
        format!(
            r##"<svg {SVG} width="10" height="10"><style>.m {{ marker: url(#m) }}</style>
            <marker id="m" markerWidth="4" markerHeight="4" refX="2" refY="2" markerUnits="userSpaceOnUse">
            <rect width="4" height="4" fill="lime"/></marker>
            <path d="M 5 5 h 0.001" {how}/></svg>"##
        )
    };
    assert_eq!(px(&render(&doc(r#"marker="url(#m)""#), 10, 10), 4, 4)[3], 0);
    assert_eq!(px(&render(&doc(r#"class="m""#), 10, 10), 4, 4), [0, 255, 0, 255]);
}

#[test]
fn marker_percentages_refer_to_the_viewport() {
    // 20% of the 20-unit viewport: a 4x4 marker centred on the vertex.
    let pm = render(
        &format!(
            r##"<svg {SVG} width="20" height="20">
            <marker id="m" markerWidth="20%" markerHeight="20%" refX="10%" refY="10%" markerUnits="userSpaceOnUse">
            <rect width="100" height="100" fill="lime"/></marker>
            <path d="M 10 10 h 0.001" marker-start="url(#m)"/></svg>"##
        ),
        20,
        20,
    );
    assert_eq!(px(&pm, 8, 8), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 11, 11), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 12, 12)[3], 0);
    assert_eq!(px(&pm, 7, 7)[3], 0);
}

#[test]
fn filters_run_in_user_space_under_rotation_and_mirroring() {
    // `rotate(90)` maps user +x to device +y: dx="10" moves the square
    // down. Device space would move it right instead.
    let svg = |t: &str| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">
            <filter id="f" x="-1" y="-1" width="3" height="3"><feOffset dx="10"/></filter>
            <g transform="{t}"><rect width="10" height="10" fill="lime" filter="url(#f)"/></g></svg>"#
        )
    };
    let pm = render(&svg("translate(20 0) rotate(90)"), 40, 40);
    assert_eq!(px(&pm, 15, 15), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 15, 5)[3], 0);
    assert_eq!(px(&pm, 25, 5)[3], 0);
    // A mirrored x axis moves it left.
    let pm = render(&svg("translate(30 10) scale(-1 1)"), 40, 40);
    assert_eq!(px(&pm, 15, 15), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 25, 15)[3], 0);
    // Skew: the blur follows the element; opaque inside, transparent far
    // outside, and the layer keeps its opacity.
    let pm = render(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="40">
        <filter id="b"><feGaussianBlur stdDeviation="0.5"/></filter>
        <g transform="translate(10 10) skewX(30)" opacity="0.5"><rect width="20" height="20" fill="lime" filter="url(#b)"/></g></svg>"#,
        60,
        40,
    );
    let c = px(&pm, 25, 20);
    assert!(c[1] == 255 && c[3].abs_diff(128) <= 2, "{c:?}");
    assert_eq!(px(&pm, 2, 20)[3], 0);
    assert_eq!(px(&pm, 55, 20)[3], 0);
}

#[test]
fn plus_lighter_adds_premultiplied_colors() {
    // Over opaque rgb(0,128,0): premultiplied (100, 50, 0, 0.5) adds to
    // (100, 178, 0, 1). Over nothing it is plain source. Over itself an
    // opaque color saturates instead of blending.
    let pm = render(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="10">
        <rect width="10" height="10" fill="rgb(0,128,0)"/>
        <rect x="20" width="10" height="10" fill="rgb(200,150,0)"/>
        <rect width="30" height="10" fill="rgb(200,100,0)" fill-opacity="0.5" style="mix-blend-mode: plus-lighter"/></svg>"#,
        30,
        10,
    );
    let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 1);
    assert!(near(px(&pm, 5, 5), [100, 178, 0, 255]), "{:?}", px(&pm, 5, 5));
    assert!(near(px(&pm, 15, 5), [200, 100, 0, 128]), "{:?}", px(&pm, 15, 5));
    assert!(near(px(&pm, 25, 5), [255, 200, 0, 255]), "{:?}", px(&pm, 25, 5));
    // `feBlend` has no `plus-lighter`: it falls back to normal.
    let pm = render(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
        <filter id="f" x="0" y="0" width="1" height="1"><feFlood flood-color="blue"/><feBlend mode="plus-lighter" in2="SourceGraphic"/></filter>
        <rect width="10" height="10" fill="red" filter="url(#f)"/></svg>"#,
        10,
        10,
    );
    assert_eq!(px(&pm, 5, 5), [0, 0, 255, 255]);
}

#[test]
fn namespace_prefixes_are_resolved() {
    // Elements: an explicit `svg:` prefix is SVG; a default namespace that
    // is not SVG hides unprefixed elements.
    let pm = render(
        r#"<svg:svg xmlns:svg="http://www.w3.org/2000/svg" width="20" height="20"><svg:rect width="20" height="20" fill="lime"/></svg:svg>"#,
        20,
        20,
    );
    assert_eq!(px(&pm, 10, 10), [0, 255, 0, 255]);
    let pm = render(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20">
        <s:g xmlns="http://www.example.org/notsvg" xmlns:s="http://www.w3.org/2000/svg">
        <s:rect width="20" height="10" fill="lime"/><rect y="10" width="20" height="10" fill="red"/></s:g></svg>"#,
        20,
        20,
    );
    assert_eq!(px(&pm, 10, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 10, 15)[3], 0);
    // Attributes: any prefix bound to XLink is `xlink:`; `xlink:` bound to
    // another namespace, or `svg:href`, is not a reference.
    let gradients = r#"<linearGradient id="red"><stop stop-color="red"/></linearGradient>
        <linearGradient id="lime"><stop stop-color="lime"/></linearGradient>"#;
    let pm = render(
        &format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:d="http://www.w3.org/1999/xlink" xmlns:svg="http://www.w3.org/2000/svg" width="30" height="10">{gradients}
            <linearGradient id="a" d:href="#lime"/><rect width="10" height="10" fill="url(#a)"/>
            <linearGradient id="b" href="#lime" svg:href="#red"/><rect x="10" width="10" height="10" fill="url(#b)"/>
            <g xmlns:xlink="http://example.org/notxlink"><linearGradient id="c" xlink:href="#red"><stop stop-color="lime"/></linearGradient></g>
            <rect x="20" width="10" height="10" fill="url(#c)"/></svg>"##
        ),
        30,
        10,
    );
    assert_eq!(px(&pm, 5, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 15, 5), [0, 255, 0, 255]);
    assert_eq!(px(&pm, 25, 5), [0, 255, 0, 255]);
    // Documents without declarations keep working (`xlink:` included).
    let pm = render(
        &format!(
            r##"<svg width="10" height="10">{gradients}<linearGradient id="a" xlink:href="#lime"/><rect width="10" height="10" fill="url(#a)"/></svg>"##
        ),
        10,
        10,
    );
    assert_eq!(px(&pm, 5, 5), [0, 255, 0, 255]);
}

#[test]
fn filters_past_the_filter_pixel_cap_render_at_reduced_resolution() {
    // At 4200² the default region (the rect plus 10% each side, 2520²
    // pixels) fits `MAX_FILTER_PIXELS` (4096²) and the canvas-wide region
    // does not: that one renders at reduced resolution. Both must draw in
    // the same place instead of vanishing.
    for (region, label) in [
        ("", "object"),
        (
            r#" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100""#,
            "canvas",
        ),
    ] {
        let svg = format!(
            r##"<svg {SVG} viewBox="0 0 100 100"><filter id="f"{region}><feGaussianBlur stdDeviation="0.5"/></filter>
            <rect x="25" y="25" width="50" height="50" fill="red" filter="url(#f)"/></svg>"##
        );
        let pm = render(&svg, 4200, 4200);
        // Inside, 1.2 σ from the edge and deep inside: red.
        assert_eq!(px(&pm, 2100, 2100), [255, 0, 0, 255], "{label}");
        assert!(px(&pm, 1100, 2100)[3] > 200, "{label}");
        // Outside, ~2.4 σ from the edge: (almost) nothing.
        assert!(px(&pm, 1000, 2100)[3] < 16, "{label}");
        assert_eq!(px(&pm, 400, 400)[3], 0, "{label}");
    }
}

// ----- root width / height of zero (SVG 2 §8.2) ------------------------------

/// A document whose content would cover its whole 8×8 viewport red.
fn zero_dim_doc(attrs: &str) -> SvgDocument {
    SvgDocument::parse(&format!(
        r##"<svg {SVG} {attrs}><rect x="-100" y="-100" width="300" height="300" fill="red"/></svg>"##
    ))
    .expect("parse")
}

#[test]
fn zero_root_dimension_disables_rendering() {
    use svg_flat::{SvgError, Transform, VectorScene};
    let cases = [
        // (attributes, expected size)
        (r#"width="0""#, (0.0, 100.0)),
        (r#"width="0" viewBox="0 0 8 4""#, (0.0, 4.0)),
        (r#"height="0""#, (100.0, 0.0)),
        (r#"height="0" viewBox="0 0 8 4""#, (8.0, 0.0)),
        (r#"width="0" height="0""#, (0.0, 0.0)),
        (r#"width="0" height="0" viewBox="0 0 8 4""#, (0.0, 0.0)),
        (r#"width="0px" height="8""#, (0.0, 8.0)),
        (r#"width="8" height="0in""#, (8.0, 0.0)),
        (r#"width="0em" height="0.0e0""#, (0.0, 0.0)),
        (r#"width="-0" height="8""#, (0.0, 8.0)),
    ];
    for (attrs, size) in cases {
        let doc = zero_dim_doc(attrs);
        assert_eq!(doc.size(), size, "{attrs}");
        assert!(doc.is_empty_viewport(), "{attrs}");
        assert_eq!(
            doc.try_render_rgba(8, 8, Color::BLACK),
            Err(SvgError::EmptyViewport),
            "{attrs}"
        );
        assert_eq!(
            doc.render_rgba_with_options(8, 8, Color::BLACK, &RenderOptions::default()),
            Err(SvgError::EmptyViewport),
            "{attrs}"
        );
        assert_eq!(
            doc.try_flatten_with_options(8, 8, Color::BLACK, &RenderOptions::default()),
            Err(SvgError::EmptyViewport),
            "{attrs}"
        );
        let pm = doc.render_rgba(8, 8, Color::BLACK);
        assert_eq!((pm.width(), pm.height()), (0, 0), "{attrs}");
        let scene = doc.flatten(8, 8, Color::BLACK);
        assert_eq!((scene.width, scene.height), (8, 8), "{attrs}");
        assert!(scene.commands().is_empty(), "{attrs}");
        // Placing it in a hand-built scene adds nothing, without error.
        let mut host = VectorScene::new(8, 8, Vec::new());
        host.push_document(&doc, Transform::IDENTITY, Color::BLACK, &RenderOptions::default())
            .expect("push_document");
        assert!(host.commands().is_empty(), "{attrs}");
    }
    // An invalid output size is still reported first.
    let doc = zero_dim_doc(r#"width="0""#);
    assert!(matches!(
        doc.try_render_rgba(0, 8, Color::BLACK),
        Err(SvgError::InvalidSize { .. })
    ));
}

#[test]
fn negative_or_invalid_root_dimension_keeps_fallback() {
    let cases = [
        (r#"width="-5""#, (100.0, 100.0)),
        (r#"width="-5" viewBox="0 0 8 4""#, (8.0, 4.0)),
        (r#"height="-1e-9""#, (100.0, 100.0)),
        (r#"height="-3px" viewBox="0 0 8 4""#, (8.0, 4.0)),
        (r#"width="-1" height="-1""#, (100.0, 100.0)),
        (r#"width="-1" height="-1" viewBox="0 0 8 4""#, (8.0, 4.0)),
        (r#"width="1e40" height="nan" viewBox="0 0 8 4""#, (8.0, 4.0)),
        (r#"width="0%" height="0%" viewBox="0 0 8 4""#, (8.0, 4.0)),
        (r#"width="" height="zero" viewBox="0 0 8 4""#, (8.0, 4.0)),
    ];
    for (attrs, size) in cases {
        let doc = zero_dim_doc(attrs);
        assert_eq!(doc.size(), size, "{attrs}");
        assert!(!doc.is_empty_viewport(), "{attrs}");
        // The content still renders: the red rect covers the viewport.
        let pm = doc.try_render_rgba(8, 8, Color::BLACK).expect(attrs);
        assert_eq!(px(&pm, 4, 4), [255, 0, 0, 255], "{attrs}");
    }
}

#[test]
fn zero_size_svg_image_draws_nothing() {
    // An `<image>` of a document with `width="0"` draws nothing, even with
    // an explicit size on the `<image>`.
    let inner = r#"<svg xmlns="http://www.w3.org/2000/svg" width="0" height="8" viewBox="0 0 8 8"><rect width="8" height="8" fill="red"/></svg>"#;
    let uri = format!(
        "data:image/svg+xml;utf8,{}",
        inner.replace('"', "'").replace('<', "%3C").replace('>', "%3E")
    );
    let pm = render(
        &format!(r##"<svg {SVG} width="8" height="8"><image width="8" height="8" href="{uri}"/></svg>"##),
        8,
        8,
    );
    assert_eq!(px(&pm, 4, 4), [0, 0, 0, 0]);
    // The same image with a non-zero width renders.
    let shown = uri.replace("width='0'", "width='8'");
    let pm = render(
        &format!(r##"<svg {SVG} width="8" height="8"><image width="8" height="8" href="{shown}"/></svg>"##),
        8,
        8,
    );
    assert_eq!(px(&pm, 4, 4), [255, 0, 0, 255]);
}

// ----- scaled rasterization (RasterOptions::scale) ---------------------------

/// A 10×6 scene with an opaque red rectangle over [2, 6) × [2, 4).
fn scale_scene() -> svg_flat::VectorScene {
    use svg_flat::{FillCommand, FillRule, Transform, VectorScene};
    let mut scene = VectorScene::new(10, 6, Vec::new());
    scene
        .push_fill(FillCommand::new(
            Path::rect(2.0, 2.0, 4.0, 2.0, 0.0, 0.0),
            Transform::IDENTITY,
            Paint::Solid(Color::rgb(255, 0, 0)),
            FillRule::NonZero,
        ))
        .expect("push_fill");
    scene
}

#[test]
fn scaled_raster_output_size_and_pixels() {
    use svg_flat::{RasterOptions, render_scene_with_options};
    let scene = scale_scene();
    for (scale, (w, h), (x0, y0, x1, y1)) in [
        (1.0f32, (10u32, 6u32), (2u32, 2u32, 6u32, 4u32)),
        (1.5, (15, 9), (3, 3, 9, 6)),
        (2.0, (20, 12), (4, 4, 12, 8)),
    ] {
        let pm = render_scene_with_options(&scene, &RasterOptions::default().scale(scale)).expect("render");
        assert_eq!((pm.width(), pm.height()), (w, h), "scale {scale}");
        for y in 0..h {
            for x in 0..w {
                let inside = (x0..x1).contains(&x) && (y0..y1).contains(&y);
                let want = if inside { [255, 0, 0, 255] } else { [0, 0, 0, 0] };
                assert_eq!(px(&pm, x, y), want, "scale {scale} at ({x}, {y})");
            }
        }
        // Exact coverage: the rectangle's area times scale².
        let area = 8.0 * f64::from(scale) * f64::from(scale);
        assert!((alpha_sum(&pm) - area).abs() < 1e-3, "scale {scale}");
    }
}

#[test]
fn scaled_raster_rounds_size_up() {
    use svg_flat::{RasterOptions, SvgError, VectorScene, render_scene_with_options};
    let opts = RasterOptions::default();
    // Fractions round up; float error near a whole number does not.
    assert_eq!(opts.scale(1.5).output_size(15, 7), Ok((23, 11)));
    assert_eq!(opts.scale(1.1).output_size(100, 10), Ok((110, 11)));
    assert_eq!(opts.scale(0.3).output_size(10, 10), Ok((3, 3)));
    assert_eq!(opts.scale(1.0 / 3.0).output_size(3, 6), Ok((1, 2)));
    // A tiny scale still gives at least one pixel.
    assert_eq!(opts.scale(1e-30).output_size(10, 10), Ok((1, 1)));
    assert_eq!(opts.scale(f32::MIN_POSITIVE / 2.0).output_size(10, 10), Ok((1, 1)));
    let pm = render_scene_with_options(&scale_scene(), &opts.scale(1e-30)).expect("render");
    assert_eq!((pm.width(), pm.height()), (1, 1));
    // An empty scene stays empty at any scale.
    assert!(matches!(
        opts.scale(2.0).output_size(0, 10),
        Err(SvgError::InvalidSize { width: 0, height: 20 })
    ));
    assert!(render_scene_with_options(&VectorScene::new(0, 4, Vec::new()), &opts.scale(4.0)).is_err());
}

#[test]
fn scaled_raster_rejects_bad_scales_and_oversized_output() {
    use svg_flat::{Pixmap, RasterOptions, Rasterizer, SvgError};
    let scene = scale_scene();
    let mut r = Rasterizer::new();
    let mut target = Pixmap::new(3, 3).expect("pixmap");
    for bad in [0.0f32, -0.0, -1.0, -1e-30, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let opts = RasterOptions::default().scale(bad);
        assert_eq!(
            r.render_into(&scene, &mut target, &opts),
            Err(SvgError::InvalidScale),
            "{bad}"
        );
        assert_eq!((target.width(), target.height()), (3, 3), "target unchanged for {bad}");
    }
    // Past MAX_PIXELS (8192²): 10×6 at 1500 is 15000×9000.
    for big in [1500.0f32, 1e20, f32::MAX] {
        let opts = RasterOptions::default().scale(big);
        assert!(
            matches!(
                r.render_into(&scene, &mut target, &opts),
                Err(SvgError::InvalidSize { .. })
            ),
            "{big}"
        );
        assert_eq!((target.width(), target.height()), (3, 3));
    }
    // The largest scale that fits renders.
    let opts = RasterOptions::default().scale(800.0);
    r.render_into(&scene, &mut target, &opts).expect("8000×4800 fits");
    assert_eq!((target.width(), target.height()), (8000, 4800));
    assert_eq!(target.pixel(2000, 2000), Some(Color::rgb(255, 0, 0)));
}

#[test]
fn scaled_raster_respects_render_limits() {
    use svg_flat::{RasterOptions, RenderLimits, render_scene_with_options};
    // The 8 px² rectangle scans more than 64 pixels at scale 4: the work
    // budget applies to the scaled draw, which is skipped.
    let limits = RenderLimits::default().max_pixel_work(64);
    let pm = render_scene_with_options(&scale_scene(), &RasterOptions::default().limits(limits)).expect("1×");
    assert_eq!(px(&pm, 3, 3), [255, 0, 0, 255]);
    let pm =
        render_scene_with_options(&scale_scene(), &RasterOptions::default().limits(limits).scale(4.0)).expect("4×");
    assert_eq!((pm.width(), pm.height()), (40, 24));
    assert_eq!(alpha_sum(&pm), 0.0);
}

#[test]
fn scaled_raster_matches_a_document_flattened_at_that_size() {
    use svg_flat::{RasterOptions, render_scene_with_options};
    // Strokes, gradients, clips, opacity groups and a blur all scale with
    // the device transform, as if the document had been flattened larger.
    let doc = SvgDocument::parse(&format!(
        r##"<svg {SVG} width="40" height="24">
            <defs>
                <linearGradient id="g"><stop offset="0" stop-color="#00f"/><stop offset="1" stop-color="#0f0"/></linearGradient>
                <clipPath id="c"><circle cx="20" cy="12" r="10"/></clipPath>
                <filter id="b" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="1.5"/></filter>
            </defs>
            <rect x="1" y="1" width="38" height="22" fill="url(#g)"/>
            <g clip-path="url(#c)" opacity="0.7"><rect width="40" height="24" fill="red"/><path d="M0 0L40 24" stroke="#fff" stroke-width="2"/></g>
            <circle cx="8" cy="18" r="4" fill="#000" filter="url(#b)"/>
            <path d="M3 3 Q20 30 37 3" fill="none" stroke="#ff0" stroke-width="1.5" stroke-dasharray="3 2"/>
        </svg>"##
    ))
    .expect("parse");
    let scene = doc.flatten(40, 24, Color::BLACK);
    for scale in [1.0f32, 1.5, 2.0] {
        let scaled = render_scene_with_options(&scene, &RasterOptions::default().scale(scale)).expect("scaled");
        let (w, h) = ((40.0 * scale) as u32, (24.0 * scale) as u32);
        let direct = doc.try_render_rgba(w, h, Color::BLACK).expect("direct");
        assert_eq!((scaled.width(), scaled.height()), (w, h));
        let worst = scaled
            .data()
            .iter()
            .zip(direct.data())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(worst <= 2, "scale {scale}: max channel difference {worst}");
    }
}

#[test]
fn raster_transform_shifts_content_after_scale() {
    use svg_flat::{RasterOptions, Transform, render_scene_with_options};
    // At scale 2 the rectangle covers [4, 12) × [4, 8); translating by
    // (-4, -4) device pixels moves it to [0, 8) × [0, 4).
    let opts = RasterOptions::default()
        .scale(2.0)
        .transform(Transform::translate(-4.0, -4.0));
    let pm = render_scene_with_options(&scale_scene(), &opts).expect("render");
    assert_eq!((pm.width(), pm.height()), (20, 12));
    assert_eq!(px(&pm, 0, 0), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 7, 3), [255, 0, 0, 255]);
    assert_eq!(px(&pm, 8, 3), [0, 0, 0, 0]);
    assert_eq!(px(&pm, 0, 4), [0, 0, 0, 0]);
    assert!((alpha_sum(&pm) - 32.0).abs() < 1e-3);
    // A degenerate or non-finite transform draws nothing, without error.
    for t in [Transform::scale(0.0, 0.0), Transform::scale(f32::NAN, 1.0)] {
        let pm = render_scene_with_options(&scale_scene(), &RasterOptions::default().transform(t)).expect("render");
        assert_eq!(alpha_sum(&pm), 0.0);
    }
}

#[test]
fn rasterizer_reuse_across_scales() {
    use svg_flat::{Pixmap, RasterOptions, Rasterizer};
    let scene = scale_scene();
    let mut r = Rasterizer::new();
    let mut pm = Pixmap::empty();
    for scale in [2.0f32, 1.0, 1.5, 2.0, 1.0] {
        r.render_into(&scene, &mut pm, &RasterOptions::default().scale(scale))
            .expect("render");
        let fresh = svg_flat::render_scene_with_options(&scene, &RasterOptions::default().scale(scale)).expect("fresh");
        assert_eq!(pm, fresh, "scale {scale}");
    }
}
