//! Tiny shared lexer for SVG micro-syntaxes (numbers, lists, flags).

/// Returns `true` for XML/SVG whitespace characters.
#[inline]
pub(crate) fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C')
}

/// Defence in depth for loops whose only exit is a cursor moving forward.
///
/// [`Progress::advanced`] returns `false` when the position has not moved
/// since the previous call, so a cursor bug (or a mutation testing tool's
/// mutant) that stops advancing ends the loop instead of spinning forever
/// or growing a `Vec` until memory runs out.
#[derive(Default)]
pub(crate) struct Progress(Option<usize>);

impl Progress {
    /// Records `pos`; `true` on the first call and whenever `pos` grew.
    #[inline]
    pub(crate) fn advanced(&mut self, pos: usize) -> bool {
        let moved = self.0.is_none_or(|last| pos > last);
        self.0 = Some(pos);
        moved
    }
}

/// A byte cursor over an ASCII-oriented micro-syntax.
///
/// All delimiters handled here are ASCII, so slicing the original `&str`
/// at the positions this lexer stops on is always on a char boundary.
pub(crate) struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pub(crate) pos: usize,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Lexer {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    #[inline]
    pub(crate) fn at_end(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    #[inline]
    pub(crate) fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    pub(crate) fn bump(&mut self) {
        if self.pos < self.bytes.len() {
            self.pos += 1;
        }
    }

    pub(crate) fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if is_ws(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// Skips whitespace, at most one comma, and whitespace again.
    pub(crate) fn skip_ws_comma(&mut self) {
        self.skip_ws();
        if self.peek() == Some(b',') {
            self.pos += 1;
            self.skip_ws();
        }
    }

    /// Consumes ASCII letters and returns them.
    pub(crate) fn ident(&mut self) -> &'a str {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphabetic() || b == b'-' || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        &self.src[start..self.pos]
    }

    /// Returns the remaining unparsed input.
    pub(crate) fn rest(&self) -> &'a str {
        &self.src[self.pos.min(self.src.len())..]
    }

    fn digits(&mut self) -> usize {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        self.pos - start
    }

    /// Parses an SVG/CSS number (`-1.5e3`, `.5`, `+2`). Does not skip
    /// leading whitespace. On failure the position is left unchanged.
    pub(crate) fn number(&mut self) -> Option<f32> {
        let start = self.pos;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        let int = self.digits();
        let mut frac = 0;
        if self.peek() == Some(b'.') {
            self.pos += 1;
            frac = self.digits();
        }
        if int + frac == 0 {
            self.pos = start;
            return None;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let save = self.pos;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if self.digits() == 0 {
                self.pos = save;
            }
        }
        let text = &self.src[start..self.pos];
        match text.parse::<f64>() {
            Ok(v) if v.is_finite() && (v as f32).is_finite() => Some(v as f32),
            _ => {
                self.pos = start;
                None
            }
        }
    }

    /// Parses a single arc flag character (`0` or `1`).
    pub(crate) fn flag(&mut self) -> Option<bool> {
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                Some(false)
            }
            Some(b'1') => {
                self.pos += 1;
                Some(true)
            }
            _ => None,
        }
    }
}

/// Parses a whitespace/comma separated list of numbers. Stops at the first
/// token that is not a number.
pub(crate) fn parse_number_list(s: &str) -> Vec<f32> {
    let mut lex = Lexer::new(s);
    let mut out = Vec::new();
    let mut progress = Progress::default();
    lex.skip_ws();
    // Every number consumes at least one byte: the cap is a second bound.
    while progress.advanced(lex.pos)
        && out.len() < s.len()
        && let Some(n) = lex.number()
    {
        out.push(n);
        lex.skip_ws_comma();
    }
    out
}

/// Parses a whitespace/comma separated list that must consist of numbers
/// only (an empty string is an empty list). `None` on any other token.
pub(crate) fn parse_number_list_strict(s: &str) -> Option<Vec<f32>> {
    let mut lex = Lexer::new(s);
    let mut out = Vec::new();
    let mut progress = Progress::default();
    lex.skip_ws();
    // Every number consumes at least one byte: the cap is a second bound.
    while progress.advanced(lex.pos)
        && out.len() < s.len()
        && let Some(n) = lex.number()
    {
        out.push(n);
        lex.skip_ws_comma();
    }
    lex.at_end().then_some(out)
}

/// Parses a string that must consist of exactly one number (with optional
/// surrounding whitespace).
pub(crate) fn parse_single_number(s: &str) -> Option<f32> {
    let mut lex = Lexer::new(s);
    lex.skip_ws();
    let n = lex.number()?;
    lex.skip_ws();
    if lex.at_end() { Some(n) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(
            parse_number_list("1 2,3 -4.5e1 .5.5"),
            vec![1.0, 2.0, 3.0, -45.0, 0.5, 0.5]
        );
        assert_eq!(parse_number_list("1e"), vec![1.0]);
        assert_eq!(parse_single_number(" 3.25 "), Some(3.25));
        assert_eq!(parse_single_number("3px"), None);
        assert_eq!(parse_single_number("1e999"), None);
        assert_eq!(parse_number_list("-"), Vec::<f32>::new());
    }

    #[test]
    fn strict_number_list() {
        assert_eq!(parse_number_list_strict("1, 2 3"), Some(vec![1.0, 2.0, 3.0]));
        assert_eq!(parse_number_list_strict("  "), Some(vec![]));
        assert_eq!(parse_number_list_strict("1px"), None);
        assert_eq!(parse_number_list_strict("1 x 2"), None);
    }

    #[test]
    fn exponents_and_f32_overflow() {
        assert_eq!(parse_single_number("1e+2"), Some(100.0));
        assert_eq!(parse_single_number("25E-1"), Some(2.5));
        // Finite as f64 but infinite as f32: rejected, never an infinity.
        assert_eq!(parse_single_number("1e300"), None);
        assert_eq!(parse_single_number("-1e300"), None);
    }

    #[test]
    fn identifiers() {
        let mut l = Lexer::new("ab-c_d1");
        assert_eq!(l.ident(), "ab-c_d");
        assert_eq!(l.rest(), "1");
    }

    #[test]
    fn progress_guard_stops_stalled_loops() {
        let mut p = Progress::default();
        assert!(p.advanced(0)); // first iteration
        assert!(p.advanced(3));
        assert!(!p.advanced(3)); // stalled
        assert!(!p.advanced(1)); // moved backwards
        assert!(p.advanced(4));
        // A loop whose cursor never moves runs exactly once.
        let mut p = Progress::default();
        let mut iterations = 0;
        while p.advanced(7) {
            iterations += 1;
        }
        assert_eq!(iterations, 1);
    }
}
