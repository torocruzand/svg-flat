//! Hardened DEFLATE (RFC 1951) decoder with gzip (RFC 1952) and zlib
//! (RFC 1950) wrappers, used to read `.svgz` files.
//!
//! Security properties:
//! * The output size is capped (zip-bomb protection); decoding stops as soon
//!   as the cap would be exceeded.
//! * Huffman tables are validated (over-subscribed and incomplete codes are
//!   rejected, except the single-code case RFC 1951 permits).
//! * Back-references beyond the start of the output, reserved block types,
//!   reserved symbols and truncated input are errors.
//! * gzip CRC-32 / ISIZE and zlib Adler-32 checksums are verified.
//! * Decoding is iterative with no recursion and no unchecked arithmetic.
//!
//! The decoder follows the structure of Mark Adler's public-domain `puff`
//! reference implementation (canonical Huffman decoding by code length).

use crate::SvgError;

const MAX_BITS: usize = 15;
const MAX_LIT_CODES: usize = 286;
const MAX_DIST_CODES: usize = 30;
const FIXED_LIT_CODES: usize = 288;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
];
const CLEN_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

fn err(message: &'static str) -> SvgError {
    SvgError::Decompress { message }
}

/// Returns `true` if `data` starts with the gzip magic bytes.
pub(crate) fn is_gzip(data: &[u8]) -> bool {
    data.starts_with(&[0x1f, 0x8b])
}

/// LSB-first bit reader over a byte slice.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_cnt: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Bits {
            data,
            pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    /// Reads `need` (≤ 16) bits.
    fn bits(&mut self, need: u32) -> Result<u32, SvgError> {
        while self.bit_cnt < need {
            let &b = self
                .data
                .get(self.pos)
                .ok_or_else(|| err("unexpected end of compressed data"))?;
            self.pos += 1;
            self.bit_buf |= (b as u32) << self.bit_cnt;
            self.bit_cnt += 8;
        }
        let v = self.bit_buf & ((1u32 << need) - 1);
        self.bit_buf >>= need;
        self.bit_cnt -= need;
        Ok(v)
    }

    /// Discards bits up to the next byte boundary.
    fn align(&mut self) {
        self.bit_buf = 0;
        self.bit_cnt = 0;
    }

    fn byte(&mut self) -> Result<u8, SvgError> {
        let &b = self
            .data
            .get(self.pos)
            .ok_or_else(|| err("unexpected end of compressed data"))?;
        self.pos += 1;
        Ok(b)
    }
}

/// A canonical Huffman code: number of codes per length and symbols
/// ordered by code.
struct Huffman {
    count: [u16; MAX_BITS + 1],
    symbol: Vec<u16>,
}

impl Huffman {
    /// Builds a code from code lengths. Returns the table and the number of
    /// unused codes (`0` = complete); over-subscribed codes are errors.
    fn new(lengths: &[u8]) -> Result<(Huffman, i32), SvgError> {
        let mut count = [0u16; MAX_BITS + 1];
        for &l in lengths {
            count[l as usize] += 1;
        }
        if count[0] as usize == lengths.len() {
            return Ok((
                Huffman {
                    count,
                    symbol: Vec::new(),
                },
                0,
            ));
        }
        let mut left: i32 = 1;
        for &c in &count[1..] {
            left <<= 1;
            left -= c as i32;
            if left < 0 {
                return Err(err("over-subscribed Huffman code"));
            }
        }
        let mut offs = [0u16; MAX_BITS + 1];
        for len in 1..MAX_BITS {
            offs[len + 1] = offs[len] + count[len];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                let slot = &mut offs[l as usize];
                symbol[*slot as usize] = sym as u16;
                *slot += 1;
            }
        }
        Ok((Huffman { count, symbol }, left))
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, SvgError> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..=MAX_BITS {
            code |= bits.bits(1)? as i32;
            let count = self.count[len] as i32;
            if code - count < first {
                return self
                    .symbol
                    .get((index + (code - first)) as usize)
                    .copied()
                    .ok_or_else(|| err("invalid Huffman code"));
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(err("invalid Huffman code"))
    }
}

struct Inflater<'a> {
    bits: Bits<'a>,
    out: Vec<u8>,
    limit: usize,
}

impl Inflater<'_> {
    fn push(&mut self, b: u8) -> Result<(), SvgError> {
        if self.out.len() >= self.limit {
            return Err(SvgError::InputTooLarge { limit: self.limit });
        }
        self.out.push(b);
        Ok(())
    }

    fn stored(&mut self) -> Result<(), SvgError> {
        self.bits.align();
        let len = u16::from_le_bytes([self.bits.byte()?, self.bits.byte()?]);
        let nlen = u16::from_le_bytes([self.bits.byte()?, self.bits.byte()?]);
        if len != !nlen {
            return Err(err("stored block length check failed"));
        }
        for _ in 0..len {
            let b = self.bits.byte()?;
            self.push(b)?;
        }
        Ok(())
    }

    fn codes(&mut self, lit: &Huffman, dist: &Huffman) -> Result<(), SvgError> {
        loop {
            let sym = lit.decode(&mut self.bits)? as usize;
            if sym < 256 {
                self.push(sym as u8)?;
            } else if sym == 256 {
                return Ok(());
            } else {
                let i = sym - 257;
                let (&base, &extra) = LEN_BASE
                    .get(i)
                    .zip(LEN_EXTRA.get(i))
                    .ok_or_else(|| err("invalid length symbol"))?;
                let len = base as usize + self.bits.bits(extra as u32)? as usize;
                let d = dist.decode(&mut self.bits)? as usize;
                let (&dbase, &dextra) = DIST_BASE
                    .get(d)
                    .zip(DIST_EXTRA.get(d))
                    .ok_or_else(|| err("invalid distance symbol"))?;
                let distance = dbase as usize + self.bits.bits(dextra as u32)? as usize;
                if distance > self.out.len() {
                    return Err(err("distance too far back"));
                }
                if self.out.len().saturating_add(len) > self.limit {
                    return Err(SvgError::InputTooLarge { limit: self.limit });
                }
                let start = self.out.len() - distance;
                for k in 0..len {
                    let b = self.out[start + k];
                    self.out.push(b);
                }
            }
        }
    }

    fn fixed(&mut self) -> Result<(), SvgError> {
        let mut lengths = [0u8; FIXED_LIT_CODES];
        for (i, l) in lengths.iter_mut().enumerate() {
            *l = match i {
                0..=143 => 8,
                144..=255 => 9,
                256..=279 => 7,
                _ => 8,
            };
        }
        let (lit, _) = Huffman::new(&lengths)?;
        let (dist, _) = Huffman::new(&[5u8; MAX_DIST_CODES])?;
        self.codes(&lit, &dist)
    }

    fn dynamic(&mut self) -> Result<(), SvgError> {
        let nlen = self.bits.bits(5)? as usize + 257;
        let ndist = self.bits.bits(5)? as usize + 1;
        let ncode = self.bits.bits(4)? as usize + 4;
        if nlen > MAX_LIT_CODES || ndist > MAX_DIST_CODES {
            return Err(err("bad dynamic block counts"));
        }
        let mut clen = [0u8; 19];
        for &idx in CLEN_ORDER.iter().take(ncode) {
            clen[idx] = self.bits.bits(3)? as u8;
        }
        let (lencode, left) = Huffman::new(&clen)?;
        if left != 0 {
            return Err(err("incomplete code-length code"));
        }
        let mut lengths = [0u8; MAX_LIT_CODES + MAX_DIST_CODES];
        let total = nlen + ndist;
        let mut i = 0;
        while i < total {
            let sym = lencode.decode(&mut self.bits)?;
            if sym < 16 {
                lengths[i] = sym as u8;
                i += 1;
                continue;
            }
            let (value, repeat) = match sym {
                16 => {
                    let prev = *lengths
                        .get(i.wrapping_sub(1))
                        .filter(|_| i > 0)
                        .ok_or_else(|| err("repeat with no previous length"))?;
                    (prev, 3 + self.bits.bits(2)? as usize)
                }
                17 => (0, 3 + self.bits.bits(3)? as usize),
                _ => (0, 11 + self.bits.bits(7)? as usize),
            };
            if i + repeat > total {
                return Err(err("too many code lengths"));
            }
            lengths[i..i + repeat].fill(value);
            i += repeat;
        }
        if lengths[256] == 0 {
            return Err(err("missing end-of-block code"));
        }
        let (lit, left) = Huffman::new(&lengths[..nlen])?;
        // Incomplete codes are only allowed for a single length-1 code.
        if left > 0 && nlen as u16 != lit.count[0] + lit.count[1] {
            return Err(err("incomplete literal/length code"));
        }
        let (dist, left) = Huffman::new(&lengths[nlen..total])?;
        if left > 0 && ndist as u16 != dist.count[0] + dist.count[1] {
            return Err(err("incomplete distance code"));
        }
        self.codes(&lit, &dist)
    }
}

/// Decodes a raw DEFLATE stream. Returns the output and the number of input
/// bytes consumed.
pub(crate) fn inflate(data: &[u8], limit: usize) -> Result<(Vec<u8>, usize), SvgError> {
    let mut inf = Inflater {
        bits: Bits::new(data),
        out: Vec::with_capacity(data.len().saturating_mul(4).min(limit).min(1 << 24)),
        limit,
    };
    loop {
        let last = inf.bits.bits(1)?;
        match inf.bits.bits(2)? {
            0 => inf.stored()?,
            1 => inf.fixed()?,
            2 => inf.dynamic()?,
            _ => return Err(err("reserved block type")),
        }
        if last == 1 {
            break;
        }
    }
    let consumed = inf.bits.pos;
    Ok((inf.out, consumed))
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, slot) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

fn take<'a>(data: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], SvgError> {
    let end = pos
        .checked_add(n)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| err("truncated gzip header"))?;
    let s = &data[*pos..end];
    *pos = end;
    Ok(s)
}

/// Decodes one or more concatenated gzip members.
pub(crate) fn gunzip(data: &[u8], limit: usize) -> Result<Vec<u8>, SvgError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let h = take(data, &mut pos, 10)?;
        if h[0] != 0x1f || h[1] != 0x8b || h[2] != 8 {
            return Err(err("not a gzip deflate stream"));
        }
        let flags = h[3];
        if flags & 0xE0 != 0 {
            return Err(err("reserved gzip flags set"));
        }
        if flags & 0x04 != 0 {
            let x = take(data, &mut pos, 2)?;
            let xlen = u16::from_le_bytes([x[0], x[1]]) as usize;
            take(data, &mut pos, xlen)?;
        }
        for flag in [0x08u8, 0x10] {
            if flags & flag != 0 {
                let rest = data.get(pos..).unwrap_or_default();
                let nul = rest
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or_else(|| err("unterminated gzip string"))?;
                pos += nul + 1;
            }
        }
        if flags & 0x02 != 0 {
            take(data, &mut pos, 2)?;
        }
        let remaining_limit = limit.saturating_sub(out.len());
        let (member, used) = inflate(data.get(pos..).unwrap_or_default(), remaining_limit)?;
        pos += used;
        let t = take(data, &mut pos, 8)?;
        let crc = u32::from_le_bytes([t[0], t[1], t[2], t[3]]);
        let isize = u32::from_le_bytes([t[4], t[5], t[6], t[7]]);
        if crc != crc32(&member) || isize != member.len() as u32 {
            return Err(err("gzip checksum mismatch"));
        }
        out.extend_from_slice(&member);
        // Further members, or trailing zero padding.
        let rest = data.get(pos..).unwrap_or_default();
        if rest.is_empty() || rest.iter().all(|&b| b == 0) {
            return Ok(out);
        }
        if !is_gzip(rest) {
            return Err(err("trailing garbage after gzip stream"));
        }
    }
}

/// Decodes a zlib stream.
pub(crate) fn unzlib(data: &[u8], limit: usize) -> Result<Vec<u8>, SvgError> {
    let (&cmf, &flg) = data
        .first()
        .zip(data.get(1))
        .ok_or_else(|| err("truncated zlib header"))?;
    if cmf & 0x0F != 8 || cmf >> 4 > 7 || !(cmf as u16 * 256 + flg as u16).is_multiple_of(31) {
        return Err(err("bad zlib header"));
    }
    if flg & 0x20 != 0 {
        return Err(err("zlib preset dictionary not supported"));
    }
    let (out, used) = inflate(&data[2..], limit)?;
    let t = data
        .get(2 + used..2 + used + 4)
        .ok_or_else(|| err("truncated zlib trailer"))?;
    if u32::from_be_bytes([t[0], t[1], t[2], t[3]]) != adler32(&out) {
        return Err(err("zlib checksum mismatch"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Generated with Python: gzip.compress(b"<svg/>", mtime=0).
    const GZ_SVG: &[u8] = &[
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, 0xb3, 0x29, 0x2e, 0x4b, 0xd7, 0xb7, 0x03, 0x00,
        0x49, 0xfb, 0xb9, 0xac, 0x06, 0x00, 0x00, 0x00,
    ];

    #[test]
    fn gzip_roundtrip() {
        assert_eq!(gunzip(GZ_SVG, 1 << 20).unwrap(), b"<svg/>");
    }

    #[test]
    fn stored_block_and_zlib() {
        // zlib header + one stored block "abc" + adler32.
        let mut z = vec![0x78, 0x01, 0x01, 0x03, 0x00, 0xfc, 0xff, b'a', b'b', b'c'];
        z.extend_from_slice(&adler32(b"abc").to_be_bytes());
        assert_eq!(unzlib(&z, 100).unwrap(), b"abc");
        // Corrupt checksum.
        let n = z.len();
        z[n - 1] ^= 1;
        assert!(unzlib(&z, 100).is_err());
    }

    #[test]
    fn rejects_corruption_without_panicking() {
        assert!(gunzip(&GZ_SVG[..12], 100).is_err());
        let mut bad = GZ_SVG.to_vec();
        let n = bad.len();
        bad[n - 5] ^= 0xff; // CRC
        assert!(gunzip(&bad, 100).is_err());
        // Every single-byte corruption and every truncation must be handled
        // (a sample of them under Miri, which is ~1000x slower).
        for i in (0..GZ_SVG.len()).step_by(if cfg!(miri) { 13 } else { 1 }) {
            for flip in [1u8, 0x80, 0xff] {
                let mut m = GZ_SVG.to_vec();
                m[i] ^= flip;
                let _ = gunzip(&m, 100);
            }
            let _ = gunzip(&GZ_SVG[..i], 100);
        }
        assert!(inflate(&[0x07], 100).is_err()); // reserved block type
    }

    #[test]
    fn output_limit_is_enforced() {
        assert_eq!(gunzip(GZ_SVG, 3), Err(SvgError::InputTooLarge { limit: 3 }));
    }

    #[test]
    fn checksums() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    /// Packs DEFLATE fields LSB-first; Huffman codes are given MSB-first.
    #[derive(Default)]
    struct BitWriter {
        out: Vec<u8>,
        n: u32,
    }

    impl BitWriter {
        fn bits(&mut self, value: u32, count: u32) {
            for k in 0..count {
                if self.n.is_multiple_of(8) {
                    self.out.push(0);
                }
                let last = self.out.len() - 1;
                self.out[last] |= (((value >> k) & 1) as u8) << (self.n % 8);
                self.n += 1;
            }
        }

        fn code(&mut self, code: u32, len: u32) {
            for k in (0..len).rev() {
                self.bits((code >> k) & 1, 1);
            }
        }
    }

    #[test]
    fn match_may_reach_back_to_the_first_byte() {
        // Fixed Huffman: literal 'a', then length 3 at distance 1 (equal to
        // the output length so far, the furthest valid distance), then EOB.
        let mut w = BitWriter::default();
        w.bits(1, 1); // BFINAL
        w.bits(1, 2); // BTYPE = fixed
        w.code(0x30 + u32::from(b'a'), 8);
        w.code(257 - 256, 7); // length 3
        w.code(0, 5); // distance 1
        w.code(0, 7); // end of block
        assert_eq!(inflate(&w.out, 100).unwrap().0, b"aaaa");
    }

    #[test]
    fn dynamic_block_counts_are_checked() {
        let header = |hlit: u32, hdist: u32| {
            let mut w = BitWriter::default();
            w.bits(1, 1);
            w.bits(2, 2); // BTYPE = dynamic
            w.bits(hlit, 5);
            w.bits(hdist, 5);
            w.bits(0, 4);
            w.bits(0, 3 * 4); // four zero code-length lengths: an empty code
            w.out
        };
        let counts = Err(err("bad dynamic block counts"));
        // 286 literal/length and 30 distance codes are the maxima.
        assert_eq!(inflate(&header(30, 0), 100).map(|r| r.0), counts);
        assert_eq!(inflate(&header(0, 30), 100).map(|r| r.0), counts);
        assert_ne!(inflate(&header(29, 0), 100).map(|r| r.0), counts);
        assert_ne!(inflate(&header(0, 29), 100).map(|r| r.0), counts);
    }

    #[test]
    fn stream_headers_are_validated_field_by_field() {
        let mut ok = GZ_SVG.to_vec();
        assert!(gunzip(&ok, 100).is_ok());
        for (i, v) in [(0, 0x1e), (1, 0x8a), (2, 7)] {
            ok[i] = v;
            assert!(gunzip(&ok, 100).is_err(), "gzip byte {i}");
            ok[i] = GZ_SVG[i];
        }
        // zlib: CM must be 8, CINFO at most 7, and CMF/FLG a multiple of 31.
        let empty_stored = [0x01, 0x00, 0x00, 0xff, 0xff, 0, 0, 0, 1];
        let zlib = |cmf: u8, flg: u8| [&[cmf, flg][..], &empty_stored].concat();
        assert_eq!(unzlib(&zlib(0x78, 0x01), 100).unwrap(), b"");
        assert!(unzlib(&zlib(0x78, 0x02), 100).is_err()); // check bits
        assert!(unzlib(&zlib(0x77, 0x09), 100).is_err()); // CM 7 (0x7709 % 31 == 0)
        assert!(unzlib(&zlib(0x88, 0x1c), 100).is_err()); // CINFO 8 (0x881c % 31 == 0)
    }

}
