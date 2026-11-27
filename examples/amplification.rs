//! Parses and renders one document with the default limits and prints its
//! input size and timings, for the weekly amplification job (which runs it
//! once per file under a memory cap and records the peak memory).
//!
//! ```sh
//! cargo run --release --example amplification -- input.svgz [size]
//! ```
//!
//! Prints `bytes parse_ms flatten_ms render_ms commands result`. The exit
//! status is 0 whenever the library returned (an error is a result too).
//! Never run it over hostile inputs on a machine without a memory limit
//! (macOS does not enforce one): see `docs/verification.md`.

#![expect(clippy::print_stdout, clippy::print_stderr, reason = "measurement tool")]

use std::time::Instant;
use svg_flat::{Color, RenderOptions, SvgDocument};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(path) = args.get(1) else {
        eprintln!("usage: amplification <input.svg|svgz> [size]");
        std::process::exit(2);
    };
    let size: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1024);
    let data = std::fs::read(path).unwrap_or_else(|e| {
        eprintln!("cannot read {path}: {e}");
        std::process::exit(2);
    });
    let t0 = Instant::now();
    let doc = match SvgDocument::from_bytes(&data) {
        Ok(d) => d,
        Err(e) => {
            println!("{} {:.1} 0 0 0 parse-error:{e:?}", data.len(), ms(t0));
            return;
        }
    };
    let parse = ms(t0);
    let opts = RenderOptions::default();
    let t1 = Instant::now();
    let commands = doc
        .try_flatten_with_options(size, size, Color::BLACK, &opts)
        .map_or(0, |s| s.commands().len());
    let flatten = ms(t1);
    let t2 = Instant::now();
    let result = match doc.render_rgba_with_options(size, size, Color::BLACK, &opts) {
        Ok(_) => "ok".to_string(),
        Err(e) => format!("render-error:{e:?}"),
    };
    println!(
        "{} {parse:.1} {flatten:.1} {:.1} {commands} {result}",
        data.len(),
        ms(t2)
    );
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}
