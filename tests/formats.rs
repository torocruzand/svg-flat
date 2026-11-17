//! Input formats: `.svgz` (gzip), text encodings, and decompression attacks.

use std::time::{Duration, Instant};
use svg4rust::{Color, ParseOptions, SvgDocument, SvgError};

const SVG: &[u8] = include_bytes!("data/settings.svg");
const SVGZ: &[u8] = include_bytes!("data/settings.svgz");
const BOMB: &[u8] = include_bytes!("data/bomb.svgz");

#[test]
fn svgz_renders_identically_to_svg() {
    let a = SvgDocument::from_bytes(SVG).unwrap().render_rgba(48, 48, Color::BLACK);
    let b = SvgDocument::from_bytes(SVGZ).unwrap().render_rgba(48, 48, Color::BLACK);
    assert_eq!(a, b);
    assert!(a.data().iter().any(|&v| v != 0));
}

#[test]
fn zip_bomb_is_rejected_quickly() {
    let t = Instant::now();
    let err = SvgDocument::from_bytes(BOMB).unwrap_err();
    assert!(matches!(err, SvgError::InputTooLarge { .. }), "{err:?}");
    assert!(t.elapsed() < Duration::from_secs(10));
    // A tighter limit stops even earlier.
    let opts = ParseOptions {
        max_input_bytes: 4096,
        ..ParseOptions::default()
    };
    assert_eq!(
        SvgDocument::from_bytes_with_options(BOMB, &opts).unwrap_err(),
        SvgError::InputTooLarge { limit: 4096 }
    );
}

#[test]
fn corrupted_svgz_never_panics() {
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    let mut rnd = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut errors = 0;
    for i in 0..4000 {
        let mut m = SVGZ.to_vec();
        match i % 3 {
            0 => {
                let p = (rnd() as usize) % m.len();
                m[p] ^= 1 << (rnd() % 8);
            }
            1 => m.truncate((rnd() as usize) % m.len()),
            _ => {
                for _ in 0..4 {
                    let p = 10 + (rnd() as usize) % (m.len() - 10);
                    m[p] = rnd() as u8;
                }
            }
        }
        if SvgDocument::from_bytes(&m).is_err() {
            errors += 1;
        }
    }
    // Almost every corruption must be caught (CRC-32 verification).
    assert!(errors > 3900, "{errors}");
}

#[test]
fn gzip_with_header_fields_and_multiple_members() {
    // FNAME + FCOMMENT + FEXTRA + FHCRC flags, followed by a second member.
    fn member(payload: &[u8], flags: u8) -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 8, flags, 0, 0, 0, 0, 0, 3];
        if flags & 0x04 != 0 {
            out.extend_from_slice(&[3, 0, b'a', b'b', b'c']);
        }
        if flags & 0x08 != 0 {
            out.extend_from_slice(b"name.svg\0");
        }
        if flags & 0x10 != 0 {
            out.extend_from_slice(b"comment\0");
        }
        if flags & 0x02 != 0 {
            out.extend_from_slice(&[0, 0]);
        }
        // Stored deflate block.
        out.push(1);
        out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(payload.len() as u16)).to_le_bytes());
        out.extend_from_slice(payload);
        let crc = {
            let mut c = 0xFFFF_FFFFu32;
            for &b in payload {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
            }
            c ^ 0xFFFF_FFFF
        };
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out
    }
    let mut data = member(b"<svg viewBox='0 0 1 1'><rect ", 0x1E);
    data.extend(member(b"width='1' height='1'/></svg>", 0));
    let pm = SvgDocument::from_bytes(&data).unwrap().render_rgba(2, 2, Color::BLACK);
    assert_eq!(pm.pixel(1, 1).unwrap().a, 255);
    // Reserved flag bits are rejected.
    assert!(SvgDocument::from_bytes(&member(b"<svg/>", 0x20)).is_err());
    // Trailing garbage is rejected; trailing zero padding is accepted.
    let mut padded = member(b"<svg/>", 0);
    padded.extend_from_slice(&[0, 0, 0]);
    assert!(SvgDocument::from_bytes(&padded).is_ok());
    let mut junk = member(b"<svg/>", 0);
    junk.extend_from_slice(b"xyz");
    assert!(SvgDocument::from_bytes(&junk).is_err());
}

#[test]
fn utf16_documents() {
    let svg = "<?xml version=\"1.0\" encoding=\"UTF-16\"?><svg viewBox='0 0 1 1'><rect width='1' height='1'/></svg>";
    let mut le = vec![0xFF, 0xFE];
    le.extend(svg.encode_utf16().flat_map(u16::to_le_bytes));
    let pm = SvgDocument::from_bytes(&le).unwrap().render_rgba(1, 1, Color::BLACK);
    assert_eq!(pm.pixel(0, 0).unwrap().a, 255);
}
