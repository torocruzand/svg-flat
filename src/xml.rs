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
//! has (`{uri}local`), and attribute prefixes bound to XLink become
//! `xlink:`. Names without a declaration are taken as SVG (and `xlink:` as
//! XLink), as browsers do for documents that omit `xmlns`.

use crate::SvgError;
use crate::lexer::{Progress, is_ws};
use std::collections::{HashMap, HashSet};

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// In-scope namespace declarations: a stack of URIs per prefix (`""` for
/// the default namespace). Lookups are O(1) and every declaration is pushed
/// and popped once, so the work is linear in the number of attributes.
#[derive(Default)]
struct Namespaces {
    map: HashMap<String, Vec<String>>,
}

impl Namespaces {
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
            self.map
                .entry(prefix.to_string())
                .or_default()
                .push(a.value.trim().to_string());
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

    fn uri(&self, prefix: &str) -> Option<&str> {
        if self.map.is_empty() {
            return None;
        }
        self.map
            .get(prefix)?
            .last()
            .map(String::as_str)
            .filter(|u| !u.is_empty())
    }

    /// The stored name of an element written `qname`.
    fn element_name(&self, qname: &str) -> String {
        let (prefix, local) = qname.split_once(':').unwrap_or(("", qname));
        match self.uri(prefix) {
            None | Some(SVG_NS) => local.to_string(),
            Some(uri) => format!("{{{uri}}}{local}"),
        }
    }

    /// Normalizes prefixed attribute names: XLink → `xlink:`, other bound
    /// namespaces (SVG's included: `svg:href` is not `href`) → `{uri}local`.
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
                Some(XLINK_NS) => a.name = format!("xlink:{local}"),
                Some(uri) => a.name = format!("{{{uri}}}{local}"),
            }
        }
    }
}

/// The local part of a stored element name (`{uri}local` or `local`).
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
