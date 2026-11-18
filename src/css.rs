//! CSS stylesheets: selector parsing and matching.
//!
//! Supported selectors: type, universal, `.class`, `#id`, attribute
//! selectors (`[a]`, `[a=v]`, `~=`, `|=`, `^=`, `$=`, `*=`), the structural
//! pseudo-classes `:first-child`, `:last-child`, `:only-child`, `:root` and
//! `:empty`, and the combinators descendant, `>`, `+` and `~`. Rules using
//! anything else (other pseudo-classes, pseudo-elements, `:not()`, …) are
//! skipped rather than guessed.
//!
//! Matching backtracks through descendant / sibling combinators; every
//! compound test is charged to a caller-provided work counter so hostile
//! selectors cannot cause unbounded work.

use crate::style::{Decl, filter_declarations, parse_declarations, strip_css_comments};
use std::sync::Arc;

/// Maximum compound selectors in one complex selector.
const MAX_COMPOUNDS: usize = 32;
/// Maximum attribute selectors / pseudo-classes in one compound.
const MAX_SIMPLE: usize = 16;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pseudo {
    FirstChild,
    LastChild,
    OnlyChild,
    Root,
    Empty,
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
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') || b >= 0x80
}

struct SelParser<'a> {
    s: &'a str,
    pos: usize,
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
        loop {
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
                    let name = self.ident()?;
                    c.pseudos.push(match name.to_ascii_lowercase().as_str() {
                        "first-child" => Pseudo::FirstChild,
                        "last-child" => Pseudo::LastChild,
                        "only-child" => Pseudo::OnlyChild,
                        "root" => Pseudo::Root,
                        "empty" => Pseudo::Empty,
                        _ => return None, // unsupported pseudo (incl. ::elements)
                    });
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

    fn selector(&mut self) -> Option<Selector> {
        let mut compounds = Vec::new();
        let mut combinators = Vec::new();
        self.skip_ws();
        loop {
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
        Some(Selector { compounds, combinators })
    }
}

impl Selector {
    pub(crate) fn parse(s: &str) -> Option<Selector> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        SelParser { s, pos: 0 }.selector()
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
            s.0 += c.id.is_some() as u32;
            s.1 += (c.classes.len() + c.attrs.len() + c.pseudos.len()) as u32;
            s.2 += c.tag.is_some() as u32;
        }
        s
    }

    /// Matches the selector against `el`, charging every compound test to
    /// `work`. Returns `false` (no match) once `work` exceeds `budget`.
    pub(crate) fn matches<E: Element>(&self, el: E, work: &mut usize, budget: usize) -> bool {
        self.match_from(self.compounds.len() - 1, el, work, budget)
    }

    fn match_from<E: Element>(&self, i: usize, el: E, work: &mut usize, budget: usize) -> bool {
        *work = work.saturating_add(1);
        if *work > budget || !compound_matches(&self.compounds[i], el, work) {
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

fn compound_matches<E: Element>(c: &Compound, el: E, work: &mut usize) -> bool {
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
    for a in &c.attrs {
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
    })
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

/// Parses a stylesheet into rules. At-rules (`@media`, `@import`, …) are
/// skipped: nothing is ever fetched.
pub(crate) fn parse_stylesheet(css: &str, out: &mut Vec<CssRule>) {
    let css = strip_css_comments(css);
    let mut rest = css.as_str();
    while let Some(open) = rest.find('{') {
        let prelude = rest[..open].trim();
        // Find the matching close brace (nested blocks for at-rules).
        let mut depth = 0usize;
        let mut close = None;
        for (i, ch) in rest[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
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
        if !prelude.starts_with('@') {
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
            ":not(a)",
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
            &mut rules,
        );
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].important.len(), 1);
        assert_eq!(rules[0].declarations.len(), 1);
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
