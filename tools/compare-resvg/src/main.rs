//! Renders SVG files with svg-flat and with resvg and reports where they
//! differ. See `README.md` for usage and the meaning of the metrics.
//!
//! Each renderer runs on each file in its own child process (this binary
//! with `--worker`), so a panic, abort, hang or memory blow-up in either
//! one costs that file only. Files are processed one at a time.

#![forbid(unsafe_code)]

mod cli;
mod compare;
mod report;
mod supervise;
mod worker;

use cli::{Config, MAX_INPUT_BYTES, USAGE};
use compare::Metrics;
use report::FileResult;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use supervise::{Limits, Outcome};
use worker::Renderer;

/// The resvg version pinned in `Cargo.toml`.
pub const RESVG_VERSION: &str = "0.50.0";
/// Deepest directory level searched for inputs.
const MAX_DIR_DEPTH: usize = 64;
/// Most input files collected from the command line.
const MAX_FILES: usize = 200_000;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--worker") {
        return match worker::main(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(3),
        };
    }
    let config = match Config::parse(args) {
        Ok(c) => c,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("error: {e}\n");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&config) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

/// Runs the comparison; `Ok(false)` when svg-flat panicked, crashed, hung
/// or ran out of memory on some file.
fn run(config: &Config) -> Result<bool, Box<dyn std::error::Error>> {
    let mut files = Vec::new();
    for input in &config.inputs {
        collect(input, &mut files)?;
    }
    if let Some(limit) = config.limit {
        files.truncate(limit);
    }
    if files.is_empty() {
        return Err("no SVG files found".into());
    }
    let images = config.out.join("images");
    std::fs::create_dir_all(&images)?;
    let exe = std::env::current_exe()?;
    let limits = Limits {
        timeout: config.timeout,
        max_rss_kib: config.max_rss_kib,
    };

    let mut results = Vec::with_capacity(files.len());
    for (index, (path, name)) in files.iter().enumerate() {
        let result = compare_file(&exe, path, name, index, config, limits, &images);
        for (renderer, outcome) in [("svg-flat", &result.flat), ("resvg", &result.resvg)] {
            if outcome.is_fault() {
                eprintln!("{renderer}: {}: {}", name, outcome.label());
            }
        }
        results.push(result);
        if (index + 1) % 100 == 0 {
            eprintln!("{} of {} files", index + 1, files.len());
        }
    }

    let flat_faults = results.iter().filter(|r| r.flat.is_fault()).count();
    report::sort(&mut results);
    let header = report::Header {
        size: describe_size(config),
        threshold: config.threshold,
        timeout: config.timeout,
    };
    let report_path = config.out.join("comparison-report.md");
    std::fs::write(&report_path, report::render(&results, &header))?;
    println!("{}", summary(&results, &report_path));
    Ok(flat_faults == 0)
}

/// Renders one file with both renderers and compares the results.
fn compare_file(
    exe: &Path,
    path: &Path,
    name: &str,
    index: usize,
    config: &Config,
    limits: Limits,
    images: &Path,
) -> FileResult {
    // resvg picks the canvas size; svg-flat renders at exactly that size so
    // the images line up. If resvg fails, svg-flat sizes the canvas itself.
    let resvg = supervise::run(exe, Renderer::Resvg, path, &config.size.to_arg(), limits);
    let flat_size = match &resvg {
        Outcome::Rendered { image, .. } => format!("exact:{}:{}", image.width, image.height),
        _ => config.size.to_arg(),
    };
    let flat = supervise::run(exe, Renderer::Flat, path, &flat_size, limits);
    let mut result = FileResult {
        name: name.to_owned(),
        size: None,
        clamped: false,
        metrics: None,
        image: None,
        flat,
        resvg,
    };
    for o in [&result.resvg, &result.flat] {
        if let Outcome::Rendered { image, clamped, .. } = o {
            result.size = result.size.or(Some((image.width, image.height)));
            result.clamped |= clamped;
        }
    }
    (result.metrics, result.image) = diff(&result, name, index, config.threshold, images);
    // Keep only timings and metrics: the run holds one file's pixels at a time.
    for o in [&mut result.flat, &mut result.resvg] {
        if let Outcome::Rendered { image, .. } = o {
            image.data = Vec::new();
        }
    }
    result
}

/// Metrics and the side-by-side image (for files that differ), when both
/// renderers produced an image.
fn diff(
    result: &FileResult,
    name: &str,
    index: usize,
    threshold: u8,
    images: &Path,
) -> (Option<Result<Metrics, String>>, Option<String>) {
    let (Outcome::Rendered { image: a, .. }, Outcome::Rendered { image: b, .. }) = (&result.flat, &result.resvg) else {
        return (None, None);
    };
    if (a.width, a.height) != (b.width, b.height) {
        let why = format!("size {}x{} vs {}x{}", a.width, a.height, b.width, b.height);
        return (Some(Err(why)), None);
    }
    let m = compare::metrics(&a.data, &b.data, threshold);
    let mut image = None;
    if m.differing > 0 {
        let file = format!("{index:05}-{}.png", file_stem(name));
        match compare::write_side_by_side(&images.join(&file), a, b, &m, threshold) {
            Ok(()) => image = Some(format!("images/{file}")),
            Err(e) => eprintln!("{name}: cannot write image: {e}"),
        }
    }
    (Some(Ok(m)), image)
}

/// Collects `.svg` / `.svgz` files below `input` (or `input` itself), with
/// names relative to the directory given on the command line.
fn collect(input: &Path, out: &mut Vec<(PathBuf, String)>) -> std::io::Result<()> {
    let meta = std::fs::metadata(input)?;
    if !meta.is_dir() {
        push_file(input, input.display().to_string(), &meta, out);
        return Ok(());
    }
    // Iterative walk; symlinked directories are not followed, so a link
    // cycle cannot loop.
    let mut stack = vec![(input.to_path_buf(), 0usize)];
    let mut found = Vec::new();
    while let Some((dir, depth)) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.is_dir() {
                if depth < MAX_DIR_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if path.extension().is_some_and(|e| e == "svg" || e == "svgz") {
                let name = path.strip_prefix(input).unwrap_or(&path).display().to_string();
                let meta = std::fs::metadata(&path)?;
                push_file(&path, name, &meta, &mut found);
            }
            if out.len() + found.len() >= MAX_FILES {
                return Err(std::io::Error::other(format!("more than {MAX_FILES} input files")));
            }
        }
    }
    found.sort_by(|a, b| a.1.cmp(&b.1));
    out.append(&mut found);
    Ok(())
}

fn push_file(path: &Path, name: String, meta: &std::fs::Metadata, out: &mut Vec<(PathBuf, String)>) {
    if meta.len() > MAX_INPUT_BYTES {
        eprintln!("skipping {name}: larger than {MAX_INPUT_BYTES} bytes");
    } else {
        out.push((path.to_path_buf(), name));
    }
}

/// A file-system-safe, bounded image name derived from an input name.
fn file_stem(name: &str) -> String {
    let stem = name
        .strip_suffix(".svgz")
        .or_else(|| name.strip_suffix(".svg"))
        .unwrap_or(name);
    stem.chars()
        .rev()
        .take(80)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect()
}

fn describe_size(config: &Config) -> String {
    match (config.size.width, config.size.height) {
        (Some(w), Some(h)) => format!("{w}x{h}"),
        (Some(w), None) => format!("width {w}, aspect ratio kept"),
        (None, Some(h)) => format!("height {h}, aspect ratio kept"),
        (None, None) => format!("{} × intrinsic size", config.size.scale),
    }
}

fn summary(results: &[FileResult], report: &Path) -> String {
    let both = results
        .iter()
        .filter(|r| r.flat.is_rendered() && r.resvg.is_rendered())
        .count();
    let within = results
        .iter()
        .filter(|r| matches!(&r.metrics, Some(Ok(m)) if m.differing == 0))
        .count();
    let only_flat = results
        .iter()
        .filter(|r| !r.flat.is_rendered() && r.resvg.is_rendered())
        .count();
    let only_resvg = results
        .iter()
        .filter(|r| r.flat.is_rendered() && !r.resvg.is_rendered())
        .count();
    let faults = results.iter().filter(|r| r.flat.is_fault()).count();
    format!(
        "files:            {}\n\
         both rendered:    {both}\n\
         within threshold: {within}\n\
         only svg-flat failed: {only_flat}\n\
         only resvg failed:    {only_resvg}\n\
         svg-flat faults:  {faults}\n\
         report:           {}",
        results.len(),
        report.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_names_are_safe() {
        assert_eq!(file_stem("a/b c.svg"), "a_b_c");
        assert_eq!(file_stem("../../x.svgz"), "______x");
        assert_eq!(file_stem(&"y".repeat(500)).len(), 80);
    }
}
