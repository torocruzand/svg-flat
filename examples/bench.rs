//! Zero-dependency micro-benchmarks.
//!
//! ```sh
//! cargo run --release --example bench
//! BENCH_THREADS=8 cargo run --release --example bench
//! ```

#![expect(clippy::print_stdout, clippy::print_stderr, reason = "benchmark report")]

use std::fmt::Write;
use std::time::{Duration, Instant};
use svg_flat::{Color, RenderOptions, SvgDocument};

const ICON: &str = include_str!("../tests/data/settings.svg");

fn case(name: &str, svg: &str, size: u32) {
    if let Ok(f) = std::env::var("BENCH_FILTER")
        && !name.contains(f.as_str())
    {
        return;
    }
    let parse_start = Instant::now();
    let doc = match SvgDocument::parse(svg) {
        Ok(doc) => doc,
        Err(e) => {
            eprintln!("{name}: invalid benchmark input: {e}");
            return;
        }
    };
    let parse = parse_start.elapsed();
    let threads = std::env::var("BENCH_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let opts = RenderOptions::default().threads(threads);
    let render = || doc.render_rgba_with_options(size, size, Color::BLACK, &opts);
    // Warm up, then take the best of several runs (least noisy).
    let _ = render();
    let mut best = Duration::MAX;
    let mut runs = 0;
    let start = Instant::now();
    let budget = Duration::from_millis(
        std::env::var("BENCH_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1500),
    );
    while runs < 3 || (start.elapsed() < budget && runs < 100_000) {
        let t = Instant::now();
        let pm = render();
        let _ = std::hint::black_box(pm);
        best = best.min(t.elapsed());
        runs += 1;
    }
    println!("{name:<28} {size:>5}px  parse {parse:>10.2?}  render {best:>10.2?}  ({runs} runs)");
}

fn main() {
    case("icon (stroked, lucide)", ICON, 64);
    case("icon (stroked, lucide)", ICON, 1024);

    let mut many = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000">"#);
    for i in 0..5000 {
        let (x, y) = ((i * 37) % 1000, (i * 91) % 1000);
        let _ = write!(
            many,
            r#"<circle cx="{x}" cy="{y}" r="{}" fill="hsl({} 70% 50%)" fill-opacity="0.6"/>"#,
            3 + i % 17,
            i % 360
        );
    }
    many.push_str("</svg>");
    case("5000 translucent circles", &many, 1024);

    let mut paths = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000"><path fill="none" stroke="black" stroke-width="2" stroke-linejoin="round" d="M0 500"#,
    );
    for i in 0..20000 {
        let _ = write!(
            paths,
            " L{} {}",
            (i * 7) % 1000,
            500.0 + 400.0 * ((i as f32) * 0.05).sin()
        );
    }
    paths.push_str(r#""/></svg>"#);
    case("20k-segment stroke", &paths, 1024);

    let big = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient>
        <rect width="100" height="100" fill="url(#g)"/>
        <circle cx="50" cy="50" r="40" fill="white" opacity="0.5"/></svg>"##;
    case("full-canvas gradient + layer", big, 2048);

    let blur = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <filter id="b"><feGaussianBlur stdDeviation="3"/></filter>
        <circle cx="50" cy="50" r="30" fill="teal" filter="url(#b)"/></svg>"##;
    case("blurred circle", blur, 1024);

    let shadow = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <filter id="s"><feDropShadow dx="2" dy="2" stdDeviation="2"/><feColorMatrix type="saturate" values="0.5"/></filter>
        <rect x="10" y="10" width="80" height="80" rx="10" fill="tomato" filter="url(#s)"/></svg>"##;
    case("drop shadow + color matrix", shadow, 1024);

    let mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <radialGradient id="g"><stop offset="0" stop-color="white"/><stop offset="1" stop-color="black"/></radialGradient>
        <mask id="m"><rect width="100" height="100" fill="url(#g)"/></mask>
        <rect width="100" height="100" fill="navy" mask="url(#m)"/></svg>"##;
    case("luminance mask", mask, 1024);

    let pattern = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse">
        <circle cx="5" cy="5" r="4" fill="purple"/></pattern>
        <rect width="100" height="100" fill="url(#p)"/></svg>"##;
    case("pattern fill", pattern, 1024);

    let mut clip = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><clipPath id="c">"#);
    for _ in 0..6000 {
        clip.push_str(r#"<rect width="100" height="100"/>"#);
    }
    clip.push_str(r#"</clipPath><rect width="100" height="100" fill="green" clip-path="url(#c)"/></svg>"#);
    case("clip: 6000 full rects", &clip, 1024);

    let mut dots = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 1000"><clipPath id="c">"#);
    for i in 0..6000 {
        let _ = write!(
            dots,
            r#"<circle cx="{}" cy="{}" r="6"/>"#,
            (i * 37) % 1000,
            (i * 91) % 1000
        );
    }
    dots.push_str(r#"</clipPath><rect width="1000" height="1000" fill="green" clip-path="url(#c)"/></svg>"#);
    case("clip: 6000 small circles", &dots, 1024);
}
