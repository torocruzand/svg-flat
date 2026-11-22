//! Workloads shared by the criterion benchmarks and the allocation report.

use std::fmt::Write;

/// A named benchmark input rendered at `size × size` pixels.
pub struct Case {
    /// Short name used in reports.
    pub name: &'static str,
    /// SVG source.
    pub svg: String,
    /// Output size in pixels.
    pub size: u32,
}

/// The benchmark workloads: a stroked icon, the project logo, and a
/// chart-like scene of many small gradient-filled paths and grouped labels.
pub fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "icon",
            svg: include_str!("../../../tests/data/settings.svg").to_string(),
            size: 256,
        },
        Case {
            name: "logo",
            svg: include_str!("../../../assets/svg-flat-logo.svg").to_string(),
            size: 512,
        },
        Case {
            name: "chart",
            svg: chart(),
            size: 512,
        },
    ]
}

/// 600 bars (paths sharing one gradient), 200 translucent single-child
/// groups and a grid of 40 polylines.
fn chart() -> String {
    let mut s = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 600 400">
<defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1">
<stop offset="0" stop-color="#4af"/><stop offset="0.5" stop-color="#28c"/><stop offset="1" stop-color="#035"/>
</linearGradient></defs>"##,
    );
    for i in 0..40 {
        let y = i * 10;
        let _ = write!(
            s,
            r##"<polyline points="0,{y} 200,{y} 400,{} 600,{y}" stroke="#ccc" fill="none"/>"##,
            y + 3
        );
    }
    for i in 0..600 {
        let h = 20 + (i * 37) % 300;
        let _ = write!(s, r##"<path d="M{i} 400 v-{h} h0.8 v{h} z" fill="url(#g)"/>"##);
    }
    for i in 0..200 {
        let x = (i * 3) % 600;
        let y = (i * 7) % 400;
        let _ = write!(
            s,
            r##"<g opacity="0.6"><circle cx="{x}" cy="{y}" r="4" fill="#f80"/></g>"##
        );
    }
    s.push_str("</svg>");
    s
}
