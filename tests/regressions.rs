//! Replays every input in `tests/data/regressions/`: documents that once
//! crashed, hung or misbehaved (minimized from fuzzing and security testing).
//! Each must parse or fail with an error, and render without panicking
//! within the time bound. Add new cases as `.svg` files with a comment
//! describing the original failure.

mod common;

use svg_flat::{Color, RenderOptions, SvgDocument};

#[test]
fn regression_corpus_never_panics() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/regressions");
    let mut n = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("svg") {
            continue;
        }
        let data = std::fs::read(&path).unwrap();
        let name = path.display().to_string();
        let result = std::panic::catch_unwind(|| {
            common::timed(|| {
                if let Ok(doc) = SvgDocument::from_bytes(&data) {
                    for size in [1, 64, 256] {
                        let _ = doc.flatten(size, size, Color::BLACK);
                        let one = doc.render_rgba(size, size, Color::BLACK);
                        // Threads never change the output.
                        let opts = RenderOptions::default().threads(4);
                        let four = doc.render_rgba_with_options(size, size, Color::BLACK, &opts);
                        assert!(four.is_ok_and(|p| p == one), "threads changed the output");
                    }
                }
            });
        });
        assert!(result.is_ok(), "{name} panicked");
        n += 1;
    }
    assert!(n >= 6, "only {n} regression inputs found");
}
