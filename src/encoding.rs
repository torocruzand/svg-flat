//! Input decoding: gzip (`.svgz`), byte-order marks, UTF-16, and the
//! single-byte encodings commonly declared by SVG files.

use crate::{ParseOptions, SvgError, inflate};
use std::borrow::Cow;

/// Windows-1252 code points for bytes 0x80..=0x9F (undefined bytes map to
/// their C1 control equivalents, as browsers do).
const WINDOWS_1252_HIGH: [u16; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x008D,
    0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A,
    0x0153, 0x009D, 0x017E, 0x0178,
];

/// Decodes raw input bytes into UTF-8 text.
///
/// Order: gzip is inflated (bounded by `max_input_bytes`), then a UTF-8 or
/// UTF-16 byte-order mark (or a BOM-less UTF-16 `<?` signature) selects the
/// encoding, else the XML declaration's `encoding` does. Unknown encodings
/// are rejected rather than guessed.
pub(crate) fn decode(data: &[u8], options: &ParseOptions) -> Result<String, SvgError> {
    let inflated;
    let bytes: &[u8] = if inflate::is_gzip(data) {
        inflated = inflate::gunzip(data, options.max_input_bytes)?;
        &inflated
    } else {
        data
    };
    if bytes.len() > options.max_input_bytes {
        return Err(SvgError::InputTooLarge {
            limit: options.max_input_bytes,
        });
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return utf8(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, false);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, true);
    }
    if bytes.starts_with(&[b'<', 0, b'?', 0]) {
        return utf16(bytes, false);
    }
    if bytes.starts_with(&[0, b'<', 0, b'?']) {
        return utf16(bytes, true);
    }
    match declared_encoding(bytes).as_deref() {
        None | Some("utf-8" | "utf8" | "us-ascii" | "ascii") => utf8(bytes),
        Some("iso-8859-1" | "latin1" | "latin-1" | "l1" | "iso8859-1" | "iso_8859-1") => {
            Ok(bytes.iter().map(|&b| b as char).collect())
        }
        Some("windows-1252" | "cp1252" | "x-cp1252") => Ok(bytes
            .iter()
            .map(|&b| match b {
                0x80..=0x9F => char::from_u32(WINDOWS_1252_HIGH[(b - 0x80) as usize] as u32).unwrap_or('\u{FFFD}'),
                _ => b as char,
            })
            .collect()),
        Some("utf-16" | "utf-16le" | "utf-16be") => Err(SvgError::InvalidEncoding),
        Some(other) => Err(SvgError::UnsupportedEncoding {
            encoding: other.chars().take(64).collect(),
        }),
    }
}

fn utf8(bytes: &[u8]) -> Result<String, SvgError> {
    match String::from_utf8_lossy(bytes) {
        Cow::Borrowed(s) => Ok(s.to_owned()),
        Cow::Owned(_) => Err(SvgError::InvalidEncoding),
    }
}

fn utf16(bytes: &[u8], big_endian: bool) -> Result<String, SvgError> {
    let (units, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(SvgError::InvalidEncoding);
    }
    let units = units.iter().map(|&u| {
        if big_endian {
            u16::from_be_bytes(u)
        } else {
            u16::from_le_bytes(u)
        }
    });
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .map_err(|_| SvgError::InvalidEncoding)
}

/// Extracts the lower-cased `encoding` pseudo-attribute of a leading XML
/// declaration (only the first 256 bytes are inspected).
fn declared_encoding(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(256)];
    let head = std::str::from_utf8(head).ok().or_else(|| {
        // The prefix may end inside a multi-byte sequence; retry on the
        // longest valid prefix.
        let valid = std::str::from_utf8(head).err()?.valid_up_to();
        std::str::from_utf8(&head[..valid]).ok()
    })?;
    let decl = head.trim_start().strip_prefix("<?xml")?;
    let decl = &decl[..decl.find("?>")?];
    let pos = decl.find("encoding")?;
    let rest = decl[pos + "encoding".len()..]
        .trim_start()
        .strip_prefix('=')?
        .trim_start();
    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let value = &rest[1..];
    let end = value.find(quote)?;
    Some(value[..end].trim().to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(b: &[u8]) -> Result<String, SvgError> {
        decode(b, &ParseOptions::default())
    }

    #[test]
    fn utf8_variants() {
        assert_eq!(dec(b"<svg/>").unwrap(), "<svg/>");
        assert_eq!(dec(b"\xEF\xBB\xBF<svg/>").unwrap(), "<svg/>");
        assert_eq!(dec(b"\xff\xfe").unwrap(), "");
        assert_eq!(dec(b"<svg>\xff</svg>"), Err(SvgError::InvalidEncoding));
    }

    #[test]
    fn utf16_variants() {
        let s = "<?xml version='1.0'?><svg>é😀</svg>";
        let le: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = s.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(dec(&le).unwrap(), s);
        assert_eq!(dec(&be).unwrap(), s);
        let mut bom = vec![0xFF, 0xFE];
        bom.extend_from_slice(&le);
        assert_eq!(dec(&bom).unwrap(), s);
        // Odd length and unpaired surrogates are errors.
        assert_eq!(dec(&le[..le.len() - 1]), Err(SvgError::InvalidEncoding));
        assert_eq!(dec(&[0xFF, 0xFE, 0x00, 0xD8, b'a', 0]), Err(SvgError::InvalidEncoding));
    }

    #[test]
    fn single_byte_encodings() {
        let latin = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><svg>\xe9</svg>";
        assert!(dec(latin).unwrap().contains('é'));
        let cp = b"<?xml version='1.0' encoding='windows-1252'?><svg>\x80</svg>";
        assert!(dec(cp).unwrap().contains('€'));
        let sj = b"<?xml version='1.0' encoding='Shift_JIS'?><svg/>";
        assert!(matches!(dec(sj), Err(SvgError::UnsupportedEncoding { .. })));
    }
}
