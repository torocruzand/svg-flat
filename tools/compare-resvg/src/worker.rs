//! The child-process side: renders one file with one renderer and writes
//! the result to stdout.
//!
//! Protocol (one header line, then optional pixel data):
//!
//! - `OK <w> <h> <parse_us> <render_us> <clamped>` followed by `w * h * 4`
//!   bytes of premultiplied RGBA;
//! - `ERR <stage> <parse_us> <message>` when the renderer reported an error;
//! - `PANIC <message>` when it panicked (caught with `catch_unwind`).
//!
//! Anything else (a crash, an abort, a kill) is detected by the parent.

use crate::cli::{MAX_INPUT_BYTES, WorkerSize};
use std::io::{Read as _, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::Instant;

/// Which renderer a worker runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Renderer {
    Flat,
    Resvg,
}

impl Renderer {
    pub fn arg(self) -> &'static str {
        match self {
            Renderer::Flat => "flat",
            Renderer::Resvg => "resvg",
        }
    }
}

/// A finished rendering.
struct Rendered {
    width: u32,
    height: u32,
    parse_us: u128,
    render_us: u128,
    clamped: bool,
    premultiplied: Vec<u8>,
}

/// A renderer error, with the stage it happened in.
struct Failure {
    stage: &'static str,
    parse_us: u128,
    message: String,
}

impl Failure {
    fn new(stage: &'static str, parse_us: u128, message: impl ToString) -> Failure {
        Failure {
            stage,
            parse_us,
            message: message.to_string(),
        }
    }
}

/// Entry point of `compare-resvg --worker <flat|resvg> <file> <size>`.
pub fn main(args: &[String]) -> std::io::Result<()> {
    let [renderer, file, size] = args else {
        return Err(std::io::Error::other("worker: bad arguments"));
    };
    let renderer = match renderer.as_str() {
        "flat" => Renderer::Flat,
        "resvg" => Renderer::Resvg,
        _ => return Err(std::io::Error::other("worker: unknown renderer")),
    };
    let size = WorkerSize::parse(size).ok_or_else(|| std::io::Error::other("worker: bad size"))?;
    let data = read_bounded(Path::new(file))?;
    // The parent reports the panic; the default hook would only add noise.
    std::panic::set_hook(Box::new(|_| {}));
    let result = catch_unwind(AssertUnwindSafe(|| match renderer {
        Renderer::Flat => render_flat(&data, size),
        Renderer::Resvg => render_resvg(&data, size),
    }));
    let mut out = std::io::stdout().lock();
    match result {
        Ok(Ok(r)) => {
            writeln!(
                out,
                "OK {} {} {} {} {}",
                r.width,
                r.height,
                r.parse_us,
                r.render_us,
                u8::from(r.clamped)
            )?;
            out.write_all(&r.premultiplied)?;
        }
        Ok(Err(f)) => writeln!(out, "ERR {} {} {}", f.stage, f.parse_us, one_line(&f.message))?,
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "non-string panic payload".to_owned());
            writeln!(out, "PANIC {}", one_line(&message))?;
        }
    }
    out.flush()
}

fn read_bounded(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_INPUT_BYTES + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_INPUT_BYTES {
        return Err(std::io::Error::other("input file too large"));
    }
    Ok(data)
}

/// Keeps a message on one bounded line so the header stays parseable.
fn one_line(s: &str) -> String {
    s.chars()
        .take(500)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn render_flat(data: &[u8], size: WorkerSize) -> Result<Rendered, Failure> {
    use svg_flat::{Color, ParseOptions, RenderOptions, SvgDocument};
    let start = Instant::now();
    let doc = SvgDocument::from_bytes_with_options(data, &ParseOptions::default());
    let parse_us = start.elapsed().as_micros();
    let doc = doc.map_err(|e| Failure::new("parse", parse_us, e))?;
    let (iw, ih) = doc.size();
    let (width, height, clamped) = size.resolve(iw, ih).map_err(|e| Failure::new("size", parse_us, e))?;
    let start = Instant::now();
    // currentColor starts black, as in resvg.
    let pixmap = doc
        .render_rgba_with_options(width, height, Color::BLACK, &RenderOptions::default())
        .map_err(|e| Failure::new("render", parse_us, e))?;
    let render_us = start.elapsed().as_micros();
    Ok(Rendered {
        width,
        height,
        parse_us,
        render_us,
        clamped,
        premultiplied: pixmap.to_premultiplied(),
    })
}

fn render_resvg(data: &[u8], size: WorkerSize) -> Result<Rendered, Failure> {
    // Like svg-flat, never read files named by `href`: only `data:` URLs.
    let options = usvg::Options {
        resources_dir: None,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_string: Box::new(|_, _| None),
            ..usvg::ImageHrefResolver::default()
        },
        ..usvg::Options::default()
    };
    let start = Instant::now();
    let tree = usvg::Tree::from_data(data, &options);
    let parse_us = start.elapsed().as_micros();
    let tree = tree.map_err(|e| Failure::new("parse", parse_us, e))?;
    let (iw, ih) = (tree.size().width(), tree.size().height());
    let (width, height, clamped) = size.resolve(iw, ih).map_err(|e| Failure::new("size", parse_us, e))?;
    let start = Instant::now();
    let mut pixmap =
        tiny_skia::Pixmap::new(width, height).ok_or_else(|| Failure::new("render", parse_us, "pixmap allocation"))?;
    let transform = tiny_skia::Transform::from_scale(width as f32 / iw, height as f32 / ih);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let render_us = start.elapsed().as_micros();
    Ok(Rendered {
        width,
        height,
        parse_us,
        render_us,
        clamped,
        premultiplied: pixmap.take(),
    })
}
