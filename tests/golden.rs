//! Golden pixel-comparison tests.
//!
//! Each case is rendered and compared against `tests/golden/<name>.pam`
//! (a binary PAM / RGB_ALPHA image). To (re)generate the reference images:
//!
//! ```sh
//! UPDATE_GOLDEN=1 cargo test --test golden
//! ```
//!
//! Missing references are written automatically outside CI; in CI (`CI`
//! env var set) a missing reference is a failure. Every reference image was
//! inspected visually when it was created.

use std::path::PathBuf;
use svg_flat::{Color, RenderOptions, SvgDocument};

const CASES: &[(&str, u32, u32, &str)] = &[
    (
        "feather_check_circle",
        48,
        48,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M22 11.08V12a10 10 0 1 1-5.93-9.14"/><polyline points="22 4 12 14.01 9 11.01"/></svg>"##,
    ),
    (
        "lucide_settings",
        64,
        64,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"/><circle cx="12" cy="12" r="3"/></svg>"##,
    ),
    (
        "material_home",
        48,
        48,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M10 20v-6h4v6h5v-8h3L12 3 2 12h3v8z"/></svg>"##,
    ),
    (
        "arcs",
        64,
        64,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><path d="M8 32 a12 12 0 0 1 24 0 a12 12 0 0 0 24 0" fill="none" stroke="#c03" stroke-width="3"/><path d="M10 50 A20 8 30 1 1 54 50" fill="none" stroke="#06c" stroke-width="2"/><path d="M32 4 a6 10 -20 1 0 0.01 0z" fill="#fa0"/></svg>"##,
    ),
    (
        "gradients",
        64,
        64,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><defs><linearGradient id="l" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#ff0080"/><stop offset="0.5" stop-color="#ffd000"/><stop offset="1" stop-color="#00c0ff"/></linearGradient><radialGradient id="r" cx="0.5" cy="0.5" r="0.5" fx="0.3" fy="0.3"><stop offset="0" stop-color="white"/><stop offset="1" stop-color="#3020a0" stop-opacity="0.8"/></radialGradient><linearGradient id="rep" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="8" y2="0" spreadMethod="repeat"><stop offset="0" stop-color="#000"/><stop offset="1" stop-color="#0f0"/></linearGradient></defs><rect x="2" y="2" width="28" height="28" rx="4" fill="url(#l)"/><circle cx="47" cy="16" r="14" fill="url(#r)"/><rect x="2" y="36" width="60" height="10" fill="url(#rep)"/><rect x="2" y="50" width="60" height="10" fill="none" stroke="url(#l)" stroke-width="3"/></svg>"##,
    ),
    (
        "clip_paths",
        64,
        64,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><defs><clipPath id="c"><circle cx="32" cy="32" r="24"/></clipPath><clipPath id="t" clipPathUnits="objectBoundingBox"><polygon points="0.5,0 1,1 0,1"/></clipPath></defs><g clip-path="url(#c)"><rect width="32" height="64" fill="#e33"/><rect x="32" width="32" height="64" fill="#33e"/><rect x="0" y="28" width="64" height="8" fill="white"/></g><rect x="40" y="40" width="22" height="22" fill="#2a2" clip-path="url(#t)"/></svg>"##,
    ),
    (
        "transforms",
        64,
        64,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><g transform="translate(32 32)"><rect x="-4" y="-20" width="8" height="16" fill="#c33" transform="rotate(0)"/><rect x="-4" y="-20" width="8" height="16" fill="#3c3" transform="rotate(72)"/><rect x="-4" y="-20" width="8" height="16" fill="#33c" transform="rotate(144)"/><rect x="-4" y="-20" width="8" height="16" fill="#cc3" transform="rotate(216)"/><rect x="-4" y="-20" width="8" height="16" fill="#3cc" transform="rotate(288)"/></g><rect x="4" y="4" width="10" height="10" transform="skewX(20)" fill="#888"/><rect x="0" y="0" width="5" height="5" transform="matrix(2 0.5 -0.5 2 46 46)" fill="#555"/></svg>"##,
    ),
    (
        "strokes_dashes",
        64,
        64,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" fill="none" stroke="#222" stroke-width="4"><polyline points="6,20 16,6 26,20" stroke-linejoin="miter"/><polyline points="24,20 34,6 44,20" stroke-linejoin="round"/><polyline points="42,20 52,6 62,20" stroke-linejoin="bevel"/><line x1="8" y1="30" x2="56" y2="30" stroke-linecap="butt"/><line x1="8" y1="40" x2="56" y2="40" stroke-linecap="round"/><line x1="8" y1="50" x2="56" y2="50" stroke-linecap="square" stroke-dasharray="6 4" stroke-dashoffset="2"/><circle cx="32" cy="58" r="4" stroke-width="1.5" stroke-dasharray="2"/></svg>"##,
    ),
    (
        "use_opacity",
        64,
        64,
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 64 64"><defs><g id="pair"><circle cx="0" cy="0" r="10" fill="red"/><circle cx="10" cy="0" r="10" fill="blue"/></g><symbol id="s" viewBox="0 0 10 10"><path d="M0 10 L5 0 L10 10z" fill="green"/></symbol></defs><use xlink:href="#pair" x="16" y="16"/><use href="#pair" x="16" y="44" opacity="0.5"/><use href="#s" x="40" y="34" width="20" height="20"/></svg>"##,
    ),
];

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("golden")
}

fn write_pam(path: &std::path::Path, w: u32, h: u32, data: &[u8]) {
    let mut out = format!("P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n").into_bytes();
    out.extend_from_slice(data);
    std::fs::write(path, out).expect("write golden");
}

fn read_pam(path: &std::path::Path) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = std::fs::read(path).ok()?;
    let end = bytes.windows(7).position(|w| w == b"ENDHDR\n")? + 7;
    let header = std::str::from_utf8(&bytes[..end]).ok()?;
    let field = |name: &str| -> Option<u32> {
        header
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.trim().parse().ok())
    };
    Some((field("WIDTH ")?, field("HEIGHT ")?, bytes[end..].to_vec()))
}

#[test]
fn golden_images() {
    let dir = golden_dir();
    let update = std::env::var_os("UPDATE_GOLDEN").is_some();
    let in_ci = std::env::var_os("CI").is_some();
    let mut failures = Vec::new();
    for &(name, w, h, svg) in CASES {
        let doc = SvgDocument::parse(svg).unwrap_or_else(|e| panic!("{name}: {e}"));
        let pm = doc.render_rgba(w, h, Color::rgb(20, 20, 20));
        let path = dir.join(format!("{name}.pam"));
        match read_pam(&path) {
            Some((gw, gh, data)) if !update => {
                if (gw, gh) != (w, h) || data.len() != pm.data().len() {
                    failures.push(format!("{name}: size mismatch"));
                    continue;
                }
                // Compare premultiplied values: straight-alpha color is
                // meaningless (and numerically unstable) at alpha near 0.
                let mut bad = 0usize;
                let mut worst = 0u8;
                for (a, b) in data.as_chunks::<4>().0.iter().zip(pm.data().as_chunks::<4>().0) {
                    let pa = |p: &[u8], k: usize| {
                        if k == 3 {
                            p[3]
                        } else {
                            ((p[k] as u32 * p[3] as u32 + 127) / 255) as u8
                        }
                    };
                    for k in 0..4 {
                        let d = pa(a, k).abs_diff(pa(b, k));
                        worst = worst.max(d);
                        if d > 3 {
                            bad += 1;
                        }
                    }
                }
                // Allow tiny numerical differences across platforms.
                if bad > (w * h) as usize / 200 || worst > 64 {
                    write_pam(&dir.join(format!("{name}.actual.pam")), w, h, pm.data());
                    failures.push(format!("{name}: {bad} channels differ (max diff {worst})"));
                }
            }
            _ => {
                if in_ci && !update {
                    failures.push(format!("{name}: missing golden image"));
                } else {
                    std::fs::create_dir_all(&dir).expect("create golden dir");
                    write_pam(&path, w, h, pm.data());
                    eprintln!("wrote golden image {}", path.display());
                }
            }
        }
    }
    assert!(failures.is_empty(), "golden mismatches:\n{}", failures.join("\n"));
}

/// Threaded rendering is byte-identical to single-threaded rendering. The
/// cases are drawn at eight times their size so draws span many bands.
#[test]
fn golden_cases_render_identically_with_threads() {
    for &(name, w, h, svg) in CASES {
        let doc = SvgDocument::parse(svg).unwrap();
        let render = |threads| {
            let opts = RenderOptions::default().threads(threads);
            doc.render_rgba_with_options(w * 8, h * 8, Color::BLACK, &opts).unwrap()
        };
        let one = render(1);
        for threads in [2, 3, 8] {
            assert!(render(threads) == one, "{name}: {threads} threads differ");
        }
    }
}
