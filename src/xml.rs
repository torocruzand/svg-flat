//! A small, hardened, non-recursive XML tokenizer / tree builder.
//!
//! Supports elements, attributes, text, CDATA, comments, processing
//! instructions and DOCTYPE (skipped). Only the five predefined entities and
//! numeric character references are expanded: custom `<!ENTITY>` declarations
//! are never expanded, which makes "billion laughs" style attacks impossible.
//!
//! Namespace prefixes are resolved against the `xmlns` / `xmlns:*`
//! declarations in scope: elements in the SVG namespace keep their local
//! name, elements bound to another namespace get a name no SVG element
//! has (`{#k}local`, where `k` indexes the parse's table of distinct
//! namespace URIs), and attribute prefixes bound to XLink become
//! `xlink:`. Names without a declaration are taken as SVG (and `xlink:` as
//! XLink), as browsers do for documents that omit `xmlns`.
//!
//! Namespace URIs are interned: each distinct URI is stored once per parse
//! and names carry its small index, so a name is O(local name) long however
//! long the URI is. The table is bounded by [`MAX_NAMESPACES`] entries of at
//! most [`MAX_COMPARED_URI_LEN`] bytes each, and by [`MAX_NAMESPACE_BYTES`]
//! in total; any URI past those bounds is foreign and shares one index.

use crate::SvgError;
use crate::lexer::{Progress, is_ws};
use std::collections::{HashMap, HashSet};

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// Longest namespace URI that is compared and interned. Longer URIs cannot
/// be SVG or XLink, so they are foreign without being hashed or stored.
pub(crate) const MAX_COMPARED_URI_LEN: usize = 512;
/// Most distinct namespace URIs interned per parse.
pub(crate) const MAX_NAMESPACES: usize = 4096;
/// Budget of interned namespace URI bytes per parse.
pub(crate) const MAX_NAMESPACE_BYTES: usize = 256 * 1024;

/// Index of an interned namespace URI.
type NsId = u32;
const NS_SVG: NsId = 0;
const NS_XLINK: NsId = 1;
/// Shared index of every foreign URI that is not interned: longer than
/// [`MAX_COMPARED_URI_LEN`], or past the table's count or byte budget.
const NS_OTHER: NsId = 2;

/// In-scope namespace declarations: a stack of interned URIs per prefix
/// (`""` for the default namespace; `None` for an empty URI, which
/// undeclares the prefix). Lookups are O(1) and every declaration is
/// pushed and popped once, so the work is linear in the number of
/// attributes. Each distinct URI is stored once, in `interned`.
#[derive(Default)]
struct Namespaces {
    map: HashMap<String, Vec<Option<NsId>>>,
    interned: HashMap<Box<str>, NsId>,
    interned_bytes: usize,
}

impl Namespaces {
    /// The index of `uri`, interning it within the table's bounds.
    fn intern(&mut self, uri: &str) -> Option<NsId> {
        if uri.is_empty() {
            return None;
        }
        if uri.len() > MAX_COMPARED_URI_LEN {
            return Some(NS_OTHER);
        }
        if uri == SVG_NS {
            return Some(NS_SVG);
        }
        if uri == XLINK_NS {
            return Some(NS_XLINK);
        }
        if let Some(&id) = self.interned.get(uri) {
            return Some(id);
        }
        let bytes = self.interned_bytes.saturating_add(uri.len());
        if self.interned.len() >= MAX_NAMESPACES || bytes > MAX_NAMESPACE_BYTES {
            return Some(NS_OTHER);
        }
        // Bounded by `MAX_NAMESPACES`, so the index fits with room to spare.
        let id = NsId::try_from(self.interned.len()).map_or(NS_OTHER, |n| n.saturating_add(NS_OTHER + 1));
        self.interned.insert(uri.into(), id);
        self.interned_bytes = bytes;
        Some(id)
    }

    /// Pushes the declarations among `attrs`; returns their prefixes.
    fn declare(&mut self, attrs: &[Attribute]) -> Vec<String> {
        let mut declared = Vec::new();
        for a in attrs {
            let prefix = if a.name == "xmlns" {
                ""
            } else if let Some(p) = a.name.strip_prefix("xmlns:") {
                p
            } else {
                continue;
            };
            let id = self.intern(a.value.trim());
            match self.map.get_mut(prefix) {
                Some(stack) => stack.push(id),
                None => {
                    self.map.insert(prefix.to_string(), vec![id]);
                }
            }
            declared.push(prefix.to_string());
        }
        declared
    }

    fn undeclare(&mut self, declared: Vec<String>) {
        for prefix in declared {
            if let Some(v) = self.map.get_mut(&prefix) {
                v.pop();
            }
        }
    }

    fn uri(&self, prefix: &str) -> Option<NsId> {
        if self.map.is_empty() {
            return None;
        }
        self.map.get(prefix)?.last().copied().flatten()
    }

    /// The stored name of an element written `qname`.
    fn element_name(&self, qname: &str) -> String {
        let (prefix, local) = qname.split_once(':').unwrap_or(("", qname));
        match self.uri(prefix) {
            None | Some(NS_SVG) => local.to_string(),
            Some(id) => foreign_name(id, local),
        }
    }

    /// Normalizes prefixed attribute names: XLink → `xlink:`, other bound
    /// namespaces (SVG's included: `svg:href` is not `href`) → `{#k}local`.
    fn rename_attrs(&self, attrs: &mut [Attribute]) {
        for a in attrs {
            let Some((prefix, local)) = a.name.split_once(':') else {
                continue;
            };
            if prefix == "xmlns" || prefix == "xml" {
                continue;
            }
            match self.uri(prefix) {
                None => {}
                Some(NS_XLINK) => a.name = format!("xlink:{local}"),
                Some(id) => a.name = foreign_name(id, local),
            }
        }
    }
}

/// The stored name of `local` in the namespace interned as `id`.
fn foreign_name(id: NsId, local: &str) -> String {
    format!("{{#{id}}}{local}")
}

/// The local part of a stored element name (`{#k}local` or `local`).
fn stored_local(name: &str) -> &str {
    name.rfind('}').map_or(name, |i| &name[i + 1..])
}

/// Index of a node in [`XmlTree::nodes`].
pub(crate) type NodeId = usize;

#[derive(Clone, Debug)]
pub(crate) struct Attribute {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug)]
pub(crate) enum NodeKind {
    Element { name: String, attrs: Vec<Attribute> },
    Text(String),
}

#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub kind: NodeKind,
    pub children: Vec<NodeId>,
}

#[derive(Clone, Debug)]
pub(crate) struct XmlTree {
    pub nodes: Vec<Node>,
    pub root: NodeId,
}

fn xml_err(position: usize, message: &str) -> SvgError {
    SvgError::Xml {
        position,
        message: message.to_string(),
    }
}

fn find(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if from > hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// Expands predefined and numeric entity references.
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        // Bounded lookahead: never rescan the whole input for every '&'.
        let semi = after.as_bytes().iter().take(13).position(|&b| b == b';');
        let decoded = semi.and_then(|semi| {
            let ent = &after[..semi];
            let ch = match ent {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => {
                    let num = if let Some(h) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                        u32::from_str_radix(h, 16).ok()
                    } else if let Some(d) = ent.strip_prefix('#') {
                        d.parse::<u32>().ok()
                    } else {
                        None
                    };
                    num.map(|n| char::from_u32(n).unwrap_or('\u{FFFD}'))
                }
            };
            ch.map(|c| (c, semi))
        });
        match decoded {
            Some((c, semi)) => {
                out.push(c);
                rest = &after[semi + 1..];
            }
            None => {
                // Unknown entity (possibly user-declared): keep it literally.
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn local_name(name: &str) -> &str {
    match name.rfind(':') {
        Some(i) => &name[i + 1..],
        None => name,
    }
}

fn is_name_end(b: u8) -> bool {
    is_ws(b) || matches!(b, b'/' | b'>' | b'=')
}

/// Parses `input` into a tree, enforcing node-count and depth limits.
pub(crate) fn parse(
    input: &str,
    max_nodes: usize,
    max_depth: usize,
    max_attributes: usize,
) -> Result<XmlTree, SvgError> {
    let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let b = input.as_bytes();
    let len = b.len();
    let mut nodes: Vec<Node> = Vec::new();
    let mut stack: Vec<NodeId> = Vec::new();
    // Namespace prefixes declared by each open element (parallel to `stack`).
    let mut scopes: Vec<Vec<String>> = Vec::new();
    let mut ns = Namespaces::default();
    let mut root: Option<NodeId> = None;
    let mut element_count = 0usize;
    let mut i = 0usize;

    let element_name = |nodes: &Vec<Node>, id: NodeId| -> String {
        match &nodes[id].kind {
            NodeKind::Element { name, .. } => name.clone(),
            NodeKind::Text(_) => String::new(),
        }
    };

    let mut progress = Progress::default();
    while i < len {
        if !progress.advanced(i) {
            return Err(xml_err(i, "parser made no progress"));
        }
        if b[i] == b'<' {
            if b[i..].starts_with(b"<!--") {
                let end = find(b, i + 4, b"-->").ok_or_else(|| xml_err(i, "unterminated comment"))?;
                i = end + 3;
            } else if b[i..].starts_with(b"<![CDATA[") {
                let end = find(b, i + 9, b"]]>").ok_or_else(|| xml_err(i, "unterminated CDATA section"))?;
                let text = &input[i + 9..end];
                match stack.last() {
                    Some(&parent) => {
                        if !text.is_empty() {
                            push_text(&mut nodes, parent, text.to_string(), &mut element_count, max_nodes)?;
                        }
                    }
                    None => return Err(xml_err(i, "CDATA outside of root element")),
                }
                i = end + 3;
            } else if b[i..].starts_with(b"<?") {
                let end = find(b, i + 2, b"?>").ok_or_else(|| xml_err(i, "unterminated processing instruction"))?;
                i = end + 2;
            } else if b[i..].starts_with(b"<!") {
                // DOCTYPE or other declaration; skip, honouring quotes and an
                // internal subset in brackets. Entities are never expanded.
                let start = i;
                let mut j = i + 2;
                let mut bracket = 0i32;
                let mut quote: Option<u8> = None;
                loop {
                    if j >= len {
                        return Err(xml_err(start, "unterminated declaration"));
                    }
                    let c = b[j];
                    match quote {
                        Some(q) => {
                            if c == q {
                                quote = None;
                            }
                        }
                        None => match c {
                            b'"' | b'\'' => quote = Some(c),
                            b'[' => bracket += 1,
                            b']' => bracket -= 1,
                            b'>' if bracket <= 0 => break,
                            _ => {}
                        },
                    }
                    j += 1;
                }
                i = j + 1;
            } else if b[i..].starts_with(b"</") {
                let start = i;
                let mut j = i + 2;
                while j < len && !is_name_end(b[j]) {
                    j += 1;
                }
                let name = local_name(&input[i + 2..j]);
                while j < len && is_ws(b[j]) {
                    j += 1;
                }
                if j >= len || b[j] != b'>' {
                    return Err(xml_err(start, "malformed end tag"));
                }
                let open = stack.pop().ok_or_else(|| xml_err(start, "unexpected end tag"))?;
                if stored_local(&element_name(&nodes, open)) != name {
                    return Err(xml_err(start, "mismatched end tag"));
                }
                if let Some(declared) = scopes.pop() {
                    ns.undeclare(declared);
                }
                i = j + 1;
            } else {
                // Start tag.
                let start = i;
                let mut j = i + 1;
                while j < len && !is_name_end(b[j]) {
                    j += 1;
                }
                if j == i + 1 {
                    return Err(xml_err(start, "invalid tag name"));
                }
                let qname = &input[i + 1..j];
                let mut attrs: Vec<Attribute> = Vec::new();
                let mut seen: Option<HashSet<String>> = None;
                let self_closing;
                let mut attr_progress = Progress::default();
                loop {
                    if !attr_progress.advanced(j) {
                        return Err(xml_err(j, "parser made no progress in start tag"));
                    }
                    while j < len && is_ws(b[j]) {
                        j += 1;
                    }
                    if j >= len {
                        return Err(xml_err(start, "unterminated start tag"));
                    }
                    if b[j] == b'>' {
                        self_closing = false;
                        j += 1;
                        break;
                    }
                    if b[j] == b'/' {
                        if j + 1 < len && b[j + 1] == b'>' {
                            self_closing = true;
                            j += 2;
                            break;
                        }
                        return Err(xml_err(j, "unexpected '/' in start tag"));
                    }
                    let an_start = j;
                    while j < len && !is_name_end(b[j]) {
                        j += 1;
                    }
                    if j == an_start {
                        return Err(xml_err(j, "invalid attribute name"));
                    }
                    let aname = &input[an_start..j];
                    while j < len && is_ws(b[j]) {
                        j += 1;
                    }
                    if j >= len || b[j] != b'=' {
                        return Err(xml_err(j, "expected '=' after attribute name"));
                    }
                    j += 1;
                    while j < len && is_ws(b[j]) {
                        j += 1;
                    }
                    if j >= len || (b[j] != b'"' && b[j] != b'\'') {
                        return Err(xml_err(j, "expected quoted attribute value"));
                    }
                    let q = b[j];
                    let v_start = j + 1;
                    let v_end = b[v_start..]
                        .iter()
                        .position(|&c| c == q)
                        .map(|p| p + v_start)
                        .ok_or_else(|| xml_err(j, "unterminated attribute value"))?;
                    if attrs.len() >= max_attributes {
                        return Err(SvgError::TooManyAttributes { limit: max_attributes });
                    }
                    // Duplicate attributes: the first one wins. Linear scan for
                    // the common case, a hash set beyond a few attributes.
                    let duplicate = if attrs.len() < 16 {
                        attrs.iter().any(|a| a.name == aname)
                    } else {
                        let seen = seen.get_or_insert_with(|| attrs.iter().map(|a| a.name.clone()).collect());
                        !seen.insert(aname.to_string())
                    };
                    if !duplicate {
                        attrs.push(Attribute {
                            name: aname.to_string(),
                            value: decode_entities(&input[v_start..v_end]),
                        });
                    }
                    j = v_end + 1;
                }
                let declared = ns.declare(&attrs);
                let name = ns.element_name(qname);
                ns.rename_attrs(&mut attrs);
                if self_closing {
                    ns.undeclare(declared);
                } else {
                    scopes.push(declared);
                }
                element_count += 1;
                if element_count > max_nodes {
                    return Err(SvgError::TooManyNodes { limit: max_nodes });
                }
                let id = nodes.len();
                let parent = stack.last().copied();
                match parent {
                    Some(p) => nodes[p].children.push(id),
                    None => {
                        if root.is_some() {
                            return Err(xml_err(start, "multiple root elements"));
                        }
                        root = Some(id);
                    }
                }
                nodes.push(Node {
                    kind: NodeKind::Element { name, attrs },
                    children: Vec::new(),
                });
                if !self_closing {
                    stack.push(id);
                    if stack.len() > max_depth {
                        return Err(SvgError::TooDeep { limit: max_depth });
                    }
                }
                i = j;
            }
        } else {
            let start = i;
            let end = b[i..].iter().position(|&c| c == b'<').map(|p| p + i).unwrap_or(len);
            let raw = &input[start..end];
            let whitespace_only = raw.bytes().all(is_ws);
            match stack.last() {
                Some(&parent) => {
                    let pname = element_name(&nodes, parent);
                    let keep = !whitespace_only || matches!(pname.as_str(), "text" | "tspan" | "textPath");
                    if keep {
                        push_text(&mut nodes, parent, decode_entities(raw), &mut element_count, max_nodes)?;
                    }
                }
                None => {
                    if !whitespace_only {
                        return Err(xml_err(start, "text outside of root element"));
                    }
                }
            }
            i = end;
        }
    }
    if !stack.is_empty() {
        return Err(xml_err(len, "unclosed element"));
    }
    let root = root.ok_or_else(|| xml_err(0, "no root element"))?;
    Ok(XmlTree { nodes, root })
}

fn push_text(
    nodes: &mut Vec<Node>,
    parent: NodeId,
    text: String,
    count: &mut usize,
    max_nodes: usize,
) -> Result<(), SvgError> {
    *count += 1;
    if *count > max_nodes {
        return Err(SvgError::TooManyNodes { limit: max_nodes });
    }
    let id = nodes.len();
    nodes[parent].children.push(id);
    nodes.push(Node {
        kind: NodeKind::Text(text),
        children: Vec::new(),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(t: &XmlTree, id: NodeId) -> &str {
        match &t.nodes[id].kind {
            NodeKind::Element { name, .. } => name,
            NodeKind::Text(s) => s,
        }
    }

    #[test]
    fn parses_basic_tree() {
        let t = parse(
            "<?xml version='1.0'?><!DOCTYPE svg [<!ENTITY a 'b'>]><!-- c --><svg:svg a=\"1 &amp; 2\"><g/><text>x &lt; y<![CDATA[<z>]]></text></svg:svg>",
            100,
            10,
            64,
        )
        .unwrap();
        assert_eq!(name(&t, t.root), "svg");
        match &t.nodes[t.root].kind {
            NodeKind::Element { attrs, .. } => assert_eq!(attrs[0].value, "1 & 2"),
            _ => panic!(),
        }
        let kids = &t.nodes[t.root].children;
        assert_eq!(name(&t, kids[0]), "g");
        let text = &t.nodes[kids[1]].children;
        assert_eq!(name(&t, text[0]), "x < y");
        assert_eq!(name(&t, text[1]), "<z>");
    }

    #[test]
    fn entities() {
        assert_eq!(decode_entities("&#65;&#x42;&unknown;&amp;"), "AB&unknown;&");
        assert_eq!(decode_entities("&#xFFFFFFFF;"), "\u{FFFD}");
        assert_eq!(decode_entities("a & b"), "a & b");
    }

    #[test]
    fn rejects_malformed() {
        for bad in [
            "",
            "<svg>",
            "<svg></g>",
            "<svg a=1></svg>",
            "<svg a='1></svg>",
            "<svg/><svg/>",
            "text<svg/>",
            "<svg><!-- </svg>",
            "<",
            "<svg a></svg>",
            "</svg>",
        ] {
            assert!(parse(bad, 100, 10, 64).is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn limits() {
        let deep = "<g>".repeat(50) + &"</g>".repeat(50);
        assert!(matches!(parse(&deep, 1000, 20, 64), Err(SvgError::TooDeep { .. })));
        let many = format!("<svg>{}</svg>", "<g/>".repeat(50));
        assert!(matches!(parse(&many, 10, 20, 64), Err(SvgError::TooManyNodes { .. })));
    }

    #[test]
    fn predefined_entities() {
        let t = parse("<t>&lt;&gt;&amp;&quot;&apos;</t>", 10, 10, 8).unwrap();
        let root = t.root;
        assert_eq!(name(&t, t.nodes[root].children[0]), "<>&\"'");
    }

    /// Total bytes of element and attribute names: the parse heap that a
    /// long namespace URI used to multiply.
    fn name_bytes(t: &XmlTree) -> usize {
        t.nodes
            .iter()
            .map(|n| match &n.kind {
                NodeKind::Element { name, attrs } => name.len() + attrs.iter().map(|a| a.name.len()).sum::<usize>(),
                NodeKind::Text(_) => 0,
            })
            .sum()
    }

    fn attr_names(t: &XmlTree, id: NodeId) -> Vec<&str> {
        match &t.nodes[id].kind {
            NodeKind::Element { attrs, .. } => attrs.iter().map(|a| a.name.as_str()).collect(),
            NodeKind::Text(_) => Vec::new(),
        }
    }

    #[test]
    fn long_namespace_uris_are_not_copied_into_names() {
        // Phase 19 N1: every foreign name held its own copy of the URI.
        let n = if cfg!(miri) { 20 } else { 2000 };
        for uri_len in [100, 600, 50_000] {
            let uri = format!("u:{}", "A".repeat(uri_len));
            let doc = format!(
                r#"<svg xmlns="{SVG_NS}" xmlns:x="{uri}">{}</svg>"#,
                r#"<x:a x:b="" x:c=""/>"#.repeat(n)
            );
            let t = parse(&doc, 10 * n, 10, 64).unwrap();
            assert_eq!(name(&t, t.root), "svg");
            // Three names of one byte each plus a `{#k}` prefix per element.
            let bytes = name_bytes(&t);
            assert!(bytes <= 3 + 64 + n * 3 * 8, "{uri_len}: {bytes} name bytes");
            let a = t.nodes[t.root].children[0];
            assert_eq!(stored_local(name(&t, a)), "a");
            assert!(name(&t, a).starts_with("{#"));
            for an in attr_names(&t, a) {
                assert!(an.starts_with("{#") && an.len() <= 8, "{an}");
            }
        }
    }

    #[test]
    fn namespaces_are_interned_by_uri() {
        let doc = format!(
            r#"<svg xmlns="{SVG_NS}" xmlns:p="urn:a" xmlns:q="urn:b" xmlns:l="{XLINK_NS}">
            <p:e/><q:e/><g xmlns:q="urn:a"><q:e q:k="" l:href=""/></g><r:e xmlns:r="urn:b"/>
            <svg:e xmlns:svg="{SVG_NS}" svg:href=""/><x:e xmlns:x=""/></svg>"#
        );
        let t = parse(&doc, 100, 10, 64).unwrap();
        let kids = &t.nodes[t.root].children;
        let pe = name(&t, kids[0]).to_string();
        let qe = name(&t, kids[1]).to_string();
        assert_ne!(pe, qe, "distinct URIs get distinct names");
        let inner = t.nodes[kids[2]].children[0];
        assert_eq!(name(&t, inner), pe, "the same URI under another prefix");
        assert_eq!(name(&t, kids[3]), qe);
        let ak = attr_names(&t, inner);
        assert_eq!(ak[0], format!("{}k", &pe[..pe.len() - 1]));
        assert_eq!(ak[1], "xlink:href");
        // SVG elements keep their local name; `svg:href` is not `href`.
        assert_eq!(name(&t, kids[4]), "e");
        let svg_attrs = attr_names(&t, kids[4]);
        assert!(svg_attrs[1].starts_with("{#") && svg_attrs[1].ends_with("}href"));
        // An empty URI undeclares the prefix: the name is taken as SVG.
        assert_eq!(name(&t, kids[5]), "e");
    }

    #[test]
    fn overlong_and_excess_namespaces_share_one_foreign_index() {
        // A URI past the compare cap is foreign, even with an SVG prefix.
        let long = format!("{SVG_NS}{}", "/".repeat(MAX_COMPARED_URI_LEN));
        let other = format!("u:{}", "B".repeat(MAX_COMPARED_URI_LEN));
        let doc = format!(r#"<svg><a:e xmlns:a="{long}"/><b:e xmlns:b="{other}"/></svg>"#);
        let t = parse(&doc, 100, 10, 64).unwrap();
        let kids = &t.nodes[t.root].children;
        assert_eq!(name(&t, kids[0]), foreign_name(NS_OTHER, "e"));
        assert_eq!(name(&t, kids[1]), foreign_name(NS_OTHER, "e"));
        // Exactly at the cap, a URI is still interned on its own.
        let at_cap = format!("u:{}", "C".repeat(MAX_COMPARED_URI_LEN - 2));
        let t = parse(&format!(r#"<c:e xmlns:c="{at_cap}"/>"#), 10, 10, 8).unwrap();
        assert_ne!(name(&t, t.root), foreign_name(NS_OTHER, "e"));

        // The table holds at most `MAX_NAMESPACES` URIs and
        // `MAX_NAMESPACE_BYTES`; later URIs share `NS_OTHER`.
        let mut ns = Namespaces::default();
        let n = if cfg!(miri) { 64 } else { MAX_NAMESPACES };
        for i in 0..n {
            let id = ns.intern(&format!("urn:{i}"));
            assert!(id.is_some_and(|id| id > NS_OTHER), "{i}");
        }
        if !cfg!(miri) {
            assert_eq!(ns.intern("urn:one-too-many"), Some(NS_OTHER));
        }
        assert_eq!(ns.intern("urn:0"), Some(NS_OTHER + 1), "known URIs keep their index");
        assert_eq!(ns.intern(SVG_NS), Some(NS_SVG));
        assert_eq!(ns.intern(XLINK_NS), Some(NS_XLINK));
        assert_eq!(ns.intern(""), None);
        let mut ns = Namespaces::default();
        let big = "D".repeat(MAX_COMPARED_URI_LEN);
        let fit = MAX_NAMESPACE_BYTES / MAX_COMPARED_URI_LEN;
        let n = if cfg!(miri) { 4 } else { fit };
        for i in 0..n {
            assert_ne!(ns.intern(&format!("{i:04}{}", &big[4..])), Some(NS_OTHER), "{i}");
        }
        if !cfg!(miri) {
            assert_eq!(ns.intern(&format!("{fit:04}{}", &big[4..])), Some(NS_OTHER));
            assert!(ns.interned_bytes <= MAX_NAMESPACE_BYTES);
        }
    }

    #[test]
    fn foreign_end_tags_match_by_local_name() {
        let doc = r#"<svg xmlns:x="urn:x"><x:g><x:a></x:a></x:g></svg>"#;
        assert!(parse(doc, 10, 10, 8).is_ok());
        let bad = r#"<svg xmlns:x="urn:x"><x:g></x:a></svg>"#;
        assert!(parse(bad, 10, 10, 8).is_err());
    }

    #[test]
    fn limits_are_exact() {
        // Two elements and one text node; the root is depth 1, <g> depth 2.
        let doc = "<svg><g>x</g></svg>";
        assert!(parse(doc, 3, 2, 8).is_ok());
        assert!(matches!(parse(doc, 2, 2, 8), Err(SvgError::TooManyNodes { limit: 2 })));
        assert!(matches!(parse(doc, 3, 1, 8), Err(SvgError::TooDeep { limit: 1 })));
        // Element count alone (no text): <svg/> + two <g/>.
        assert!(parse("<svg><g/><g/></svg>", 3, 1, 8).is_ok());
        assert!(matches!(
            parse("<svg><g/><g/></svg>", 2, 1, 8),
            Err(SvgError::TooManyNodes { limit: 2 })
        ));
    }
}
