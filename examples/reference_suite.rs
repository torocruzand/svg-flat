//! Renders a reference test suite (an `*.svg` + `*.png` pair per test, as in
//! the resvg test suite) and compares each result with its reference image.
//!
//! ```sh
//! cargo run --release --example reference_suite -- [--lenient-cycles] [--threads N] <tests-dir> [results.tsv]
//! ```
//!
//! `--lenient-cycles` renders documents with reference cycles
//! (`ParseOptions::reject_cyclic_references(false)`) instead of rejecting
//! them. `--threads N` also renders every test at four times its size with
//! one and with `N` rasterizer threads and fails unless both outputs are
//! identical, byte for byte.
//!
//! Every test is a line in the optional TSV file: status (`OK`, `ERROR` or
//! `PANIC`), path, milliseconds and a score: the fraction of pixels whose
//! premultiplied channels differ from the reference by more than 40/255
//! (`-1` without a reference image). A test matches when its score is at
//! most 1%. The summary goes to stdout.
//!
//! Exits with an error if any test panics or takes longer than 10 s (a
//! crash or hang regression); the match rate is informational.

#![expect(clippy::print_stdout, clippy::print_stderr, reason = "suite report")]

use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Instant;
use svg_flat::image::decode_png;
use svg_flat::{Color, ParseOptions, RenderOptions, SvgDocument};

/// Score at or below which a test counts as matching.
const MATCH_THRESHOLD: f64 = 0.01;
/// Per-test time above which the run fails.
const SLOW_MS: f64 = 10_000.0;

fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries = std::fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect(&p, out)?;
        } else if p.extension().is_some_and(|e| e == "svg") {
            out.push(p);
        }
    }
    Ok(())
}

/// Fraction of pixels whose premultiplied channels differ by more than 40/255.
fn score(a: &[u8], b: &[u8]) -> f64 {
    let pre = |p: &[u8], k: usize| {
        if k == 3 {
            i32::from(p[3])
        } else {
            i32::from(p[k]) * i32::from(p[3]) / 255
        }
    };
    let n = a.len() / 4;
    let bad = a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(pa, pb)| (0..4).any(|k| (pre(&pa[..], k) - pre(&pb[..], k)).abs() > 40))
        .count();
    bad as f64 / n.max(1) as f64
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1).peekable();
    let lenient = args.next_if(|a| a == "--lenient-cycles").is_some();
    let options = ParseOptions::default().reject_cyclic_references(!lenient);
    let threads: usize = match args.next_if(|a| a == "--threads") {
        Some(_) => args
            .next()
            .and_then(|n| n.parse().ok())
            .ok_or("--threads needs a count")?,
        None => 0,
    };
    let dir = PathBuf::from(
        args.next()
            .ok_or("usage: reference_suite [--lenient-cycles] [--threads N] <tests-dir> [results.tsv]")?,
    );
    let mut tsv = args.next().map(std::fs::File::create).transpose()?;
    let mut list = Vec::new();
    collect(&dir, &mut list)?;
    std::panic::set_hook(Box::new(|info| eprintln!("panic: {info}")));

    let (mut matched, mut compared, mut errors, mut panics, mut slow) = (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut thread_mismatches = 0usize;
    let mut slowest = (0.0f64, String::new());
    for path in &list {
        let svg = std::fs::read(path)?;
        let reference = std::fs::read(path.with_extension("png"))
            .ok()
            .and_then(|p| decode_png(&p));
        let (w, h) = reference.as_ref().map_or((200, 200), |r| (r.width(), r.height()));
        let start = Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| {
            SvgDocument::from_bytes_with_options(&svg, &options).map(|doc| doc.render_rgba(w, h, Color::BLACK))
        }));
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let rel = path.strip_prefix(&dir).unwrap_or(path).display().to_string();
        if ms > slowest.0 {
            slowest = (ms, rel.clone());
        }
        if ms > SLOW_MS {
            slow += 1;
            eprintln!("slow: {rel} took {ms:.0} ms");
        }
        let line = match result {
            Err(_) => {
                panics += 1;
                format!("PANIC\t{rel}\t{ms:.1}\t-")
            }
            Ok(Err(e)) => {
                errors += 1;
                format!("ERROR\t{rel}\t{ms:.1}\t{e}")
            }
            Ok(Ok(pm)) => {
                let s = match &reference {
                    Some(r) if r.width() == pm.width() && r.height() == pm.height() => {
                        compared += 1;
                        let s = score(pm.data(), r.data());
                        matched += usize::from(s <= MATCH_THRESHOLD);
                        s
                    }
                    _ => -1.0,
                };
                format!("OK\t{rel}\t{ms:.1}\t{s:.4}")
            }
        };
        if let Some(f) = tsv.as_mut() {
            writeln!(f, "{line}")?;
        }
        if threads > 1
            && let Ok(doc) = SvgDocument::from_bytes_with_options(&svg, &options)
        {
            let render = |n| {
                let opts = RenderOptions::default().threads(n);
                doc.render_rgba_with_options(w * 4, h * 4, Color::BLACK, &opts)
            };
            if render(1) != render(threads) {
                thread_mismatches += 1;
                eprintln!("thread mismatch: {rel}");
            }
        }
    }

    let pct = 100.0 * matched as f64 / compared.max(1) as f64;
    println!("tests:    {}", list.len());
    println!("matching: {matched} of {compared} compared ({pct:.1}%)");
    println!("errors:   {errors} (rejected documents: cycles, external references, …)");
    println!("panics:   {panics}");
    println!("slowest:  {:.1} ms ({})", slowest.0, slowest.1);
    if threads > 1 {
        println!("threads:  {thread_mismatches} differ between 1 and {threads} threads");
    }
    if panics > 0 || slow > 0 || thread_mismatches > 0 {
        return Err(
            format!("{panics} panics, {slow} tests over {SLOW_MS} ms, {thread_mismatches} thread mismatches").into(),
        );
    }
    Ok(())
}
