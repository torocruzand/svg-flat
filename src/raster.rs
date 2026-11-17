//! Anti-aliased scanline software rasterizer.
//!
//! Coverage is computed with 8 vertical sub-scanlines per pixel row and
//! exact (analytic) horizontal span coverage, giving 8×-or-better
//! anti-aliasing quality. Compositing happens in premultiplied `f32` and
//! the result is converted to straight-alpha `RGBA8` at the end.

use crate::geometry::{Point, Polyline};
use crate::scene::{ClipPath, GradientStop, Paint, SceneCommand, SpreadMethod, VectorScene};
use crate::stroke::stroke_polylines;
use crate::style::{Color, FillRule};
use crate::transform::Transform;

/// Number of sub-scanlines per pixel row.
const SUBSAMPLES: usize = 8;

/// Hard cap on the number of pixels a pixmap may have (8192 × 8192).
pub const MAX_PIXELS: u64 = 8192 * 8192;

/// A tightly packed, straight-alpha `RGBA8` image (row-major, no padding).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixmap {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl Pixmap {
    /// Creates a transparent pixmap, or `None` if the size is zero or exceeds [`MAX_PIXELS`].
    pub fn new(width: u32, height: u32) -> Option<Pixmap> {
        let n = width as u64 * height as u64;
        if n == 0 || n > MAX_PIXELS {
            return None;
        }
        Some(Pixmap {
            width,
            height,
            data: vec![0; n as usize * 4],
        })
    }

    /// An empty 0×0 pixmap.
    pub fn empty() -> Pixmap {
        Pixmap {
            width: 0,
            height: 0,
            data: Vec::new(),
        }
    }

    /// Wraps existing straight-alpha RGBA8 data. Returns `None` if the length does not match.
    pub fn from_rgba(width: u32, height: u32, data: Vec<u8>) -> Option<Pixmap> {
        if data.len() as u64 != width as u64 * height as u64 * 4 {
            return None;
        }
        Some(Pixmap { width, height, data })
    }

    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Straight-alpha RGBA8 bytes.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Consumes the pixmap, returning its RGBA8 bytes.
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }

    /// Returns the pixel at `(x, y)` or `None` when out of bounds.
    pub fn pixel(&self, x: u32, y: u32) -> Option<Color> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        Some(Color::rgba(
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ))
    }

    /// Premultiplied-alpha RGBA8 copy (the layout `tiny-skia` uses).
    pub fn to_premultiplied(&self) -> Vec<u8> {
        self.data
            .chunks_exact(4)
            .flat_map(|p| {
                let a = p[3] as u32;
                let m = |c: u8| ((c as u32 * a + 127) / 255) as u8;
                [m(p[0]), m(p[1]), m(p[2]), p[3]]
            })
            .collect()
    }

    /// Composites over an opaque `background` and packs as `0x00RRGGBB`
    /// (the format `softbuffer` expects).
    pub fn to_0rgb_u32(&self, background: Color) -> Vec<u32> {
        self.data
            .chunks_exact(4)
            .map(|p| {
                let a = p[3] as u32;
                let mix = |c: u8, bg: u8| (c as u32 * a + bg as u32 * (255 - a) + 127) / 255;
                (mix(p[0], background.r) << 16) | (mix(p[1], background.g) << 8) | mix(p[2], background.b)
            })
            .collect()
    }

    /// Encodes the pixmap as an (uncompressed) PNG file.
    pub fn encode_png(&self) -> Vec<u8> {
        png::encode(self.width, self.height, &self.data)
    }
}

/// Renders a scene into a pixmap. `tolerance` is the curve flattening
/// tolerance in device pixels.
pub fn render_scene(scene: &VectorScene, tolerance: f32) -> Pixmap {
    let (w, h) = (scene.width as usize, scene.height as usize);
    let mut pm = match Pixmap::new(scene.width, scene.height) {
        Some(p) => p,
        None => return Pixmap::empty(),
    };
    let tol = if tolerance.is_finite() && tolerance > 0.0 {
        tolerance.clamp(0.01, 10.0)
    } else {
        0.1
    };
    let mut layers: Vec<Layer> = vec![Layer::new(w, h, 1.0, None)];
    for cmd in &scene.commands {
        match cmd {
            SceneCommand::Fill(f) => {
                let polys = f.path.transform(&f.transform).flatten(tol);
                let polys: Vec<Vec<Point>> = polys.into_iter().map(|p| p.points).collect();
                if let Some(mask) = coverage(&polys, f.rule, w, h) {
                    if let Some(shader) = Shader::new(&f.paint, &f.transform) {
                        let top = layers.last_mut().expect("base layer");
                        top.fill(&mask, &shader);
                    }
                }
            }
            SceneCommand::Stroke(s) => {
                let scale = s.transform.max_scale();
                if !(scale.is_finite() && scale > 0.0) {
                    continue;
                }
                let user_tol = tol / scale;
                let polys: Vec<Polyline> = s.path.flatten(user_tol);
                let outlines = stroke_polylines(&polys, &s.style, user_tol);
                let device: Vec<Vec<Point>> = outlines
                    .into_iter()
                    .map(|poly| poly.into_iter().map(|p| s.transform.apply(p)).collect())
                    .collect();
                if let Some(mask) = coverage(&device, FillRule::NonZero, w, h) {
                    if let Some(shader) = Shader::new(&s.paint, &s.transform) {
                        let top = layers.last_mut().expect("base layer");
                        top.fill(&mask, &shader);
                    }
                }
            }
            SceneCommand::PushLayer(l) => {
                let clip = l.clip.as_ref().map(|c| clip_mask(c, w, h, tol, 0));
                layers.push(Layer::new(w, h, l.opacity, clip));
            }
            SceneCommand::PopLayer => {
                if layers.len() > 1 {
                    let layer = layers.pop().expect("checked");
                    layers.last_mut().expect("base layer").composite(&layer);
                }
            }
        }
    }
    while layers.len() > 1 {
        let layer = layers.pop().expect("checked");
        layers.last_mut().expect("base layer").composite(&layer);
    }
    let base = &layers[0];
    for (i, px) in base.data.chunks_exact(4).enumerate() {
        let a = px[3].clamp(0.0, 1.0);
        if a <= 0.0 {
            continue;
        }
        let o = i * 4;
        let un = |c: f32| ((c / a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        pm.data[o] = un(px[0]);
        pm.data[o + 1] = un(px[1]);
        pm.data[o + 2] = un(px[2]);
        pm.data[o + 3] = (a * 255.0 + 0.5) as u8;
    }
    pm
}

/// Coverage mask restricted to a bounding box.
struct Mask {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    data: Vec<f32>,
}

#[derive(Clone, Copy)]
struct Edge {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    dir: i32,
    dxdy: f32,
}

/// Computes anti-aliased coverage of closed polygons in device space.
fn coverage(polys: &[Vec<Point>], rule: FillRule, width: usize, height: usize) -> Option<Mask> {
    let mut edges: Vec<Edge> = Vec::new();
    let (mut minx, mut miny, mut maxx, mut maxy) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for poly in polys {
        let n = poly.len();
        if n < 2 {
            continue;
        }
        for i in 0..n {
            let a = poly[i];
            let b = poly[(i + 1) % n];
            if !a.is_finite() || !b.is_finite() || a.y == b.y {
                continue;
            }
            let (p, q, dir) = if a.y < b.y { (a, b, 1) } else { (b, a, -1) };
            minx = minx.min(p.x.min(q.x));
            maxx = maxx.max(p.x.max(q.x));
            miny = miny.min(p.y);
            maxy = maxy.max(q.y);
            edges.push(Edge {
                x0: p.x,
                y0: p.y,
                x1: q.x,
                y1: q.y,
                dir,
                dxdy: (q.x - p.x) / (q.y - p.y),
            });
        }
    }
    if edges.is_empty() {
        return None;
    }
    let clamp_i = |v: f32, hi: usize| -> usize { v.clamp(0.0, hi as f32) as usize };
    let bx0 = clamp_i(minx.floor(), width);
    let bx1 = clamp_i(maxx.ceil() + 1.0, width);
    let by0 = clamp_i(miny.floor(), height);
    let by1 = clamp_i(maxy.ceil(), height);
    if bx0 >= bx1 || by0 >= by1 {
        return None;
    }
    let mw = bx1 - bx0;
    let mh = by1 - by0;
    let mut data = vec![0f32; mw * mh];
    edges.sort_by(|a, b| a.y0.total_cmp(&b.y0));

    let mut direct = vec![0f32; mw + 1];
    let mut delta = vec![0f32; mw + 2];
    let mut active: Vec<usize> = Vec::new();
    let mut crossings: Vec<(f32, i32)> = Vec::new();
    let mut next = 0usize;
    let w_sub = 1.0 / SUBSAMPLES as f32;
    let left = bx0 as f32;
    let right = mw as f32;

    for py in by0..by1 {
        direct.iter_mut().for_each(|v| *v = 0.0);
        delta.iter_mut().for_each(|v| *v = 0.0);
        let mut any = false;
        for s in 0..SUBSAMPLES {
            let sy = py as f32 + (s as f32 + 0.5) * w_sub;
            while next < edges.len() && edges[next].y0 <= sy {
                active.push(next);
                next += 1;
            }
            active.retain(|&e| edges[e].y1 > sy);
            if active.is_empty() {
                continue;
            }
            crossings.clear();
            for &e in &active {
                let ed = &edges[e];
                if ed.y0 <= sy {
                    let x = ed.x0 + (sy - ed.y0) * ed.dxdy;
                    let x = if x.is_finite() { x } else { ed.x0.min(ed.x1) };
                    crossings.push((x, ed.dir));
                }
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0i32;
            let mut span_start = 0f32;
            for &(x, dir) in &crossings {
                let was_inside = inside(winding, rule);
                winding += dir;
                let is_inside = inside(winding, rule);
                if !was_inside && is_inside {
                    span_start = x;
                } else if was_inside && !is_inside {
                    let a = (span_start - left).clamp(0.0, right);
                    let b = (x - left).clamp(0.0, right);
                    if b > a {
                        add_span(&mut direct, &mut delta, a, b, w_sub, mw);
                        any = true;
                    }
                }
            }
        }
        if any {
            let row = &mut data[(py - by0) * mw..(py - by0 + 1) * mw];
            let mut acc = 0f32;
            for (x, out) in row.iter_mut().enumerate() {
                acc += delta[x];
                *out = (direct[x] + acc).clamp(0.0, 1.0);
            }
        }
    }
    Some(Mask {
        x: bx0,
        y: by0,
        w: mw,
        h: mh,
        data,
    })
}

#[inline]
fn inside(winding: i32, rule: FillRule) -> bool {
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => winding & 1 != 0,
    }
}

/// Adds horizontal coverage `[a, b)` (local pixel coordinates, with
/// `0 <= a < b <= mw`) of weight `w`.
#[inline]
fn add_span(direct: &mut [f32], delta: &mut [f32], a: f32, b: f32, w: f32, mw: usize) {
    let ia = (a as usize).min(mw - 1);
    let ib = (b as usize).min(mw);
    if ib <= ia {
        direct[ia] += (b - a) * w;
        return;
    }
    direct[ia] += ((ia + 1) as f32 - a) * w;
    delta[ia + 1] += w;
    delta[ib] -= w;
    if ib < mw {
        direct[ib] += (b - ib as f32) * w;
    }
}

struct Layer {
    w: usize,
    h: usize,
    data: Vec<f32>,
    opacity: f32,
    clip: Option<Vec<f32>>,
}

impl Layer {
    fn new(w: usize, h: usize, opacity: f32, clip: Option<Vec<f32>>) -> Layer {
        Layer {
            w,
            h,
            data: vec![0.0; w * h * 4],
            opacity: if opacity.is_finite() {
                opacity.clamp(0.0, 1.0)
            } else {
                1.0
            },
            clip,
        }
    }

    fn fill(&mut self, mask: &Mask, shader: &Shader) {
        for my in 0..mask.h {
            let py = mask.y + my;
            if py >= self.h {
                break;
            }
            for mx in 0..mask.w {
                let c = mask.data[my * mask.w + mx];
                if c <= 0.0 {
                    continue;
                }
                let px = mask.x + mx;
                if px >= self.w {
                    break;
                }
                let src = shader.shade(px as f32 + 0.5, py as f32 + 0.5);
                let sa = src[3] * c;
                if sa <= 0.0 {
                    continue;
                }
                let o = (py * self.w + px) * 4;
                let inv = 1.0 - sa;
                let d = &mut self.data[o..o + 4];
                d[0] = src[0] * c + d[0] * inv;
                d[1] = src[1] * c + d[1] * inv;
                d[2] = src[2] * c + d[2] * inv;
                d[3] = sa + d[3] * inv;
            }
        }
    }

    fn composite(&mut self, layer: &Layer) {
        for i in 0..self.w * self.h {
            let mut f = layer.opacity;
            if let Some(clip) = &layer.clip {
                f *= clip[i];
            }
            if f <= 0.0 {
                continue;
            }
            let o = i * 4;
            let s = &layer.data[o..o + 4];
            let sa = s[3] * f;
            if sa <= 0.0 {
                continue;
            }
            let inv = 1.0 - sa;
            let d = &mut self.data[o..o + 4];
            d[0] = s[0] * f + d[0] * inv;
            d[1] = s[1] * f + d[1] * inv;
            d[2] = s[2] * f + d[2] * inv;
            d[3] = sa + d[3] * inv;
        }
    }
}

/// Builds a full-size clip mask (union of all clip shapes, intersected with
/// a nested clip if any).
fn clip_mask(clip: &ClipPath, w: usize, h: usize, tol: f32, depth: usize) -> Vec<f32> {
    let mut m = vec![0f32; w * h];
    for shape in &clip.shapes {
        let polys: Vec<Vec<Point>> = shape
            .path
            .transform(&shape.transform)
            .flatten(tol)
            .into_iter()
            .map(|p| p.points)
            .collect();
        if let Some(mask) = coverage(&polys, shape.rule, w, h) {
            for my in 0..mask.h {
                for mx in 0..mask.w {
                    let c = mask.data[my * mask.w + mx];
                    if c > 0.0 {
                        let i = (mask.y + my) * w + mask.x + mx;
                        m[i] = m[i] + c - m[i] * c;
                    }
                }
            }
        }
    }
    if let Some(nested) = &clip.clip {
        if depth < 32 {
            let n = clip_mask(nested, w, h, tol, depth + 1);
            for (a, b) in m.iter_mut().zip(n) {
                *a *= b;
            }
        } else {
            m.iter_mut().for_each(|v| *v = 0.0);
        }
    }
    m
}

fn premul(c: Color) -> [f32; 4] {
    let a = c.a as f32 / 255.0;
    [
        c.r as f32 / 255.0 * a,
        c.g as f32 / 255.0 * a,
        c.b as f32 / 255.0 * a,
        a,
    ]
}

const LUT_SIZE: usize = 256;

enum Shader {
    Solid([f32; 4]),
    Linear {
        inv: Transform,
        p0: Point,
        d: Point,
        inv_len2: f32,
        lut: Vec<[f32; 4]>,
        spread: SpreadMethod,
    },
    Radial {
        inv: Transform,
        c: Point,
        r: f32,
        f: Point,
        fr: f32,
        lut: Vec<[f32; 4]>,
        spread: SpreadMethod,
    },
}

fn build_lut(stops: &[GradientStop]) -> Vec<[f32; 4]> {
    let mut lut = Vec::with_capacity(LUT_SIZE);
    for i in 0..LUT_SIZE {
        let t = i as f32 / (LUT_SIZE - 1) as f32;
        let color = if t <= stops[0].offset {
            premul(stops[0].color)
        } else if t >= stops[stops.len() - 1].offset {
            premul(stops[stops.len() - 1].color)
        } else {
            let mut c = premul(stops[stops.len() - 1].color);
            for w in stops.windows(2) {
                if t >= w[0].offset && t <= w[1].offset {
                    let span = w[1].offset - w[0].offset;
                    let k = if span > 1e-6 { (t - w[0].offset) / span } else { 1.0 };
                    let a = premul(w[0].color);
                    let b = premul(w[1].color);
                    c = [
                        a[0] + (b[0] - a[0]) * k,
                        a[1] + (b[1] - a[1]) * k,
                        a[2] + (b[2] - a[2]) * k,
                        a[3] + (b[3] - a[3]) * k,
                    ];
                    break;
                }
            }
            c
        };
        lut.push(color);
    }
    lut
}

fn apply_spread(t: f32, spread: SpreadMethod) -> f32 {
    match spread {
        SpreadMethod::Pad => t.clamp(0.0, 1.0),
        SpreadMethod::Repeat => t - t.floor(),
        SpreadMethod::Reflect => {
            let m = t.rem_euclid(2.0);
            if m > 1.0 {
                2.0 - m
            } else {
                m
            }
        }
    }
}

fn lut_lookup(lut: &[[f32; 4]], t: f32) -> [f32; 4] {
    let t = if t.is_finite() { t } else { 0.0 };
    let i = (t.clamp(0.0, 1.0) * (LUT_SIZE - 1) as f32 + 0.5) as usize;
    lut[i.min(LUT_SIZE - 1)]
}

impl Shader {
    fn new(paint: &Paint, object: &Transform) -> Option<Shader> {
        match paint {
            Paint::Solid(c) => Some(Shader::Solid(premul(*c))),
            Paint::LinearGradient(g) => {
                if g.stops.is_empty() {
                    return None;
                }
                let last = premul(g.stops[g.stops.len() - 1].color);
                let p0 = Point::new(g.x1, g.y1);
                let d = Point::new(g.x2 - g.x1, g.y2 - g.y1);
                let len2 = d.dot(d);
                if g.stops.len() == 1 || len2 <= 1e-12 {
                    return Some(Shader::Solid(last));
                }
                let inv = (*object * g.transform).invert()?;
                Some(Shader::Linear {
                    inv,
                    p0,
                    d,
                    inv_len2: 1.0 / len2,
                    lut: build_lut(&g.stops),
                    spread: g.spread,
                })
            }
            Paint::RadialGradient(g) => {
                if g.stops.is_empty() {
                    return None;
                }
                let last = premul(g.stops[g.stops.len() - 1].color);
                if g.stops.len() == 1 || g.r <= 1e-9 {
                    return Some(Shader::Solid(last));
                }
                let inv = (*object * g.transform).invert()?;
                let c = Point::new(g.cx, g.cy);
                let mut f = Point::new(g.fx, g.fy);
                let fr = g.fr.clamp(0.0, g.r);
                // Keep the focal point strictly inside the end circle.
                let fd = f - c;
                let max_d = (g.r - fr) * 0.999;
                if fd.length() > max_d {
                    f = c + fd.normalize().unwrap_or_default() * max_d;
                }
                Some(Shader::Radial {
                    inv,
                    c,
                    r: g.r,
                    f,
                    fr,
                    lut: build_lut(&g.stops),
                    spread: g.spread,
                })
            }
        }
    }

    #[inline]
    fn shade(&self, x: f32, y: f32) -> [f32; 4] {
        match self {
            Shader::Solid(c) => *c,
            Shader::Linear {
                inv,
                p0,
                d,
                inv_len2,
                lut,
                spread,
            } => {
                let p = inv.apply(Point::new(x, y));
                let t = (p - *p0).dot(*d) * inv_len2;
                lut_lookup(lut, apply_spread(t, *spread))
            }
            Shader::Radial {
                inv,
                c,
                r,
                f,
                fr,
                lut,
                spread,
            } => {
                let p = inv.apply(Point::new(x, y));
                // Two-point conical: find the largest t with |p - c(t)| = r(t)
                // where c(t) = f + t (c - f) and r(t) = fr + t (r - fr).
                let cd = *c - *f;
                let pd = p - *f;
                let dr = r - fr;
                let a = cd.dot(cd) - dr * dr;
                let b = pd.dot(cd) + fr * dr;
                let cc = pd.dot(pd) - fr * fr;
                let t = if a.abs() < 1e-9 {
                    if b.abs() < 1e-12 {
                        return [0.0; 4];
                    }
                    cc / (2.0 * b)
                } else {
                    let disc = b * b - a * cc;
                    if disc < 0.0 {
                        return [0.0; 4];
                    }
                    let sq = disc.sqrt();
                    let t1 = (b + sq) / a;
                    let t2 = (b - sq) / a;
                    let t = t1.max(t2);
                    if fr + t * dr >= 0.0 {
                        t
                    } else {
                        t1.min(t2)
                    }
                };
                lut_lookup(lut, apply_spread(t, *spread))
            }
        }
    }
}

/// Minimal PNG encoder using stored (uncompressed) deflate blocks.
mod png {
    fn crc_table() -> [u32; 256] {
        let mut t = [0u32; 256];
        for (n, slot) in t.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *slot = c;
        }
        t
    }

    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8], table: &[u32; 256]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc = 0xFFFF_FFFFu32;
        for &b in &out[start..] {
            crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
        }
        out.extend_from_slice(&(crc ^ 0xFFFF_FFFF).to_be_bytes());
    }

    pub(super) fn encode(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
        let table = crc_table();
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr, &table);

        let stride = width as usize * 4;
        let mut raw = Vec::with_capacity((stride + 1) * height as usize);
        for row in rgba.chunks_exact(stride.max(1)).take(height as usize) {
            raw.push(0);
            raw.extend_from_slice(row);
        }
        let mut z = vec![0x78, 0x01];
        let mut blocks = raw.chunks(65535).peekable();
        if blocks.peek().is_none() {
            z.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
        }
        while let Some(block) = blocks.next() {
            let last = blocks.peek().is_none();
            z.push(last as u8);
            let len = block.len() as u16;
            z.extend_from_slice(&len.to_le_bytes());
            z.extend_from_slice(&(!len).to_le_bytes());
            z.extend_from_slice(block);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in &raw {
            a = (a + byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());
        chunk(&mut out, b"IDAT", &z, &table);
        chunk(&mut out, b"IEND", &[], &table);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<Point> {
        vec![
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ]
    }

    #[test]
    fn exact_pixel_coverage() {
        let m = coverage(&[square(1.0, 1.0, 3.0, 3.0)], FillRule::NonZero, 4, 4).unwrap();
        let at = |x: usize, y: usize| m.data[(y - m.y) * m.w + (x - m.x)];
        assert!((at(1, 1) - 1.0).abs() < 1e-5);
        assert!((at(2, 2) - 1.0).abs() < 1e-5);
        assert!(at(3, 1).abs() < 1e-5);
    }

    #[test]
    fn half_pixel_coverage() {
        let m = coverage(&[square(0.5, 0.0, 2.0, 1.0)], FillRule::NonZero, 4, 1).unwrap();
        let at = |x: usize| m.data[x - m.x];
        assert!((at(0) - 0.5).abs() < 1e-5);
        assert!((at(1) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn evenodd_hole() {
        let polys = [square(0.0, 0.0, 6.0, 6.0), square(2.0, 2.0, 4.0, 4.0)];
        let nz = coverage(&polys, FillRule::NonZero, 6, 6).unwrap();
        let eo = coverage(&polys, FillRule::EvenOdd, 6, 6).unwrap();
        assert!((nz.data[3 * 6 + 3] - 1.0).abs() < 1e-5);
        assert!(eo.data[3 * 6 + 3].abs() < 1e-5);
    }

    #[test]
    fn offscreen_is_none() {
        assert!(coverage(&[square(-10.0, -10.0, -5.0, -5.0)], FillRule::NonZero, 4, 4).is_none());
        // Non-finite input must never panic.
        let _ = coverage(&[square(f32::NAN, 0.0, f32::INFINITY, 1.0)], FillRule::NonZero, 4, 4);
    }

    #[test]
    fn png_signature() {
        let pm = Pixmap::new(3, 2).unwrap();
        let png = pm.encode_png();
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn pixmap_limits() {
        assert!(Pixmap::new(0, 10).is_none());
        assert!(Pixmap::new(100_000, 100_000).is_none());
    }
}
