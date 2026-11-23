//! CSS stylesheets: selector parsing and matching.
//!
//! Supported selectors: type, universal, `.class`, `#id`, attribute
//! selectors (`[a]`, `[a=v]`, `~=`, `|=`, `^=`, `$=`, `*=`), the structural
//! pseudo-classes `:first-child`, `:last-child`, `:only-child`,
//! `:first-of-type`, `:last-of-type`, `:only-of-type`, `:nth-child()`,
//! `:nth-last-child()`, `:nth-of-type()`, `:nth-last-of-type()`, `:root` and
//! `:empty`, the logical pseudo-classes `:not()`, `:is()` and `:where()`
//! (with lists of compound selectors), and the combinators descendant, `>`,
//! `+` and `~`. Rules using anything else (other pseudo-classes,
//! pseudo-elements, …) are skipped rather than guessed.
//!
//! Matching backtracks through descendant / sibling combinators; every
//! compound test, including those nested in `:not()` / `:is()` / `:where()`
//! and those repeated by combinator backtracking, is charged to a
//! caller-provided work counter so hostile selectors cannot cause unbounded
//! work. Attribute lookups are charged by the names they compare
//! ([`Element::attr_lookup_cost`]); `id` and `class` reads must be O(1).

use crate::lexer::Progress;
use crate::style::{Decl, filter_declarations, parse_declarations, strip_css_comments};
use std::sync::Arc;

/// Maximum compound selectors in one complex selector.
const MAX_COMPOUNDS: usize = 32;
/// Maximum attribute selectors / pseudo-classes in one compound.
const MAX_SIMPLE: usize = 16;
/// Maximum nesting of `:not()` / `:is()` / `:where()`.
const MAX_PSEUDO_NESTING: usize = 4;
/// Maximum compound selectors in the argument list of a logical pseudo-class.
const MAX_PSEUDO_ARGS: usize = 16;
/// Maximum compound selectors in one complex selector, counting every
/// compound nested inside `:not()` / `:is()` / `:where()`. The caps above
/// alone allow (16 × 16)^4 nested compounds; this bounds the work of a
/// single match attempt.
const MAX_SELECTOR_WEIGHT: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttrOp {
    Exists,
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AttrSel {
    name: String,
    op: AttrOp,
    value: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Pseudo {
    FirstChild,
    LastChild,
    OnlyChild,
    Root,
    Empty,
    /// `:nth-child(an+b)` and relatives: `from_end` counts from the last
    /// sibling, `of_type` only counts siblings with the same name.
    Nth {
        a: i64,
        b: i64,
        from_end: bool,
        of_type: bool,
    },
    /// `:not(list)`: matches when no compound of the list matches.
    Not(Vec<Compound>),
    /// `:is(list)` / `:where(list)`; `where` adds no specificity.
    Is {
        list: Vec<Compound>,
        specific: bool,
    },
}

impl Pseudo {
    /// Specificity contribution as (ids, classes, types).
    fn specificity(&self) -> (u32, u32, u32) {
        match self {
            Pseudo::Not(list) | Pseudo::Is { list, specific: true } => {
                list.iter().map(Compound::specificity).max().unwrap_or((0, 0, 0))
            }
            Pseudo::Is { specific: false, .. } => (0, 0, 0),
            _ => (0, 1, 0),
        }
    }
}

/// Parses `an+b`, `odd` or `even`.
fn parse_nth(s: &str) -> Option<(i64, i64)> {
    let t: String = s
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    let int = |v: &str| -> Option<i64> {
        let digits = v.strip_prefix(['+', '-']).unwrap_or(v);
        if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        v.parse().ok()
    };
    match t.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    let Some((a, b)) = t.split_once('n') else {
        return Some((0, int(&t)?));
    };
    let a = match a {
        "" | "+" => 1,
        "-" => -1,
        _ => int(a)?,
    };
    let b = if b.is_empty() {
        0
    } else if b.starts_with(['+', '-']) {
        int(b)?
    } else {
        return None;
    };
    Some((a, b))
}

/// A compound selector (`rect.a#b[x]:first-child`).
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct Compound {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    attrs: Vec<AttrSel>,
    pseudos: Vec<Pseudo>,
}

impl Compound {
    fn specificity(&self) -> (u32, u32, u32) {
        let mut s = (
            u32::from(self.id.is_some()),
            (self.classes.len() + self.attrs.len()) as u32,
            u32::from(self.tag.is_some()),
        );
        for p in &self.pseudos {
            let (a, b, c) = p.specificity();
            s = (s.0 + a, s.1 + b, s.2 + c);
        }
        s
    }

    /// This compound plus every compound nested in its logical
    /// pseudo-classes. Recursion is bounded by `MAX_PSEUDO_NESTING`.
    fn weight(&self) -> usize {
        self.pseudos.iter().fold(1, |w, p| match p {
            Pseudo::Not(list) | Pseudo::Is { list, .. } => list.iter().fold(w, |w, c| w.saturating_add(c.weight())),
            _ => w,
        })
    }

    fn is_bare_universal(&self) -> bool {
        self.tag.is_none()
            && self.id.is_none()
            && self.classes.is_empty()
            && self.attrs.is_empty()
            && self.pseudos.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Combinator {
    Descendant,
    Child,
    Adjacent,
    Sibling,
}

/// A complex selector: `compounds[i]` and `compounds[i + 1]` are joined by
/// `combinators[i]`; the subject is the last compound.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Selector {
    compounds: Vec<Compound>,
    combinators: Vec<Combinator>,
}

/// Read access to an element for selector matching.
pub(crate) trait Element: Copy {
    fn local_name(&self) -> &str;
    fn id(&self) -> Option<&str>;
    fn class_attr(&self) -> &str;
    fn attr(&self, name: &str) -> Option<&str>;
    fn parent(&self) -> Option<Self>;
    fn prev_sibling(&self) -> Option<Self>;
    fn next_sibling(&self) -> Option<Self>;
    fn has_children(&self) -> bool;
    /// 1-based position among the element's siblings (counting from the
    /// end, and only same-named siblings, as requested), when precomputed.
    /// `None` makes matching walk the siblings instead.
    fn sibling_position(&self, _from_end: bool, _of_type: bool) -> Option<usize> {
        None
    }
    /// Work units one [`attr`](Self::attr) lookup costs beyond the first,
    /// from the attribute names it compares (a scan or a binary search).
    /// Every lookup is charged this, hit or miss, so elements with many
    /// attributes cannot make a charged unit arbitrarily slow.
    fn attr_lookup_cost(&self) -> usize {
        0
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') || b >= 0x80
}

struct SelParser<'a> {
    s: &'a str,
    pos: usize,
    /// Nesting of logical pseudo-classes around this parser.
    depth: usize,
}

impl<'a> SelParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0C')) {
            self.pos += 1;
        }
        self.pos > start
    }

    fn ident(&mut self) -> Option<&'a str> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if is_ident_byte(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
        (self.pos > start).then(|| &self.s[start..self.pos])
    }

    fn attr(&mut self) -> Option<AttrSel> {
        // After '['.
        self.skip_ws();
        let name = self.ident()?.to_string();
        self.skip_ws();
        let op = match self.peek()? {
            b']' => {
                self.pos += 1;
                return Some(AttrSel {
                    name,
                    op: AttrOp::Exists,
                    value: String::new(),
                });
            }
            b'=' => AttrOp::Equals,
            b'~' => AttrOp::Includes,
            b'|' => AttrOp::DashMatch,
            b'^' => AttrOp::Prefix,
            b'$' => AttrOp::Suffix,
            b'*' => AttrOp::Substring,
            _ => return None,
        };
        self.pos += if op == AttrOp::Equals { 1 } else { 2 };
        if op != AttrOp::Equals && self.s.as_bytes().get(self.pos - 1) != Some(&b'=') {
            return None;
        }
        self.skip_ws();
        let value = match self.peek()? {
            q @ (b'"' | b'\'') => {
                self.pos += 1;
                let start = self.pos;
                let end = self.s[start..].find(q as char)? + start;
                self.pos = end + 1;
                self.s[start..end].to_string()
            }
            _ => self.ident()?.to_string(),
        };
        self.skip_ws();
        (self.peek()? == b']').then(|| {
            self.pos += 1;
            AttrSel { name, op, value }
        })
    }

    fn compound(&mut self) -> Option<Compound> {
        let mut c = Compound::default();
        let mut any = false;
        if self.peek() == Some(b'*') {
            self.pos += 1;
            any = true;
        } else if let Some(tag) = self.ident() {
            c.tag = Some(tag.to_string());
            any = true;
        }
        let mut progress = Progress::default();
        loop {
            if !progress.advanced(self.pos) {
                return None;
            }
            match self.peek() {
                Some(b'.') => {
                    self.pos += 1;
                    c.classes.push(self.ident()?.to_string());
                }
                Some(b'#') => {
                    self.pos += 1;
                    let id = self.ident()?.to_string();
                    if c.id.as_ref().is_some_and(|x| *x != id) {
                        return None; // can never match; skip the rule
                    }
                    c.id = Some(id);
                }
                Some(b'[') => {
                    self.pos += 1;
                    c.attrs.push(self.attr()?);
                }
                Some(b':') => {
                    self.pos += 1;
                    let name = self.ident()?.to_ascii_lowercase();
                    let args = if self.peek() == Some(b'(') {
                        Some(self.parens()?)
                    } else {
                        None
                    };
                    let nth = |from_end, of_type| -> Option<Pseudo> {
                        let (a, b) = parse_nth(args?)?;
                        Some(Pseudo::Nth {
                            a,
                            b,
                            from_end,
                            of_type,
                        })
                    };
                    let first = Pseudo::Nth {
                        a: 0,
                        b: 1,
                        from_end: false,
                        of_type: true,
                    };
                    let last = Pseudo::Nth {
                        a: 0,
                        b: 1,
                        from_end: true,
                        of_type: true,
                    };
                    match (name.as_str(), args) {
                        ("first-child", None) => c.pseudos.push(Pseudo::FirstChild),
                        ("last-child", None) => c.pseudos.push(Pseudo::LastChild),
                        ("only-child", None) => c.pseudos.push(Pseudo::OnlyChild),
                        ("first-of-type", None) => c.pseudos.push(first),
                        ("last-of-type", None) => c.pseudos.push(last),
                        ("only-of-type", None) => {
                            c.pseudos.push(first);
                            c.pseudos.push(last);
                        }
                        ("root", None) => c.pseudos.push(Pseudo::Root),
                        ("empty", None) => c.pseudos.push(Pseudo::Empty),
                        ("nth-child", Some(_)) => c.pseudos.push(nth(false, false)?),
                        ("nth-last-child", Some(_)) => c.pseudos.push(nth(true, false)?),
                        ("nth-of-type", Some(_)) => c.pseudos.push(nth(false, true)?),
                        ("nth-last-of-type", Some(_)) => c.pseudos.push(nth(true, true)?),
                        ("not", Some(a)) => c.pseudos.push(Pseudo::Not(self.compound_list(a)?)),
                        ("is" | "matches", Some(a)) => c.pseudos.push(Pseudo::Is {
                            list: self.compound_list(a)?,
                            specific: true,
                        }),
                        ("where", Some(a)) => c.pseudos.push(Pseudo::Is {
                            list: self.compound_list(a)?,
                            specific: false,
                        }),
                        _ => return None, // unsupported pseudo (incl. ::elements)
                    }
                }
                _ => break,
            }
            any = true;
            if c.attrs.len() + c.pseudos.len() + c.classes.len() > MAX_SIMPLE {
                return None;
            }
        }
        any.then_some(c)
    }

    /// After a pseudo-class name: consumes `( … )` (balanced, outside
    /// quotes) and returns its content.
    fn parens(&mut self) -> Option<&'a str> {
        let start = self.pos + 1;
        let (mut depth, mut quote) = (0usize, None);
        for (i, ch) in self.s[self.pos..].char_indices() {
            match (quote, ch) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => quote = Some(ch),
                (None, '(') => depth += 1,
                (None, ')') => {
                    depth -= 1;
                    if depth == 0 {
                        let end = self.pos + i;
                        self.pos = end + 1;
                        return Some(&self.s[start..end]);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Parses the comma-separated compound selectors of `:not()` / `:is()`.
    fn compound_list(&self, args: &str) -> Option<Vec<Compound>> {
        if self.depth >= MAX_PSEUDO_NESTING {
            return None;
        }
        let mut out = Vec::new();
        for part in split_selector_list(args) {
            let part = part.trim();
            let mut p = SelParser {
                s: part,
                pos: 0,
                depth: self.depth + 1,
            };
            let c = p.compound()?;
            if p.pos != part.len() || out.len() >= MAX_PSEUDO_ARGS {
                return None; // combinators inside are not supported
            }
            out.push(c);
        }
        (!out.is_empty()).then_some(out)
    }

    fn selector(&mut self) -> Option<Selector> {
        let mut compounds = Vec::new();
        let mut combinators = Vec::new();
        self.skip_ws();
        let mut progress = Progress::default();
        loop {
            if !progress.advanced(self.pos) {
                return None;
            }
            compounds.push(self.compound()?);
            if compounds.len() > MAX_COMPOUNDS {
                return None;
            }
            let ws = self.skip_ws();
            let comb = match self.peek() {
                None => break,
                Some(b'>') => Combinator::Child,
                Some(b'+') => Combinator::Adjacent,
                Some(b'~') => Combinator::Sibling,
                Some(_) if ws => {
                    combinators.push(Combinator::Descendant);
                    continue;
                }
                Some(_) => return None,
            };
            self.pos += 1;
            self.skip_ws();
            combinators.push(comb);
        }
        let weight = compounds.iter().fold(0usize, |w, c| w.saturating_add(c.weight()));
        if weight > MAX_SELECTOR_WEIGHT {
            return None;
        }
        Some(Selector { compounds, combinators })
    }
}

impl Selector {
    pub(crate) fn parse(s: &str) -> Option<Selector> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        SelParser { s, pos: 0, depth: 0 }.selector()
    }

    /// The subject (rightmost) compound, used for rule indexing.
    pub(crate) fn subject(&self) -> &Compound {
        // `compounds` is never empty (parse requires one).
        &self.compounds[self.compounds.len() - 1]
    }

    /// A single `*` with nothing else: matches every element.
    pub(crate) fn is_bare_universal(&self) -> bool {
        self.compounds.len() == 1 && self.subject().is_bare_universal()
    }

    /// Specificity as (ids, classes + attributes + pseudo-classes, types).
    pub(crate) fn specificity(&self) -> (u32, u32, u32) {
        let mut s = (0, 0, 0);
        for c in &self.compounds {
            let (a, b, d) = c.specificity();
            s = (s.0 + a, s.1 + b, s.2 + d);
        }
        s
    }

    /// Matches the selector against `el`, charging every compound test to
    /// `work`. Returns `false` (no match) once `work` exceeds `budget`.
    pub(crate) fn matches<E: Element>(&self, el: E, work: &mut usize, budget: usize) -> bool {
        self.match_from(self.compounds.len() - 1, el, work, budget)
    }

    fn match_from<E: Element>(&self, i: usize, el: E, work: &mut usize, budget: usize) -> bool {
        if !compound_matches(&self.compounds[i], el, work, budget) {
            return false;
        }
        if i == 0 {
            return true;
        }
        match self.combinators[i - 1] {
            Combinator::Child => el.parent().is_some_and(|p| self.match_from(i - 1, p, work, budget)),
            Combinator::Adjacent => el
                .prev_sibling()
                .is_some_and(|p| self.match_from(i - 1, p, work, budget)),
            Combinator::Descendant => {
                let mut cur = el.parent();
                while let Some(p) = cur {
                    if self.match_from(i - 1, p, work, budget) {
                        return true;
                    }
                    if *work > budget {
                        return false;
                    }
                    cur = p.parent();
                }
                false
            }
            Combinator::Sibling => {
                let mut cur = el.prev_sibling();
                while let Some(p) = cur {
                    if self.match_from(i - 1, p, work, budget) {
                        return true;
                    }
                    if *work > budget {
                        return false;
                    }
                    cur = p.prev_sibling();
                }
                false
            }
        }
    }
}

/// Tests one compound, charging it (and every compound nested in its
/// logical pseudo-classes) to `work`. Fails once `work` exceeds `budget`.
fn compound_matches<E: Element>(c: &Compound, el: E, work: &mut usize, budget: usize) -> bool {
    let name_len = c.tag.as_ref().map_or(0, String::len) + c.id.as_ref().map_or(0, String::len);
    *work = work.saturating_add(1 + name_len / 64);
    if *work > budget {
        return false;
    }
    if c.tag.as_deref().is_some_and(|t| t != el.local_name()) {
        return false;
    }
    if c.id.as_deref().is_some_and(|i| el.id() != Some(i)) {
        return false;
    }
    if !c.classes.is_empty() {
        let classes = el.class_attr();
        *work = work.saturating_add(c.classes.len().saturating_mul(1 + classes.len() / 32));
        if !c
            .classes
            .iter()
            .all(|k| classes.split_ascii_whitespace().any(|x| x == k))
        {
            return false;
        }
    }
    let lookup = el.attr_lookup_cost();
    for a in &c.attrs {
        // Each probe of the lookup compares up to the selector's name; the
        // compound's unit pays for the first.
        let probe = 1 + a.name.len() / 64;
        *work = work.saturating_add(lookup.saturating_add(1).saturating_mul(probe).saturating_sub(1));
        if *work > budget {
            return false;
        }
        let Some(v) = el.attr(&a.name) else { return false };
        *work = work.saturating_add(1 + v.len() / 64);
        let ok = match a.op {
            AttrOp::Exists => true,
            AttrOp::Equals => v == a.value,
            AttrOp::Includes => v.split_ascii_whitespace().any(|w| w == a.value),
            AttrOp::DashMatch => v == a.value || v.strip_prefix(a.value.as_str()).is_some_and(|r| r.starts_with('-')),
            AttrOp::Prefix => !a.value.is_empty() && v.starts_with(a.value.as_str()),
            AttrOp::Suffix => !a.value.is_empty() && v.ends_with(a.value.as_str()),
            AttrOp::Substring => !a.value.is_empty() && v.contains(a.value.as_str()),
        };
        if !ok {
            return false;
        }
    }
    c.pseudos.iter().all(|p| match p {
        Pseudo::FirstChild => el.prev_sibling().is_none(),
        Pseudo::LastChild => el.next_sibling().is_none(),
        Pseudo::OnlyChild => el.prev_sibling().is_none() && el.next_sibling().is_none(),
        Pseudo::Root => el.parent().is_none(),
        Pseudo::Empty => !el.has_children(),
        &Pseudo::Nth {
            a,
            b,
            from_end,
            of_type,
        } => {
            // 1-based position among the counted siblings: precomputed, or
            // counted with every visited sibling charged to the budget.
            let mut pos = 1i64;
            let mut cur = if from_end { el.next_sibling() } else { el.prev_sibling() };
            if let Some(p) = el.sibling_position(from_end, of_type) {
                pos = i64::try_from(p).unwrap_or(i64::MAX);
                cur = None;
            }
            while let Some(s) = cur {
                *work = work.saturating_add(1);
                if *work > budget {
                    return false;
                }
                if !of_type || s.local_name() == el.local_name() {
                    pos += 1;
                }
                cur = if from_end { s.next_sibling() } else { s.prev_sibling() };
            }
            let d = pos - b;
            if a == 0 { d == 0 } else { d % a == 0 && d / a >= 0 }
        }
        // Over budget, the list walk stops and both fail: the caller reports
        // the budget.
        Pseudo::Not(list) => !list_matches(list, el, work, budget) && *work <= budget,
        Pseudo::Is { list, .. } => list_matches(list, el, work, budget) && *work <= budget,
    })
}

/// Whether any compound of a logical pseudo-class list matches; stops early
/// once `work` exceeds `budget`.
fn list_matches<E: Element>(list: &[Compound], el: E, work: &mut usize, budget: usize) -> bool {
    list.iter()
        .any(|c| compound_matches(c, el, work, budget) || *work > budget)
}

/// A CSS rule with a single selector (selector lists are split).
#[derive(Clone, Debug)]
pub(crate) struct CssRule {
    pub selector: Selector,
    /// Normal declarations, shared by every selector of a selector list.
    pub declarations: Arc<[Decl]>,
    /// `!important` declarations.
    pub important: Arc<[Decl]>,
    pub order: usize,
}

/// Splits a selector list on top-level commas (not inside `[...]` or quotes).
fn split_selector_list(prelude: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None, 0usize);
    for (i, ch) in prelude.char_indices() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '[' | '(') => depth += 1,
            (None, ']' | ')') => depth -= 1,
            (None, ',') if depth == 0 => {
                out.push(&prelude[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&prelude[start..]);
    out
}

/// Maximum nesting of `@media` blocks.
const MAX_MEDIA_NESTING: usize = 8;

/// Parses a stylesheet into rules. `@media` blocks are applied when their
/// query matches `scheme` (a screen with that color scheme); other at-rules
/// (`@import`, `@font-face`, …) are skipped: nothing is ever fetched.
pub(crate) fn parse_stylesheet(css: &str, scheme: crate::ColorScheme, out: &mut Vec<CssRule>) {
    let css = strip_css_comments(css);
    parse_rules(&css, scheme, out, 0);
}

fn parse_rules(css: &str, scheme: crate::ColorScheme, out: &mut Vec<CssRule>, depth: usize) {
    let mut rest = css;
    while let Some(open) = rest.find('{') {
        let prelude = rest[..open].trim();
        // Find the matching close brace (nested blocks for at-rules).
        let mut level = 0usize;
        let mut close = None;
        for (i, ch) in rest[open..].char_indices() {
            match ch {
                '{' => level += 1,
                '}' => {
                    level -= 1;
                    if level == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            break;
        };
        let body = &rest[open + 1..close];
        // `@import url(...);` style statements before a block are dropped
        // with the prelude.
        let prelude = prelude.rsplit(';').next().unwrap_or(prelude).trim();
        if let Some(query) = strip_prefix_ci(prelude, "@media") {
            if depth < MAX_MEDIA_NESTING && media_matches(query, scheme) {
                parse_rules(body, scheme, out, depth + 1);
            }
        } else if !prelude.starts_with('@') {
            let (normal, important) = filter_declarations(parse_declarations(body));
            if !normal.is_empty() || !important.is_empty() {
                let normal: Arc<[Decl]> = normal.into();
                let important: Arc<[Decl]> = important.into();
                for sel in split_selector_list(prelude) {
                    if let Some(selector) = Selector::parse(sel) {
                        let order = out.len();
                        out.push(CssRule {
                            selector,
                            declarations: Arc::clone(&normal),
                            important: Arc::clone(&important),
                            order,
                        });
                    }
                }
            }
        }
        rest = &rest[close + 1..];
    }
}

/// Strips an ASCII prefix, ignoring case.
fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

/// Evaluates a media query list for a screen with color scheme `scheme`.
/// Unknown media types or features make their query false.
fn media_matches(list: &str, scheme: crate::ColorScheme) -> bool {
    let list = list.trim();
    list.is_empty()
        || split_selector_list(list)
            .into_iter()
            .any(|q| media_query(q, scheme) == Some(true))
}

/// One media query: `[not | only] [type] [and (feature)]*` or
/// `(feature) [and (feature)]*`. `None`: unknown or malformed.
fn media_query(q: &str, scheme: crate::ColorScheme) -> Option<bool> {
    let q = q.trim().to_ascii_lowercase();
    let mut rest = q.as_str();
    let mut negate = false;
    if let Some(r) = rest.strip_prefix("not ") {
        negate = true;
        rest = r;
    } else if let Some(r) = rest.strip_prefix("only ") {
        rest = r;
    }
    let mut result = true;
    let mut first = true;
    let mut progress = Progress::default();
    loop {
        if !progress.advanced(q.len() - rest.len()) {
            return None;
        }
        rest = rest.trim_start();
        if !first {
            if rest.is_empty() {
                break;
            }
            rest = rest.strip_prefix("and")?;
            if !rest.starts_with([' ', '(']) {
                return None;
            }
            rest = rest.trim_start();
        }
        let term = if let Some(r) = rest.strip_prefix('(') {
            let end = r.find(')')?;
            rest = &r[end + 1..];
            media_feature(&r[..end], scheme)?
        } else {
            if !first {
                return None; // a media type only comes first
            }
            let end = rest.find(|c: char| c.is_ascii_whitespace()).unwrap_or(rest.len());
            let ty = &rest[..end];
            rest = &rest[end..];
            match ty {
                "all" | "screen" => true,
                "print" | "speech" | "tty" | "tv" | "projection" | "handheld" | "braille" | "embossed" | "aural" => {
                    false
                }
                _ => return None,
            }
        };
        result &= term;
        first = false;
    }
    Some(result != negate)
}

fn media_feature(f: &str, scheme: crate::ColorScheme) -> Option<bool> {
    let (name, value) = match f.split_once(':') {
        Some((n, v)) => (n.trim(), Some(v.trim())),
        None => (f.trim(), None),
    };
    match (name, value) {
        ("prefers-color-scheme", None) => Some(true),
        ("prefers-color-scheme", Some("light")) => Some(scheme == crate::ColorScheme::Light),
        ("prefers-color-scheme", Some("dark")) => Some(scheme == crate::ColorScheme::Dark),
        ("color", None) => Some(true),
        ("monochrome", None) | ("prefers-reduced-motion", Some("reduce")) => Some(false),
        ("prefers-reduced-motion", Some("no-preference")) => Some(true),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny tree: (name, id, class, attrs, parent, prev, next, has_children).
    #[derive(Clone, Copy)]
    struct T<'a> {
        nodes: &'a [N<'a>],
        i: usize,
    }
    struct N<'a> {
        name: &'a str,
        id: Option<&'a str>,
        class: &'a str,
        attrs: &'a [(&'a str, &'a str)],
        parent: Option<usize>,
        prev: Option<usize>,
        next: Option<usize>,
    }
    impl Element for T<'_> {
        fn local_name(&self) -> &str {
            self.nodes[self.i].name
        }
        fn id(&self) -> Option<&str> {
            self.nodes[self.i].id
        }
        fn class_attr(&self) -> &str {
            self.nodes[self.i].class
        }
        fn attr(&self, name: &str) -> Option<&str> {
            self.nodes[self.i]
                .attrs
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| *v)
        }
        fn parent(&self) -> Option<Self> {
            self.nodes[self.i].parent.map(|i| T { i, ..*self })
        }
        fn prev_sibling(&self) -> Option<Self> {
            self.nodes[self.i].prev.map(|i| T { i, ..*self })
        }
        fn next_sibling(&self) -> Option<Self> {
            self.nodes[self.i].next.map(|i| T { i, ..*self })
        }
        fn has_children(&self) -> bool {
            self.nodes.iter().any(|n| n.parent == Some(self.i))
        }
        /// A linear scan: one unit per attribute.
        fn attr_lookup_cost(&self) -> usize {
            self.nodes[self.i].attrs.len()
        }
    }

    fn tree() -> Vec<N<'static>> {
        // svg > g.a > (rect#r[fill=red], circle.b.c)
        vec![
            N {
                name: "svg",
                id: None,
                class: "",
                attrs: &[],
                parent: None,
                prev: None,
                next: None,
            },
            N {
                name: "g",
                id: None,
                class: "a",
                attrs: &[],
                parent: Some(0),
                prev: None,
                next: None,
            },
            N {
                name: "rect",
                id: Some("r"),
                class: "",
                attrs: &[("fill", "red"), ("lang", "en-US")],
                parent: Some(1),
                prev: None,
                next: Some(3),
            },
            N {
                name: "circle",
                id: None,
                class: "b c",
                attrs: &[],
                parent: Some(1),
                prev: Some(2),
                next: None,
            },
        ]
    }

    fn m(sel: &str, i: usize) -> bool {
        let nodes = tree();
        let mut work = 0;
        Selector::parse(sel)
            .unwrap()
            .matches(T { nodes: &nodes, i }, &mut work, 10_000)
    }

    #[test]
    fn combinators_and_simple_selectors() {
        assert!(m("svg rect", 2));
        assert!(m("svg > g > rect", 2));
        assert!(!m("svg > rect", 2));
        assert!(m("rect + circle", 3));
        assert!(m("rect ~ .c", 3));
        assert!(!m("circle + rect", 2));
        assert!(m(".a .b.c", 3));
        assert!(m("#r", 2));
        assert!(m("*", 0));
    }

    #[test]
    fn attributes_and_pseudos() {
        assert!(m("[fill]", 2));
        assert!(m("[fill=red]", 2));
        assert!(m("[fill='red']", 2));
        assert!(!m("[fill=blue]", 2));
        assert!(m("[lang|=en]", 2));
        assert!(m("[lang^=en]", 2));
        assert!(m("[lang$=US]", 2));
        assert!(m("[lang*=n-U]", 2));
        assert!(m("rect:first-child", 2));
        assert!(m("circle:last-child", 3));
        assert!(!m("rect:last-child", 2));
        assert!(m(":root", 0));
        assert!(m("rect:empty", 2));
        assert!(!m("g:empty", 1));
    }

    #[test]
    fn unsupported_selectors_are_rejected() {
        for s in [
            "a:hover",
            "a::before",
            ":not(a b)",
            ":not()",
            ":nth-child()",
            ":nth-child(2x)",
            ":nth-child(n-)",
            ":first-of-type(1)",
            ":not(:not(:not(:not(:not(a)))))",
            "a >",
            "> a",
            "a[",
            "a[b=",
            "#a#b",
            "a..b",
            "",
        ] {
            assert!(Selector::parse(s).is_none(), "{s:?}");
        }
    }

    #[test]
    fn specificity_and_lists() {
        assert_eq!(
            Selector::parse("g.a > rect#r[fill]:first-child").unwrap().specificity(),
            (1, 3, 2)
        );
        assert_eq!(split_selector_list("a, [x='1,2'], b"), vec!["a", " [x='1,2']", " b"]);
        let mut rules = Vec::new();
        parse_stylesheet(
            "@import url(x.css); a, b { fill: red !important; stroke: blue }",
            crate::ColorScheme::Light,
            &mut rules,
        );
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].important.len(), 1);
        assert_eq!(rules[0].declarations.len(), 1);
    }

    #[test]
    fn logical_and_nth_pseudo_classes() {
        // rect is child 1 and circle child 2 of g.
        assert!(m("rect:not(.b)", 2));
        assert!(!m("circle:not(.b, #x)", 3));
        assert!(m(":is(rect, circle).b", 3));
        assert!(m("g > :where(#r)", 2));
        assert!(m(":nth-child(2)", 3) && !m(":nth-child(2)", 2));
        assert!(m(":nth-child(odd)", 2) && m(":nth-child(even)", 3));
        assert!(m(":nth-child(2n+1)", 2) && m(":nth-child(-n+1)", 2) && !m(":nth-child(-n+1)", 3));
        assert!(m(":nth-last-child(1)", 3) && m(":nth-last-child(2)", 2));
        assert!(m("circle:first-of-type", 3) && m("rect:only-of-type", 2));
        assert!(m(":nth-of-type(1)", 3) && !m(":nth-child(n+3)", 3));
        assert!(m(":not(:not(rect))", 2));
    }

    #[test]
    fn logical_pseudo_specificity() {
        let sp = |s: &str| Selector::parse(s).unwrap().specificity();
        assert_eq!(sp(":not(#a, .b)"), (1, 0, 0));
        assert_eq!(sp(":is(rect, .b)"), (0, 1, 0));
        assert_eq!(sp("rect:where(#a)"), (0, 0, 1));
        assert_eq!(sp(":nth-child(2n)"), (0, 1, 0));
    }

    #[test]
    fn nth_syntax() {
        for (s, v) in [
            ("odd", (2, 1)),
            ("EVEN", (2, 0)),
            ("5", (0, 5)),
            ("n", (1, 0)),
            ("-n + 3", (-1, 3)),
            ("+3n-2", (3, -2)),
        ] {
            assert_eq!(parse_nth(s), Some(v), "{s}");
        }
        for s in ["", "n+", "3n 2", "1n+1n", "9999999999n", "--n"] {
            assert_eq!(parse_nth(s), None, "{s}");
        }
    }

    #[test]
    fn media_queries() {
        use crate::ColorScheme::{Dark, Light};
        for (q, light, dark) in [
            ("", true, true),
            ("screen", true, true),
            ("all and (prefers-color-scheme: dark)", false, true),
            ("(prefers-color-scheme: light)", true, false),
            ("not all and (prefers-color-scheme: dark)", true, false),
            ("ONLY screen AND (prefers-color-scheme:dark)", false, true),
            ("print", false, false),
            ("print, (prefers-color-scheme: dark)", false, true),
            ("(min-width: 100px)", false, false),
            ("not (min-width: 100px)", false, false),
            ("screen and", false, false),
            ("(prefers-color-scheme: dark", false, false),
            ("(color) and screen", false, false),
        ] {
            assert_eq!(media_matches(q, Light), light, "{q} light");
            assert_eq!(media_matches(q, Dark), dark, "{q} dark");
        }
        let mut rules = Vec::new();
        parse_stylesheet(
            "a { fill: red } @media (prefers-color-scheme: dark) { a { fill: white } @media screen { b { fill: blue } } } @media print { c { fill: red } }",
            Dark,
            &mut rules,
        );
        assert_eq!(rules.len(), 3);
        let mut rules = Vec::new();
        let deep = format!("{}a {{ fill: red }}{}", "@media all { ".repeat(20), " }".repeat(20));
        parse_stylesheet(&deep, Light, &mut rules);
        assert!(rules.is_empty()); // nesting beyond the cap is dropped
    }

    #[test]
    fn nested_selector_weight_is_capped() {
        // 16 `:not()`s of 16 compounds each: 257 compounds, accepted.
        let not16 = format!(":not({})", ["a"; 16].join(","));
        let wide = not16.repeat(16);
        assert!(Selector::parse(&wide).is_some());
        // Four such compounds in one selector: 1028, over the cap.
        let four = [wide.as_str(); 4].join(" ");
        assert!(Selector::parse(&four).is_none());
        // Nesting multiplies: 16 × 16 × 16 compounds.
        let nested = format!(":is({})", [wide.as_str(); 16].join(","));
        assert!(Selector::parse(&nested).is_none());
    }

    fn work(sel: &str, i: usize, budget: usize) -> (bool, usize) {
        let nodes = tree();
        let mut work = 0;
        let hit = Selector::parse(sel)
            .unwrap()
            .matches(T { nodes: &nodes, i }, &mut work, budget);
        (hit, work)
    }

    #[test]
    fn nested_compounds_are_charged() {
        // Element 2 is a `rect`: every `a` in the list is tested.
        let not16 = format!(":not({})", ["a"; 16].join(","));
        assert_eq!(work(&not16, 2, 10_000), (true, 17));
        assert_eq!(work(&not16.repeat(16), 2, 10_000), (true, 257));
        let is4 = format!(":is({})", [not16.as_str(); 4].join(","));
        assert_eq!(work(&format!(":not({is4})"), 2, 10_000), (false, 19));
        // Over budget the nested walk stops, and neither `:not()` nor
        // `:is()` reports a match.
        let (hit, w) = work(&not16.repeat(16), 2, 100);
        assert!(!hit && w <= 101, "{w}");
        let (hit, w) = work(&format!(":not({})", not16.repeat(16)), 2, 100);
        assert!(!hit && w <= 101, "{w}");
    }

    #[test]
    fn attribute_lookups_are_charged_by_their_cost() {
        // The rect has 2 attributes, so every lookup costs 1 + 2 units, hit
        // or miss, on top of the compound's unit; a hit adds 1 for its value.
        assert_eq!(work("[zz]", 2, 1000), (false, 3));
        assert_eq!(work("[fill]", 2, 1000), (true, 4));
        let not16 = format!(":not({})", ["[zz]"; 16].join(","));
        assert_eq!(work(&not16, 2, 1000), (true, 1 + 16 * 3));
        // Every probe compares up to the selector's name: a 128-byte name
        // costs 3 units per probe.
        let long = "z".repeat(128);
        assert_eq!(work(&format!("[{long}]"), 2, 1000), (false, 1 + 3 * 3 - 1));
        // Over budget the lookups stop.
        let (hit, w) = work(&not16.repeat(16), 2, 100);
        assert!(!hit && w <= 103, "{w}");
    }

    #[test]
    fn backtracking_is_budgeted() {
        let nodes = tree();
        let sel = Selector::parse(&"* ".repeat(30)).unwrap();
        let mut work = 0;
        let _ = sel.matches(T { nodes: &nodes, i: 3 }, &mut work, 50);
        assert!(work <= 60);
    }
}
