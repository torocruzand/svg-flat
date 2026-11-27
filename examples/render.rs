//! Renders an SVG file to PNG.
//!
//! ```sh
//! cargo run --release --example render -- input.svg output.png [width] [height]
//! ```

#![expect(clippy::print_stderr, reason = "command-line tool reporting to the user")]

use svg_flat::{Color, SvgDocument};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: render <input.svg> <output.png> [width] [height]");
        std::process::exit(2);
    }
    let data = std::fs::read(&args[1]).unwrap_or_else(|e| {
        eprintln!("cannot read {}: {e}", args[1]);
        std::process::exit(1);
    });
    let doc = SvgDocument::from_bytes(&data).unwrap_or_else(|e| {
        eprintln!("invalid SVG: {e}");
        std::process::exit(1);
    });
    let (iw, ih) = doc.size();
    let w: u32 = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(iw.ceil() as u32);
    let h: u32 = args
        .get(4)
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| (w as f32 * ih / iw).ceil() as u32);
    match doc.try_render_rgba(w, h, Color::BLACK) {
        Ok(pm) => std::fs::write(&args[2], pm.encode_png()).unwrap_or_else(|e| {
            eprintln!("cannot write {}: {e}", args[2]);
            std::process::exit(1);
        }),
        Err(e) => {
            eprintln!("render failed: {e}");
            std::process::exit(1);
        }
    }
}
