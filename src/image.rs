//! Embedded images: `data:` URI parsing, base64 and a hardened PNG decoder.
//!
//! Only `data:` URIs are ever decoded; nothing is fetched. The PNG decoder
//! supports every color type and bit depth, palettes with `tRNS`, and Adam7
//! interlacing. Dimensions are capped ([`MAX_IMAGE_PIXELS`]), the zlib
//! stream is inflated with an output limit equal to the exact expected size,
//! and every chunk CRC is verified.

use crate::inflate;
use crate::raster::Pixmap;

/// Maximum decoded image size in pixels (4096 × 4096).
pub const MAX_IMAGE_PIXELS: u64 = 4096 * 4096;

/// A parsed `data:` URI.
pub(crate) struct DataUri {
    pub mime: String,
    pub data: Vec<u8>,
}

/// Parses `data:[<mime>][;charset=…][;base64],<data>`. Percent-encoded
/// (non-base64) payloads are decoded too. `limit` bounds the decoded size.
pub(crate) fn parse_data_uri(uri: &str, limit: usize) -> Option<DataUri> {
    let rest = uri.trim().strip_prefix("data:")?;
    let comma = rest.find(',')?;
    let (meta, payload) = (&rest[..comma], &rest[comma + 1..]);
    let mut parts = meta.split(';');
    let mime = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let base64 = parts.any(|p| p.trim().eq_ignore_ascii_case("base64"));
    let data = if base64 {
        decode_base64(payload, limit)?
    } else {
        percent_decode(payload, limit)?
    };
    Some(DataUri {
        mime: if mime.is_empty() { "text/plain".into() } else { mime },
        data,
    })
}

fn percent_decode(s: &str, limit: usize) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len().min(limit));
    let mut i = 0;
    while i < b.len() {
        if out.len() >= limit {
            return None;
        }
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(out)
}

/// Decodes standard or URL-safe base64; whitespace is ignored, padding is
/// optional. Returns `None` on invalid characters or if `limit` is exceeded.
pub(crate) fn decode_base64(s: &str, limit: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((s.len() / 4 * 3).min(limit));
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut padding = false;
    for &c in s.as_bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                padding = true;
                continue;
            }
            b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' => continue,
            _ => return None,
        };
        if padding {
            return None; // data after padding
        }
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            if out.len() >= limit {
                return None;
            }
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn crc32(chunks: &[&[u8]]) -> u32 {
    let mut table = [0u32; 256];
    for (n, slot) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for data in chunks {
        for &b in *data {
            crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
        }
    }
    crc ^ 0xFFFF_FFFF
}

/// Adam7 passes: (x start, y start, x step, y step).
const ADAM7: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

/// Decodes a PNG into a straight-alpha RGBA pixmap. Returns `None` for
/// malformed, unsupported or oversized images.
#[must_use]
pub fn decode_png(data: &[u8]) -> Option<Pixmap> {
    decode_png_within(data, usize::MAX).ok()
}

/// Why [`decode_png_within`] produced no image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PngError {
    /// Malformed, unsupported or over [`MAX_IMAGE_PIXELS`]: no budget
    /// would ever decode it.
    Invalid,
    /// Valid so far, but decoding needs more than the byte budget allowed.
    OverBudget,
}

/// The bytes decoding a `w` × `h` PNG allocates at its peak: the RGBA
/// output plus the inflated scanlines (`raw_bytes`), which are alive at the
/// same time.
pub(crate) fn decode_cost(w: usize, h: usize, raw_bytes: usize) -> usize {
    w.saturating_mul(h).saturating_mul(4).saturating_add(raw_bytes)
}

/// Like [`decode_png`], but refuses (before inflating anything) an image
/// whose IHDR-declared size needs more than `max_bytes` (see
/// [`decode_cost`]). The size is known from the header, so a hostile file
/// costs only its compressed bytes when it is refused.
pub(crate) fn decode_png_within(data: &[u8], max_bytes: usize) -> Result<Pixmap, PngError> {
    decode_png_inner(data, max_bytes).ok_or(PngError::Invalid)?
}

/// `None` when invalid; `Some(Err(OverBudget))` when refused for budget.
fn decode_png_inner(data: &[u8], max_bytes: usize) -> Option<Result<Pixmap, PngError>> {
    const SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut rest = data.strip_prefix(&SIG)?;
    let mut ihdr: Option<(u32, u32, u8, u8, u8)> = None;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    loop {
        if rest.len() < 12 {
            return None;
        }
        let len = be32(rest) as usize;
        let kind = &rest[4..8];
        let body = rest.get(8..8usize.checked_add(len)?)?;
        let crc = rest.get(8 + len..12 + len)?;
        if crc32(&[kind, body]) != be32(crc) {
            return None;
        }
        match kind {
            b"IHDR" => {
                if body.len() != 13 || ihdr.is_some() {
                    return None;
                }
                let (w, h) = (be32(&body[0..4]), be32(&body[4..8]));
                let (depth, color, interlace) = (body[8], body[9], body[12]);
                if body[10] != 0 || body[11] != 0 || interlace > 1 {
                    return None;
                }
                ihdr = Some((w, h, depth, color, interlace));
            }
            b"PLTE" => {
                if body.len() % 3 != 0 || body.len() > 768 {
                    return None;
                }
                palette = body.as_chunks::<3>().0.to_vec();
            }
            b"tRNS" => trns = body.to_vec(),
            b"IDAT" => {
                if idat.len().saturating_add(body.len()) > data.len() {
                    return None;
                }
                idat.extend_from_slice(body);
            }
            b"IEND" => break,
            _ => {
                // Unknown critical chunks (uppercase first letter) are fatal.
                if kind[0].is_ascii_uppercase() {
                    return None;
                }
            }
        }
        rest = &rest[12 + len..];
    }
    let (w, h, depth, color, interlace) = ihdr?;
    let (w, h) = (w as usize, h as usize);
    if w == 0 || h == 0 || (w as u64) * (h as u64) > MAX_IMAGE_PIXELS {
        return None;
    }
    let channels = match (color, depth) {
        (0, 1 | 2 | 4 | 8 | 16) => 1,
        (2, 8 | 16) => 3,
        (3, 1 | 2 | 4 | 8) => 1,
        (4, 8 | 16) => 2,
        (6, 8 | 16) => 4,
        _ => return None,
    };
    if color == 3 && palette.is_empty() {
        return None;
    }
    let bits_pp = channels * depth as usize;
    let row_bytes = |width: usize| (width * bits_pp).div_ceil(8);
    let passes: Vec<(usize, usize, usize, usize, usize, usize)> = if interlace == 1 {
        ADAM7
            .iter()
            .map(|&(x0, y0, dx, dy)| {
                let pw = (w.saturating_sub(x0)).div_ceil(dx);
                let ph = (h.saturating_sub(y0)).div_ceil(dy);
                (x0, y0, dx, dy, pw, ph)
            })
            .collect()
    } else {
        vec![(0, 0, 1, 1, w, h)]
    };
    let expected: usize = passes
        .iter()
        .filter(|p| p.4 > 0 && p.5 > 0)
        .map(|p| p.5 * (1 + row_bytes(p.4)))
        .sum();
    if decode_cost(w, h, expected) > max_bytes {
        return Some(Err(PngError::OverBudget));
    }
    let raw = inflate::unzlib(&idat, expected).ok()?;
    if raw.len() != expected {
        return None;
    }

    let bpp = bits_pp.div_ceil(8).max(1);
    let mut out = vec![0u8; w * h * 4];
    let mut offset = 0usize;
    for &(x0, y0, dx, dy, pw, ph) in &passes {
        if pw == 0 || ph == 0 {
            continue;
        }
        let rb = row_bytes(pw);
        let mut prev = vec![0u8; rb];
        let mut cur = vec![0u8; rb];
        for py in 0..ph {
            let filter = raw[offset];
            cur.copy_from_slice(&raw[offset + 1..offset + 1 + rb]);
            offset += 1 + rb;
            unfilter(filter, &mut cur, &prev, bpp)?;
            for px in 0..pw {
                let rgba = sample(&cur, px, depth, color, &palette, &trns);
                let (x, y) = (x0 + px * dx, y0 + py * dy);
                let o = (y * w + x) * 4;
                out[o..o + 4].copy_from_slice(&rgba);
            }
            core::mem::swap(&mut prev, &mut cur);
        }
    }
    Pixmap::from_rgba(w as u32, h as u32, out).map(Ok)
}

fn unfilter(filter: u8, cur: &mut [u8], prev: &[u8], bpp: usize) -> Option<()> {
    match filter {
        0 => {}
        1 => {
            for i in bpp..cur.len() {
                cur[i] = cur[i].wrapping_add(cur[i - bpp]);
            }
        }
        2 => {
            for (c, &p) in cur.iter_mut().zip(prev) {
                *c = c.wrapping_add(p);
            }
        }
        3 => {
            for i in 0..cur.len() {
                let left = if i >= bpp { cur[i - bpp] as u16 } else { 0 };
                cur[i] = cur[i].wrapping_add(((left + prev[i] as u16) / 2) as u8);
            }
        }
        4 => {
            for i in 0..cur.len() {
                let a = if i >= bpp { cur[i - bpp] as i16 } else { 0 };
                let b = prev[i] as i16;
                let c = if i >= bpp { prev[i - bpp] as i16 } else { 0 };
                let p = a + b - c;
                let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                let pred = if pa <= pb && pa <= pc {
                    a
                } else if pb <= pc {
                    b
                } else {
                    c
                };
                cur[i] = cur[i].wrapping_add(pred as u8);
            }
        }
        _ => return None,
    }
    Some(())
}

/// Reads pixel `x` of an unfiltered scanline as straight RGBA8.
fn sample(row: &[u8], x: usize, depth: u8, color: u8, palette: &[[u8; 3]], trns: &[u8]) -> [u8; 4] {
    let get_bits = |index: usize| -> u16 {
        // `index`-th sample of `depth` bits.
        match depth {
            16 => u16::from_be_bytes([row[index * 2], row[index * 2 + 1]]),
            8 => row[index] as u16,
            d => {
                let d = d as usize;
                let bit = index * d;
                let byte = row[bit / 8];
                let shift = 8 - d - (bit % 8);
                ((byte >> shift) & ((1u8 << d) - 1)) as u16
            }
        }
    };
    let to8 = |v: u16| -> u8 {
        match depth {
            16 => (v >> 8) as u8,
            8 => v as u8,
            d => ((v as u32 * 255) / ((1u32 << d) - 1)) as u8,
        }
    };
    let trns16 = |i: usize| trns.get(i * 2..i * 2 + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    match color {
        0 => {
            let v = get_bits(x);
            let g = to8(v);
            let a = if trns16(0) == Some(v) { 0 } else { 255 };
            [g, g, g, a]
        }
        2 => {
            let (r, g, b) = (get_bits(x * 3), get_bits(x * 3 + 1), get_bits(x * 3 + 2));
            let transparent = trns16(0) == Some(r) && trns16(1) == Some(g) && trns16(2) == Some(b);
            [to8(r), to8(g), to8(b), if transparent { 0 } else { 255 }]
        }
        3 => {
            let i = get_bits(x) as usize;
            let [r, g, b] = palette.get(i).copied().unwrap_or([0, 0, 0]);
            [r, g, b, trns.get(i).copied().unwrap_or(255)]
        }
        4 => {
            let g = to8(get_bits(x * 2));
            [g, g, g, to8(get_bits(x * 2 + 1))]
        }
        _ => [
            to8(get_bits(x * 4)),
            to8(get_bits(x * 4 + 1)),
            to8(get_bits(x * 4 + 2)),
            to8(get_bits(x * 4 + 3)),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_and_data_uris() {
        assert_eq!(decode_base64("aGVsbG8=", 100).unwrap(), b"hello");
        assert_eq!(decode_base64("aGVs\nbG8", 100).unwrap(), b"hello");
        assert!(decode_base64("aGVsbG8=x", 100).is_none());
        assert!(decode_base64("a*b", 100).is_none());
        assert!(decode_base64("aGVsbG8=", 3).is_none());
        let d = parse_data_uri("data:image/png;base64,aGk=", 100).unwrap();
        assert_eq!((d.mime.as_str(), d.data.as_slice()), ("image/png", &b"hi"[..]));
        let d = parse_data_uri("data:image/svg+xml;utf8,%3Csvg%2F%3E", 100).unwrap();
        assert_eq!(d.data, b"<svg/>");
        assert!(parse_data_uri("http://x/y.png", 100).is_none());
    }

    #[test]
    fn png_roundtrip_with_our_encoder() {
        // Our own (stored-deflate) encoder produces valid PNGs.
        let mut data = Vec::new();
        for i in 0..(5 * 3) {
            data.extend_from_slice(&[i as u8 * 10, 255 - i as u8, 7, 200]);
        }
        let pm = Pixmap::from_rgba(5, 3, data).unwrap();
        let back = decode_png(&pm.encode_png()).unwrap();
        assert_eq!(back, pm);
    }

    #[test]
    fn png_rejects_corruption() {
        let pm = Pixmap::from_rgba(2, 2, vec![255; 16]).unwrap();
        let png = pm.encode_png();
        // A sample of the offsets under Miri, which is ~1000x slower.
        for i in (0..png.len()).step_by(if cfg!(miri) { 5 } else { 1 }) {
            let mut m = png.clone();
            m[i] ^= 0x41;
            let _ = decode_png(&m);
            let _ = decode_png(&png[..i]);
        }
        assert!(decode_png(b"not a png").is_none());
    }

    /// Builds a PNG from IHDR fields, raw (filter-byte-prefixed) scanlines
    /// stored uncompressed in zlib, and extra chunks placed before IDAT.
    fn png(w: u32, h: u32, depth: u8, color: u8, raw: &[u8], extra: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out.extend_from_slice(&crc32(&[kind, body]).to_be_bytes());
        }
        let mut zlib = vec![0x78, 0x01];
        let blocks: Vec<&[u8]> = raw.chunks(0xffff).collect();
        for (n, block) in blocks.iter().enumerate() {
            zlib.push(u8::from(n + 1 == blocks.len()));
            let len = block.len() as u16;
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(block);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &x in raw {
            a = (a + u32::from(x)) % 65521;
            b = (b + a) % 65521;
        }
        zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = [0u8; 13];
        ihdr[..4].copy_from_slice(&w.to_be_bytes());
        ihdr[4..8].copy_from_slice(&h.to_be_bytes());
        ihdr[8] = depth;
        ihdr[9] = color;
        chunk(&mut out, b"IHDR", &ihdr);
        for (kind, body) in extra {
            chunk(&mut out, kind, body);
        }
        chunk(&mut out, b"IDAT", &zlib);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn png_builder_round_trips() {
        let pm = decode_png(&png(1, 1, 8, 0, &[0, 77], &[])).unwrap();
        assert_eq!(pm.data(), &[77, 77, 77, 255]);
    }

    #[test]
    fn png_header_fields_are_validated() {
        let valid = png(1, 1, 8, 0, &[0, 0], &[]);
        assert!(decode_png(&valid).is_some());
        // IHDR body offsets 10..13: compression, filter, interlace methods.
        for (offset, value) in [(10, 1), (11, 1), (12, 2)] {
            let mut ihdr = valid[16..29].to_vec();
            ihdr[offset] = value;
            let mut bad = valid.clone();
            bad[16..29].copy_from_slice(&ihdr);
            bad[29..33].copy_from_slice(&crc32(&[b"IHDR", &ihdr]).to_be_bytes());
            assert!(decode_png(&bad).is_none(), "IHDR byte {offset}");
        }
        // A second IHDR, zero dimensions, a malformed palette.
        let ihdr = &valid[16..29];
        assert!(decode_png(&png(1, 1, 8, 0, &[0, 0], &[(b"IHDR", ihdr)])).is_none());
        assert!(decode_png(&png(0, 1, 8, 0, &[], &[])).is_none());
        assert!(decode_png(&png(1, 0, 8, 0, &[], &[])).is_none());
        assert!(decode_png(&png(1, 1, 8, 0, &[0, 0], &[(b"PLTE", &[1, 2, 3, 4])])).is_none());
        assert!(decode_png(&png(1, 1, 8, 0, &[0, 0], &[(b"PLTE", &[0; 771])])).is_none());
    }

    #[test]
    fn png_low_bit_depths_scale_to_full_range() {
        // 2-bit grey: samples 0, 1, 2, 3 in one byte.
        let pm = decode_png(&png(4, 1, 2, 0, &[0, 0b00_01_10_11], &[])).unwrap();
        let greys: Vec<u8> = pm.data().chunks(4).map(|p| p[0]).collect();
        assert_eq!(greys, [0, 85, 170, 255]);
        // 4-bit grey: 0x5 and 0xf.
        let pm = decode_png(&png(2, 1, 4, 0, &[0, 0x5f], &[])).unwrap();
        assert_eq!((pm.data()[0], pm.data()[4]), (85, 255));
    }

    #[test]
    fn png_sixteen_bit_samples_use_the_high_byte() {
        let pm = decode_png(&png(3, 1, 16, 0, &[0, 0x12, 0x34, 0xab, 0xcd, 0xff, 0x00], &[])).unwrap();
        let greys: Vec<u8> = pm.data().chunks(4).map(|p| p[0]).collect();
        assert_eq!(greys, [0x12, 0xab, 0xff]);
    }

    #[test]
    fn png_rgb_color_key_matches_all_three_channels() {
        let row = [0, 1, 2, 3, 9, 2, 3, 1, 9, 3, 1, 2, 9];
        let key: &[u8] = &[0, 1, 0, 2, 0, 3];
        let pm = decode_png(&png(4, 1, 8, 2, &row, &[(b"tRNS", key)])).unwrap();
        let alphas: Vec<u8> = pm.data().chunks(4).map(|p| p[3]).collect();
        assert_eq!(alphas, [0, 255, 255, 255]);
    }

    #[test]
    #[cfg_attr(miri, ignore = "decodes megapixel images")]
    fn png_pixel_limit_is_exact() {
        // 1-bit grey keeps the raw data small: (1 + 512) bytes per row.
        let raw = |w: usize, h: usize| vec![0u8; (1 + w.div_ceil(8)) * h];
        assert!(decode_png(&png(4096, 4096, 1, 0, &raw(4096, 4096), &[])).is_some());
        assert!(decode_png(&png(4097, 4096, 1, 0, &raw(4097, 4096), &[])).is_none());
        assert!(decode_png(&png(100_000, 100_000, 1, 0, &raw(1, 1), &[])).is_none());
    }

    #[test]
    fn png_budget_is_checked_before_inflating() {
        // 64 x 64 1-bit grey: 16 KiB of RGBA plus 64 * 9 raw bytes.
        let raw = vec![0u8; 64 * 9];
        let file = png(64, 64, 1, 0, &raw, &[]);
        let cost = decode_cost(64, 64, raw.len());
        assert_eq!(cost, 64 * 64 * 4 + 64 * 9);
        assert!(decode_png_within(&file, cost).is_ok());
        assert_eq!(decode_png_within(&file, cost - 1).err(), Some(PngError::OverBudget));
        // A truncated zlib stream is refused for budget without inflating:
        // the header alone decides.
        let mut broken = png(64, 64, 1, 0, &[], &[]);
        assert_eq!(decode_png_within(&broken, 1).err(), Some(PngError::OverBudget));
        assert_eq!(decode_png_within(&broken, usize::MAX).err(), Some(PngError::Invalid));
        broken.truncate(8);
        assert_eq!(decode_png_within(&broken, 1).err(), Some(PngError::Invalid));
    }
}

/// Kani model-checking proofs (`cargo kani`). See `docs/verification.md`.
#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// `sample` never reads out of bounds for any valid (color type, bit
    /// depth), any pixel of a row sized as `decode_png` sizes it (widths up
    /// to 3), and palettes / `tRNS` chunks of any length up to 4.
    #[kani::proof]
    fn sample_in_bounds() {
        let color: u8 = kani::any();
        let depth: u8 = kani::any();
        let channels = match (color, depth) {
            (0, 1 | 2 | 4 | 8 | 16) => 1,
            (2, 8 | 16) => 3,
            (3, 1 | 2 | 4 | 8) => 1,
            (4, 8 | 16) => 2,
            (6, 8 | 16) => 4,
            _ => return,
        };
        let width: usize = kani::any_where(|&w| (1..=3).contains(&w));
        let x: usize = kani::any_where(|&x| x < width);
        let row_bytes = (width * channels * depth as usize).div_ceil(8);
        let row: [u8; 24] = kani::any();
        let palette: [[u8; 3]; 4] = kani::any();
        let trns: [u8; 4] = kani::any();
        let (np, nt): (usize, usize) = (kani::any_where(|&n| n <= 4), kani::any_where(|&n| n <= 4));
        let _ = sample(&row[..row_bytes], x, depth, color, &palette[..np], &trns[..nt]);
    }

    /// Every PNG filter stays in bounds when the previous row has the same
    /// length (as `decode_png` guarantees), for rows up to 6 bytes.
    #[kani::proof]
    #[kani::unwind(8)]
    fn unfilter_in_bounds() {
        let len: usize = kani::any_where(|&n| n <= 6);
        let bpp: usize = kani::any_where(|&n| (1..=8).contains(&n));
        let mut cur: [u8; 6] = kani::any();
        let prev: [u8; 6] = kani::any();
        let _ = unfilter(kani::any(), &mut cur[..len], &prev[..len], bpp);
    }
}
