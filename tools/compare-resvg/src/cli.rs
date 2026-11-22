//! Command-line parsing and output-size resolution.

use std::path::PathBuf;
use std::time::Duration;

/// Largest width or height of a rendered canvas.
pub const MAX_DIM: u32 = 4096;
/// Largest number of pixels in a rendered canvas (4 MP). With both
/// renderings, the heatmap and the side-by-side image held at once, a file
/// costs at most about 120 MB.
pub const PIXEL_BUDGET: u64 = 4 * 1024 * 1024;
/// Input files larger than this are skipped without being read.
pub const MAX_INPUT_BYTES: u64 = 32 * 1024 * 1024;

pub const USAGE: &str = "\
usage: compare-resvg [--width W --height H | --scale S] [--threshold N] [--limit N]
                     [--out DIR] [--timeout SECS] [--max-rss-mb MB] <svg file or dir>...

  --width W, --height H  render at this size (one alone keeps the aspect ratio)
  --scale S              render at S times the intrinsic size (default 1)
  --threshold N          channel difference (0-255) above which a pixel differs (default 3)
  --limit N              compare at most N files
  --out DIR              report and image directory (default compare-resvg-out)
  --timeout SECS         per-renderer, per-file time limit (default 10)
  --max-rss-mb MB        per-renderer memory limit, where measurable (default 2048)";

/// How the canvas size is chosen for each file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SizeSpec {
    pub scale: f32,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl SizeSpec {
    /// The canvas size for a document whose intrinsic size is `iw` × `ih`,
    /// and whether it was reduced to fit [`MAX_DIM`] and [`PIXEL_BUDGET`].
    pub fn resolve(&self, iw: f32, ih: f32) -> Result<(u32, u32, bool), String> {
        let valid = |v: f32| v.is_finite() && v > 0.0;
        let (w, h) = match (self.width, self.height) {
            (Some(w), Some(h)) => (f64::from(w), f64::from(h)),
            (Some(w), None) if valid(iw) && valid(ih) => (f64::from(w), f64::from(w) * f64::from(ih / iw)),
            (None, Some(h)) if valid(iw) && valid(ih) => (f64::from(h) * f64::from(iw / ih), f64::from(h)),
            (None, None) if valid(iw) && valid(ih) => (
                (f64::from(iw) * f64::from(self.scale)).ceil(),
                (f64::from(ih) * f64::from(self.scale)).ceil(),
            ),
            _ => return Err(format!("invalid intrinsic size {iw}x{ih}")),
        };
        fit(w, h)
    }

    /// Encodes the spec for a worker's command line.
    pub fn to_arg(self) -> String {
        format!(
            "spec:{}:{}:{}",
            self.scale,
            self.width.unwrap_or(0),
            self.height.unwrap_or(0)
        )
    }
}

/// Rounds a size to whole pixels (at least 1) and scales it down, keeping
/// the aspect ratio, until it fits the canvas limits.
fn fit(w: f64, h: f64) -> Result<(u32, u32, bool), String> {
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return Err(format!("invalid canvas size {w}x{h}"));
    }
    let max = f64::from(MAX_DIM);
    let budget = PIXEL_BUDGET as f64;
    let k = (max / w).min(max / h).min((budget / (w * h)).sqrt()).min(1.0);
    let clamped = k < 1.0;
    // The float-to-int casts saturate; the values are already within MAX_DIM.
    let px = |v: f64| ((v * k).floor().max(1.0) as u32).min(MAX_DIM);
    let (pw, ph) = if clamped {
        (px(w), px(h))
    } else {
        (px(w.round()), px(h.round()))
    };
    if u64::from(pw) * u64::from(ph) > PIXEL_BUDGET {
        return Err(format!("canvas {pw}x{ph} exceeds the pixel budget"));
    }
    Ok((pw, ph, clamped))
}

/// A worker's size argument: either the spec or an exact canvas size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WorkerSize {
    Spec(SizeSpec),
    Exact(u32, u32),
}

impl WorkerSize {
    pub fn parse(arg: &str) -> Option<WorkerSize> {
        let parts: Vec<&str> = arg.split(':').collect();
        match parts.as_slice() {
            ["exact", w, h] => {
                let (w, h): (u32, u32) = (w.parse().ok()?, h.parse().ok()?);
                (w > 0 && h > 0 && w <= MAX_DIM && h <= MAX_DIM && u64::from(w) * u64::from(h) <= PIXEL_BUDGET)
                    .then_some(WorkerSize::Exact(w, h))
            }
            ["spec", s, w, h] => {
                let nonzero = |v: u32| (v > 0).then_some(v);
                Some(WorkerSize::Spec(SizeSpec {
                    scale: s.parse().ok().filter(|s: &f32| s.is_finite() && *s > 0.0)?,
                    width: nonzero(w.parse().ok()?),
                    height: nonzero(h.parse().ok()?),
                }))
            }
            _ => None,
        }
    }

    pub fn resolve(self, iw: f32, ih: f32) -> Result<(u32, u32, bool), String> {
        match self {
            WorkerSize::Spec(spec) => spec.resolve(iw, ih),
            WorkerSize::Exact(w, h) => Ok((w, h, false)),
        }
    }
}

/// Options of a comparison run.
#[derive(Debug)]
pub struct Config {
    pub size: SizeSpec,
    pub threshold: u8,
    pub limit: Option<usize>,
    pub out: PathBuf,
    pub timeout: Duration,
    pub max_rss_kib: u64,
    pub inputs: Vec<PathBuf>,
}

impl Config {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Config, String> {
        let mut size = SizeSpec {
            scale: 1.0,
            width: None,
            height: None,
        };
        let mut scale_given = false;
        let mut config = Config {
            size,
            threshold: 3,
            limit: None,
            out: PathBuf::from("compare-resvg-out"),
            timeout: Duration::from_secs(10),
            max_rss_kib: 2048 * 1024,
            inputs: Vec::new(),
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
            match arg.as_str() {
                "--width" => size.width = Some(positive(&value("--width")?, "--width")?),
                "--height" => size.height = Some(positive(&value("--height")?, "--height")?),
                "--scale" => {
                    let s: f32 = value("--scale")?.parse().map_err(|_| "--scale needs a number")?;
                    if !(s.is_finite() && s > 0.0 && s <= f32::from(u16::MAX)) {
                        return Err("--scale must be a positive number".into());
                    }
                    size.scale = s;
                    scale_given = true;
                }
                "--threshold" => {
                    config.threshold = value("--threshold")?.parse().map_err(|_| "--threshold must be 0-255")?;
                }
                "--limit" => config.limit = Some(positive(&value("--limit")?, "--limit")? as usize),
                "--out" => config.out = PathBuf::from(value("--out")?),
                "--timeout" => {
                    config.timeout = Duration::from_secs(u64::from(positive(&value("--timeout")?, "--timeout")?));
                }
                "--max-rss-mb" => {
                    config.max_rss_kib = u64::from(positive(&value("--max-rss-mb")?, "--max-rss-mb")?) * 1024;
                }
                "-h" | "--help" => return Err(String::new()),
                "--" => config.inputs.extend(args.by_ref().map(PathBuf::from)),
                s if s.starts_with("--") => return Err(format!("unknown option {s}")),
                _ => config.inputs.push(PathBuf::from(arg)),
            }
        }
        if scale_given && (size.width.is_some() || size.height.is_some()) {
            return Err("--scale cannot be combined with --width/--height".into());
        }
        if let (Some(w), Some(h)) = (size.width, size.height) {
            fit(f64::from(w), f64::from(h)).and_then(|(fw, fh, clamped)| {
                if clamped {
                    Err(format!("{w}x{h} exceeds the canvas limit; {fw}x{fh} would fit"))
                } else {
                    Ok(())
                }
            })?;
        }
        if config.inputs.is_empty() {
            return Err("no input files".into());
        }
        config.size = size;
        Ok(config)
    }
}

fn positive(v: &str, name: &str) -> Result<u32, String> {
    v.parse::<u32>()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("{name} must be a positive integer"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn defaults_and_options() {
        let c = Config::parse(args("a.svg")).unwrap();
        assert_eq!(
            c.size,
            SizeSpec {
                scale: 1.0,
                width: None,
                height: None
            }
        );
        assert_eq!(c.threshold, 3);
        let c = Config::parse(args("--width 64 --threshold 0 --limit 5 --out o d")).unwrap();
        assert_eq!(c.size.width, Some(64));
        assert_eq!((c.threshold, c.limit), (0, Some(5)));
        assert!(Config::parse(args("--scale 2 --width 3 a")).is_err());
        assert!(Config::parse(args("--scale nan a")).is_err());
        assert!(Config::parse(args("--width 100000 --height 100000 a")).is_err());
        assert!(Config::parse(args("--threshold 300 a")).is_err());
        assert!(Config::parse(args("--bogus a")).is_err());
        assert!(Config::parse(args("--scale 2")).is_err());
    }

    #[test]
    fn sizes_are_bounded() {
        let auto = SizeSpec {
            scale: 1.0,
            width: None,
            height: None,
        };
        assert_eq!(auto.resolve(200.0, 100.0), Ok((200, 100, false)));
        assert_eq!(auto.resolve(10.2, 10.0), Ok((11, 10, false)));
        let (w, h, clamped) = auto.resolve(1e9, 1e9).unwrap();
        assert!(clamped && u64::from(w) * u64::from(h) <= PIXEL_BUDGET);
        let (w, h, _) = auto.resolve(1e9, 1.0).unwrap();
        assert_eq!((w, h), (MAX_DIM, 1));
        assert!(auto.resolve(f32::NAN, 1.0).is_err());
        assert!(auto.resolve(0.0, 1.0).is_err());
        let wide = SizeSpec {
            scale: 1.0,
            width: Some(100),
            height: None,
        };
        assert_eq!(wide.resolve(200.0, 100.0), Ok((100, 50, false)));
    }

    #[test]
    fn worker_size_round_trips() {
        let spec = SizeSpec {
            scale: 2.5,
            width: None,
            height: Some(7),
        };
        assert_eq!(WorkerSize::parse(&spec.to_arg()), Some(WorkerSize::Spec(spec)));
        assert_eq!(WorkerSize::parse("exact:3:4"), Some(WorkerSize::Exact(3, 4)));
        assert_eq!(WorkerSize::parse("exact:0:4"), None);
        assert_eq!(WorkerSize::parse("exact:5000:4"), None);
        assert_eq!(WorkerSize::parse("spec:inf:0:0"), None);
    }
}
