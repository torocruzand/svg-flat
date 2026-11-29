//! The direct text API (`TextRequest::layout`, `VectorScene::push_text`):
//! output identical to `<text>`, limits, and hostile hosts and inputs.

mod common;

use std::cell::Cell;
use svg_flat::scene::MAX_TEXT_CHARS;
use svg_flat::{
    Color, GlyphOutliner, Path, RenderLimits, RenderOptions, SceneCommand, SvgDocument, SvgError, TextAnchor,
    TextOrientation, TextOutline, TextRequest, Transform, VectorScene,
};

/// Every character is a box half an em wide; Hebrew letters are
/// right-to-left (level 1), everything else takes the base level.
#[derive(Default)]
struct Boxes {
    calls: Cell<usize>,
}

fn is_hebrew(c: char) -> bool {
    ('\u{5d0}'..='\u{5ea}').contains(&c)
}

impl GlyphOutliner for Boxes {
    fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
        self.calls.set(self.calls.get() + 1);
        let em = req.font_size;
        let n = req.text.chars().count();
        let mut path = Path::new();
        for i in 0..n {
            // Taller boxes for heavier weights, so the weight is visible.
            let h = em * 0.7 * f32::from(req.font_weight) / 400.0;
            path.extend(&Path::rect(i as f32 * em / 2.0, -h, em * 0.4, h, 0.0, 0.0));
        }
        let mut out = TextOutline::default();
        out.path = path;
        out.advance = n as f32 * em / 2.0;
        Some(out)
    }

    fn bidi_levels(&self, text: &str, rtl: bool) -> Vec<u8> {
        let base = u8::from(rtl);
        text.chars()
            .map(|c| {
                if is_hebrew(c) {
                    1
                } else if rtl {
                    2
                } else {
                    base
                }
            })
            .collect()
    }
}

/// The scene a one-element `<text>` document flattens to.
fn via_document(outliner: &dyn GlyphOutliner, text: &str, attrs: &str) -> Vec<SceneCommand> {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200"><text font-family="Mock" font-size="16" {attrs}>{text}</text></svg>"#
    );
    let doc = SvgDocument::parse(&svg).expect("valid document");
    let opts = RenderOptions::default().glyph_outliner(Some(outliner));
    doc.flatten_with_options(400, 200, Color::BLACK, &opts).into_commands()
}

/// The scene `push_text` builds for the same text.
fn via_api(outliner: &dyn GlyphOutliner, req: &TextRequest<'_>, anchor: TextAnchor) -> Vec<SceneCommand> {
    let mut scene = VectorScene::new(400, 200, Vec::new());
    scene
        .push_text(outliner, req, anchor, Transform::IDENTITY, Color::BLACK.into())
        .expect("fits");
    scene.into_commands()
}

#[test]
fn matches_text_element() {
    let o = Boxes::default();
    let cases: &[(&str, &str, TextAnchor, bool, u16, TextOrientation, &str)] = &[
        (
            "Revenue",
            "",
            TextAnchor::Start,
            false,
            400,
            TextOrientation::Horizontal,
            "plain",
        ),
        (
            "Q1 2026",
            r#"text-anchor="middle""#,
            TextAnchor::Middle,
            false,
            400,
            TextOrientation::Horizontal,
            "middle",
        ),
        (
            "1,250",
            r#"text-anchor="end" font-weight="700""#,
            TextAnchor::End,
            false,
            700,
            TextOrientation::Horizontal,
            "end bold",
        ),
        (
            "  a \n\t b  ",
            "",
            TextAnchor::Start,
            false,
            400,
            TextOrientation::Horizontal,
            "whitespace",
        ),
        (
            "ab אבג cd",
            "",
            TextAnchor::Start,
            false,
            400,
            TextOrientation::Horizontal,
            "mixed ltr",
        ),
        (
            "ab אבג cd",
            r#"direction="rtl""#,
            TextAnchor::Start,
            true,
            400,
            TextOrientation::Horizontal,
            "mixed rtl",
        ),
        (
            "אבג",
            r#"direction="rtl" text-anchor="end""#,
            TextAnchor::End,
            true,
            400,
            TextOrientation::Horizontal,
            "rtl end",
        ),
        (
            "ab",
            r#"writing-mode="vertical-rl" text-anchor="middle""#,
            TextAnchor::Middle,
            false,
            400,
            TextOrientation::Mixed,
            "vertical",
        ),
        (
            "ab",
            r#"writing-mode="vertical-rl" text-orientation="upright""#,
            TextAnchor::Start,
            false,
            400,
            TextOrientation::Upright,
            "upright",
        ),
    ];
    for &(text, attrs, anchor, rtl, weight, orientation, name) in cases {
        let req = TextRequest::new(text, "Mock", 16.0)
            .weight(weight)
            .rtl(rtl)
            .orientation(orientation);
        let doc = via_document(&o, text, attrs);
        assert!(!doc.is_empty(), "{name}: document drew nothing");
        assert_eq!(via_api(&o, &req, anchor), doc, "{name}");
    }
}

#[test]
fn layout_measures_and_anchors() {
    let o = Boxes::default();
    let req = TextRequest::new("abcd", "Mock", 10.0);
    let start = req.layout(&o, TextAnchor::Start).unwrap();
    assert_eq!(start.advance, 20.0);
    let b = start.path.bounds().unwrap();
    assert_eq!((b.x0, b.x1), (0.0, 19.0));
    let mid = req.layout(&o, TextAnchor::Middle).unwrap().path.bounds().unwrap();
    assert_eq!((mid.x0, mid.x1), (-10.0, 9.0));
    let end = req.layout(&o, TextAnchor::End).unwrap().path.bounds().unwrap();
    assert_eq!((end.x0, end.x1), (-20.0, -1.0));
    // In right-to-left text the start is the right end.
    let rtl = req
        .rtl(true)
        .layout(&o, TextAnchor::Start)
        .unwrap()
        .path
        .bounds()
        .unwrap();
    assert_eq!((rtl.x0, rtl.x1), (-20.0, -1.0));
}

#[test]
fn push_text_places_with_transform() {
    let o = Boxes::default();
    let mut scene = VectorScene::new(100, 100, Vec::new());
    let req = TextRequest::new("ab", "Mock", 20.0);
    let t = Transform::translate(50.0, 60.0);
    let out = scene
        .push_text(&o, &req, TextAnchor::Middle, t, Color::BLACK.into())
        .unwrap();
    assert_eq!(out.advance, 20.0);
    let bounds = scene.commands()[0].device_bounds().unwrap();
    assert_eq!((bounds.x0, bounds.x1), (40.0, 58.0));
    // Pixels inside the first box are black, outside are clear.
    let px = scene.render();
    assert_eq!(px.pixel(42, 55).map(|c| c.a), Some(255));
    assert_eq!(px.pixel(42, 65).map(|c| c.a), Some(0));
}

#[test]
fn builder_defaults_and_clamps() {
    let req = TextRequest::new("x", "Mock", 12.0);
    assert_eq!(
        (req.font_weight, req.italic, req.rtl, req.orientation),
        (400, false, false, TextOrientation::Horizontal)
    );
    assert_eq!(req.weight(0).font_weight, 100);
    assert_eq!(req.weight(u16::MAX).font_weight, 900);
    assert!(req.italic(true).italic);
    assert_eq!(TextAnchor::default(), TextAnchor::Start);
}

#[test]
fn empty_and_invalid_sizes_draw_nothing() {
    let o = Boxes::default();
    for text in ["", " ", " \n\t  "] {
        let mut scene = VectorScene::new(10, 10, Vec::new());
        let out = scene
            .push_text(
                &o,
                &TextRequest::new(text, "Mock", 12.0),
                TextAnchor::Middle,
                Transform::IDENTITY,
                Color::BLACK.into(),
            )
            .unwrap();
        assert_eq!(out.advance, 0.0);
        assert!(out.path.is_empty());
        assert!(scene.commands().is_empty(), "{text:?}");
    }
    let calls = o.calls.get();
    for size in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let out = TextRequest::new("abc", "Mock", size)
            .layout(&o, TextAnchor::Start)
            .unwrap();
        assert!(out.path.is_empty() && out.advance == 0.0, "size {size}");
    }
    assert_eq!(o.calls.get(), calls, "the outliner is not asked for invalid sizes");
}

#[test]
fn text_length_is_bounded() {
    let o = Boxes::default();
    let over = "a".repeat(MAX_TEXT_CHARS + 1);
    let mut scene = VectorScene::new(10, 10, Vec::new());
    let err = common::timed(|| {
        scene.push_text(
            &o,
            &TextRequest::new(&over, "Mock", 1.0),
            TextAnchor::Start,
            Transform::IDENTITY,
            Color::BLACK.into(),
        )
    });
    assert_eq!(err, Err(SvgError::TextTooLong { limit: MAX_TEXT_CHARS }));
    assert!(scene.commands().is_empty());
    assert_eq!(o.calls.get(), 0, "rejected before shaping");
    assert_eq!(
        SvgError::TextTooLong { limit: 3 }.to_string(),
        "text exceeds 3 characters"
    );
    // The limit counts characters after collapsing, as in `<text>`.
    let spaced = format!("{}a{}", " ".repeat(3 * MAX_TEXT_CHARS), "  ".repeat(MAX_TEXT_CHARS));
    let out = common::timed(|| TextRequest::new(&spaced, "Mock", 2.0).layout(&o, TextAnchor::Start)).unwrap();
    assert_eq!(out.advance, 1.0);
    // Exactly at the limit is laid out.
    let at = "a".repeat(MAX_TEXT_CHARS);
    let out = common::timed(|| TextRequest::new(&at, "Mock", 2.0).layout(&o, TextAnchor::Start)).unwrap();
    assert_eq!(out.advance, MAX_TEXT_CHARS as f32);
}

#[test]
fn scene_command_limit_is_all_or_nothing() {
    let o = Boxes::default();
    // Three bidi runs: "ab ", "אבג", " cd".
    let req = TextRequest::new("ab אבג cd", "Mock", 10.0);
    let limits = RenderLimits::default().max_scene_commands(2);
    let mut scene = VectorScene::new(10, 10, Vec::new()).with_limits(limits);
    assert_eq!(
        scene.push_text(&o, &req, TextAnchor::Start, Transform::IDENTITY, Color::BLACK.into()),
        Err(SvgError::SceneCommandLimit { limit: 2 })
    );
    assert!(scene.commands().is_empty(), "nothing pushed when the runs do not fit");
    let one = TextRequest::new("ab", "Mock", 10.0);
    scene
        .push_text(&o, &one, TextAnchor::Start, Transform::IDENTITY, Color::BLACK.into())
        .unwrap();
    scene
        .push_text(&o, &one, TextAnchor::Start, Transform::IDENTITY, Color::BLACK.into())
        .unwrap();
    let calls = o.calls.get();
    assert_eq!(
        scene.push_text(&o, &one, TextAnchor::Start, Transform::IDENTITY, Color::BLACK.into()),
        Err(SvgError::SceneCommandLimit { limit: 2 })
    );
    assert_eq!(o.calls.get(), calls, "a full scene is rejected before shaping");
    assert_eq!(scene.commands().len(), 2);
}

/// A host that answers with garbage: non-finite geometry and advances,
/// out-of-range bidi levels and grapheme boundaries, refusals.
struct Hostile;

impl GlyphOutliner for Hostile {
    fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
        let mut out = TextOutline::default();
        match req.text.chars().next()? {
            'n' => {
                out.path = Path::rect(f32::NAN, 0.0, 5.0, f32::INFINITY, 0.0, 0.0);
                out.advance = f32::NAN;
            }
            'i' => {
                out.path = Path::rect(0.0, -5.0, 5.0, 5.0, 0.0, 0.0);
                out.advance = f32::INFINITY;
            }
            'h' => {
                out.path = Path::rect(0.0, -5.0, 5.0, 5.0, 0.0, 0.0);
                out.advance = f32::MAX;
            }
            'x' => return None,
            _ => {
                out.path = Path::rect(-1e30, -1e30, 2e30, 2e30, 0.0, 0.0);
                out.advance = -1e30;
            }
        }
        Some(out)
    }

    fn grapheme_boundaries(&self, text: &str) -> Vec<usize> {
        let mut b: Vec<usize> = (0..text.len() * 4).rev().collect();
        b.push(usize::MAX);
        b
    }

    fn bidi_levels(&self, text: &str, _rtl: bool) -> Vec<u8> {
        text.chars()
            .enumerate()
            .map(|(i, _)| if i % 2 == 0 { 255 } else { 0 })
            .collect()
    }
}

#[test]
fn hostile_outliner_never_panics() {
    let mut scene = VectorScene::new(64, 64, Vec::new());
    for text in [
        "nnn",
        "iii",
        "hhhh",
        "xxx",
        "zzz",
        "nixhz",
        "é́́ n i",
        "\u{202e}abc\u{2069}",
    ] {
        for anchor in [TextAnchor::Start, TextAnchor::Middle, TextAnchor::End] {
            for rtl in [false, true] {
                for orientation in [
                    TextOrientation::Horizontal,
                    TextOrientation::Mixed,
                    TextOrientation::Upright,
                ] {
                    let req = TextRequest::new(text, "Mock", 8.0).rtl(rtl).orientation(orientation);
                    let out = req.layout(&Hostile, anchor).unwrap();
                    let _ = out.path.bounds();
                    let _ = scene.push_text(
                        &Hostile,
                        &req,
                        anchor,
                        Transform::translate(8.0, 32.0),
                        Color::BLACK.into(),
                    );
                }
            }
        }
    }
    common::timed(|| scene.render());
}

#[test]
fn non_finite_transforms_render_safely() {
    let o = Boxes::default();
    let req = TextRequest::new("ab", "Mock", 10.0);
    let mut scene = VectorScene::new(32, 32, Vec::new());
    for t in [
        Transform::translate(f32::NAN, 0.0),
        Transform::scale(f32::INFINITY, 1.0),
        Transform::translate(1e30, -1e30),
        Transform::scale(0.0, 0.0),
    ] {
        scene
            .push_text(&o, &req, TextAnchor::Middle, t, Color::BLACK.into())
            .unwrap();
    }
    let px = common::timed(|| scene.render());
    assert!((0..32).all(|y| (0..32).all(|x| px.pixel(x, y).map_or(0, |c| c.a) == 0)));
}

#[test]
fn hostile_family_names_are_passed_verbatim() {
    struct Echo;
    impl GlyphOutliner for Echo {
        fn outline(&self, req: &TextRequest<'_>) -> Option<TextOutline> {
            assert_eq!(req.font_family, "\"A<&>\"\u{0}, sans-serif");
            Some(TextOutline::default())
        }
    }
    let out = TextRequest::new("a", "\"A<&>\"\u{0}, sans-serif", 10.0)
        .layout(&Echo, TextAnchor::Start)
        .unwrap();
    assert_eq!(out.advance, 0.0);
}
