//! Pixel metrics, the heatmap and the side-by-side image.

use crate::supervise::Image;
use std::path::Path;

/// Differences between two renderings of the same size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    /// Largest difference of any channel of any pixel (0-255).
    pub max_diff: u8,
    /// Mean absolute difference over all channels of all pixels (0-255).
    pub mae: f64,
    /// Pixels with a channel difference above the threshold.
    pub differing: u64,
    /// `differing` as a percentage of all pixels.
    pub differing_pct: f64,
}

/// Compares two premultiplied RGBA buffers of equal length.
pub fn metrics(a: &[u8], b: &[u8], threshold: u8) -> Metrics {
    let (mut max_diff, mut sum, mut differing) = (0u8, 0u64, 0u64);
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
        let d = pixel_diff(pa, pb);
        max_diff = max_diff.max(d);
        differing += u64::from(d > threshold);
        sum += pa.iter().zip(pb).map(|(x, y)| u64::from(x.abs_diff(*y))).sum::<u64>();
    }
    let pixels = (a.len().min(b.len()) / 4).max(1) as f64;
    Metrics {
        max_diff,
        mae: sum as f64 / (pixels * 4.0),
        differing,
        differing_pct: 100.0 * differing as f64 / pixels,
    }
}

fn pixel_diff(a: &[u8; 4], b: &[u8; 4]) -> u8 {
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

/// Gap between the panels of the side-by-side image.
const GAP: u32 = 4;

/// Writes `[svg-flat | resvg | heatmap]` as a PNG. Transparent areas show
/// over a checkerboard; in the heatmap, pixels within the threshold show
/// resvg's image dimmed, and differing ones run from dark red (just over the
/// threshold) to white (the file's largest difference).
pub fn write_side_by_side(
    path: &Path,
    flat: &Image,
    resvg: &Image,
    metrics: &Metrics,
    threshold: u8,
) -> std::io::Result<()> {
    let (w, h) = (flat.width as usize, flat.height as usize);
    let total_w = 3 * w + 2 * GAP as usize;
    let mut out = vec![0u8; total_w * h * 4];
    let span = f32::from(metrics.max_diff.saturating_sub(threshold).max(1));
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let (Some(pa), Some(pb)) = (flat.data.get(i..i + 4), resvg.data.get(i..i + 4)) else {
                continue;
            };
            let (Ok(pa), Ok(pb)) = (<&[u8; 4]>::try_from(pa), <&[u8; 4]>::try_from(pb)) else {
                continue;
            };
            let bg = checker(x, y);
            let d = pixel_diff(pa, pb);
            let heat = if d > threshold {
                ramp(0.25 + 0.75 * f32::from(d - threshold) / span)
            } else {
                over(pb, bg).map(|c| c / 4)
            };
            let row = y * total_w;
            for (panel, px) in [over(pa, bg), over(pb, bg), heat].into_iter().enumerate() {
                let o = (row + panel * (w + GAP as usize) + x) * 4;
                if let Some(dst) = out.get_mut(o..o + 4) {
                    dst.copy_from_slice(&[px[0], px[1], px[2], 255]);
                }
            }
        }
        // Gaps stay mid-gray.
        for gap in [w, 2 * w + GAP as usize] {
            for x in gap..gap + GAP as usize {
                let o = (y * total_w + x) * 4;
                if let Some(dst) = out.get_mut(o..o + 4) {
                    dst.copy_from_slice(&[128, 128, 128, 255]);
                }
            }
        }
    }
    write_png(path, total_w as u32, h as u32, &out)
}

fn checker(x: usize, y: usize) -> u8 {
    if (x / 8 + y / 8).is_multiple_of(2) { 255 } else { 220 }
}

/// A premultiplied pixel composited over an opaque gray.
fn over(p: &[u8; 4], bg: u8) -> [u8; 3] {
    let k = u16::from(255 - p[3]);
    let c = |v: u8| v.saturating_add(((u16::from(bg) * k + 127) / 255) as u8);
    [c(p[0]), c(p[1]), c(p[2])]
}

/// Black-body ramp: `t` in 0..=1 runs red, yellow, white.
fn ramp(t: f32) -> [u8; 3] {
    #[expect(
        clippy::disallowed_methods,
        reason = "constant bounds cannot panic; the root clippy.toml ban targets the library"
    )]
    let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
    [c(3.0 * t), c(3.0 * t - 1.0), c(3.0 * t - 2.0)]
}

fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(std::io::Error::other)?;
    writer.write_image_data(rgba).map_err(std::io::Error::other)?;
    writer.finish().map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_of_known_buffers() {
        let a = [0, 0, 0, 255, 10, 10, 10, 255];
        let b = [0, 0, 0, 255, 10, 14, 10, 251];
        let m = metrics(&a, &b, 3);
        assert_eq!((m.max_diff, m.differing), (4, 1));
        assert!((m.differing_pct - 50.0).abs() < 1e-9);
        assert!((m.mae - 1.0).abs() < 1e-9);
        assert_eq!(metrics(&a, &b, 4).differing, 0);
        assert_eq!(metrics(&a, &a, 0).max_diff, 0);
        assert_eq!(metrics(&[], &[], 3).differing_pct, 0.0);
    }

    #[test]
    fn compositing_and_ramp() {
        assert_eq!(over(&[0, 0, 0, 0], 220), [220, 220, 220]);
        assert_eq!(over(&[255, 0, 0, 255], 220), [255, 0, 0]);
        assert_eq!(over(&[128, 0, 0, 128], 255), [255, 127, 127]);
        assert_eq!(ramp(1.0), [255, 255, 255]);
        assert_eq!(ramp(0.0), [0, 0, 0]);
    }

    #[test]
    fn side_by_side_png_round_trips() {
        let dir = std::env::temp_dir().join(format!("compare-resvg-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pair.png");
        let flat = Image {
            width: 2,
            height: 2,
            data: vec![255; 16],
        };
        let resvg = Image {
            width: 2,
            height: 2,
            data: vec![0; 16],
        };
        let m = metrics(&flat.data, &resvg.data, 3);
        write_side_by_side(&path, &flat, &resvg, &m, 3).unwrap();
        let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()));
        let info = decoder.read_info().unwrap().info().clone();
        assert_eq!((info.width, info.height), (3 * 2 + 2 * GAP, 2));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
