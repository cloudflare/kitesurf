// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The DOM serializer: HTML markup for outerHTML, innerHTML and getHTML, and XML for a document
//! parsed as XML.

use markup5ever::{local_name, LocalName};
use rustc_hash::FxHashSet;

use crate::element::{AttrPool, ElementData, FormControlState, NamespaceId};
use crate::{Document, NodeId, NodeKind};

pub(crate) const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Serializer output. A count pass sizes the `String` exactly, because growing a document-sized
/// `String` by doubling raised the Wasm high-water mark by about twice its size.
pub trait HtmlSink {
    fn push_str(&mut self, s: &str);
    fn push(&mut self, ch: char) {
        self.push_str(ch.encode_utf8(&mut [0; 4]));
    }
}

impl HtmlSink for String {
    #[inline]
    fn push_str(&mut self, s: &str) {
        String::push_str(self, s);
    }
    #[inline]
    fn push(&mut self, ch: char) {
        String::push(self, ch);
    }
}

struct ByteCount(usize);

impl HtmlSink for ByteCount {
    #[inline]
    fn push_str(&mut self, s: &str) {
        self.0 += s.len();
    }
    #[inline]
    fn push(&mut self, ch: char) {
        self.0 += ch.len_utf8();
    }
}

/// A step of a serialization that resumes across calls, so it holds ids rather than borrows.
#[derive(Clone, Copy)]
pub enum StreamStep {
    Open(NodeId),
    RawText(NodeId),
    Close(NodeId),
}

// `Markup` is what outerHTML returns: the attributes as they are. `Snapshot` also carries the
// checkedness a script or a click set, for a reader that parses the text into a new document.
#[derive(Clone, Copy, PartialEq)]
pub enum HtmlForm {
    Markup,
    Snapshot,
}

/// A shadow root's options, written as the attributes of its declarative template.
#[derive(Clone, Copy)]
pub struct ShadowRootMarkup {
    closed: bool,
    delegates_focus: bool,
    serializable: bool,
    clonable: bool,
}

pub type ShadowRootsMarkup = std::collections::HashMap<NodeId, ShadowRootMarkup>;

impl ShadowRootMarkup {
    /// Flag bits from JS: closed (1), delegatesFocus (2), serializable (4), clonable (8).
    pub fn from_bits(bits: u8) -> Self {
        Self {
            closed: bits & 1 != 0,
            delegates_focus: bits & 2 != 0,
            serializable: bits & 4 != 0,
            clonable: bits & 8 != 0,
        }
    }

    /// The template's start tag, in the attribute order of the HTML serialization algorithm.
    fn start_tag(self) -> [&'static str; 5] {
        let pick = |on: bool, s: &'static str| if on { s } else { "" };
        [
            if self.closed {
                "<template shadowrootmode=\"closed\""
            } else {
                "<template shadowrootmode=\"open\""
            },
            pick(self.delegates_focus, " shadowrootdelegatesfocus=\"\""),
            pick(self.serializable, " shadowrootserializable=\"\""),
            pick(self.clonable, " shadowrootclonable=\"\""),
            ">",
        ]
    }
}

/// A moved template's contents, by template element, for the serializer.
pub type TemplateContents = std::collections::HashMap<NodeId, NodeId>;

/// Everything a serialization reads besides the node it starts from.
#[derive(Clone, Copy)]
pub struct HtmlContext<'a> {
    pub doc: &'a Document,
    pub form: HtmlForm,
    pub doctype: &'a str,
    pub scripting: bool,
    pub templates: &'a TemplateContents,
    // getHTML's shadow roots to write as declarative `<template shadowrootmode>` children.
    pub shadow_roots: Option<&'a ShadowRootsMarkup>,
    // A page script can create a comment that closes or reopens markup; the document's own
    // serializer escapes it, while outerHTML writes comment data as the HTML spec says.
    pub escape_comments: bool,
}

/// The node whose children to write: a moved template's content, or none for a template this
/// walk already entered (in `entered`), which means the content holds its own template.
pub fn serialized_children(
    doc: &Document,
    templates: &TemplateContents,
    node: NodeId,
    entered: &mut FxHashSet<NodeId>,
) -> Option<NodeId> {
    let is_template = doc
        .element(node)
        .is_some_and(|data| *doc.tag_name(data) == local_name!("template"));
    if !is_template {
        return Some(node);
    }
    let contents = templates
        .get(&node)
        .copied()
        .filter(|&id| doc.links(id).is_some())
        .or_else(|| {
            doc.template_contents(node)
                .filter(|&id| doc.links(id).is_some())
        });
    let Some(contents) = contents else {
        return Some(node);
    };
    if !entered.insert(node) {
        return None;
    }
    Some(contents)
}

/// The node whose light children DOM reads expose: a parsed template's contents fragment while
/// it still holds the parsed children, then the template element's own children.
pub fn children_parent(doc: &Document, node: NodeId) -> NodeId {
    let is_template = doc
        .element(node)
        .is_some_and(|data| data.ns().is_html() && &**doc.tag_name(data) == "template");
    if !is_template {
        return node;
    }
    doc.template_contents(node)
        .filter(|&id| {
            doc.links(id)
                .is_some_and(|links| links.first_child().is_some())
        })
        .unwrap_or(node)
}

/// The shadow root of `host` that this serialization writes, if any.
fn shadow_root_to_write(cx: HtmlContext<'_>, host: NodeId) -> Option<(NodeId, ShadowRootMarkup)> {
    let roots = cx.shadow_roots?;
    let id = cx.doc.attached_shadow_root_id(host)?;
    cx.doc.links(id)?;
    Some((id, *roots.get(&id)?))
}

/// Serialize `node` and its descendants as the document itself writes them.
pub fn serialize_outer_html(doc: &Document, node: NodeId) -> String {
    let templates = TemplateContents::new();
    let cx = document_context(doc, &templates);
    serialize_exact(cx, node, write_node_outer_html, 0)
}

/// Serialize `node`'s children as the document itself writes them.
pub fn serialize_inner_html(doc: &Document, node: NodeId) -> String {
    let templates = TemplateContents::new();
    let cx = document_context(doc, &templates);
    serialize_exact(cx, node, write_inner_html, 0)
}

fn document_context<'a>(doc: &'a Document, templates: &'a TemplateContents) -> HtmlContext<'a> {
    HtmlContext {
        doc,
        form: HtmlForm::Markup,
        doctype: "",
        scripting: doc.scripting(),
        templates,
        shadow_roots: None,
        escape_comments: true,
    }
}

/// Runs the same writer twice: once to count bytes, then into a `String` with that capacity
/// plus `spare` bytes.
pub fn serialize_exact<'a>(
    cx: HtmlContext<'a>,
    node: NodeId,
    write: fn(HtmlContext<'a>, NodeId, &mut dyn HtmlSink),
    spare: usize,
) -> String {
    let mut bytes = ByteCount(0);
    write(cx, node, &mut bytes);
    let mut out = String::with_capacity(bytes.0 + spare);
    write(cx, node, &mut out);
    debug_assert_eq!(out.len(), bytes.0);
    out
}

/// `outerHTML` of `node`. A document or shadow root has no markup of its own, so it
/// serializes its children.
pub fn write_node_outer_html(cx: HtmlContext<'_>, node: NodeId, out: &mut dyn HtmlSink) {
    let mut entered = FxHashSet::default();
    write_outer_html(cx, node, out, &mut entered);
}

pub fn write_inner_html(cx: HtmlContext<'_>, node: NodeId, out: &mut dyn HtmlSink) {
    let raw_text = cx
        .doc
        .element(node)
        .is_some_and(|data| is_raw_text_element(cx.doc, data, cx.scripting));
    let mut entered = FxHashSet::default();
    let mut stack = Vec::new();
    if let Some((root, markup)) = shadow_root_to_write(cx, node) {
        for part in markup.start_tag() {
            out.push_str(part);
        }
        if let Some(children) = serialized_children(cx.doc, cx.templates, node, &mut entered) {
            push_stream_children(cx.doc, children, raw_text, &mut stack);
        }
        stack.push(StreamStep::Close(root));
        push_stream_children(cx.doc, root, false, &mut stack);
    } else if let Some(children) = serialized_children(cx.doc, cx.templates, node, &mut entered) {
        push_stream_children(cx.doc, children, raw_text, &mut stack);
    }
    write_steps(cx, &mut stack, out, &mut entered);
}

fn is_tree_root(doc: &Document, node: NodeId) -> bool {
    doc.links(node)
        .is_some_and(|links| matches!(links.kind, NodeKind::Document | NodeKind::ShadowRoot))
}

/// Whether `s` matches the JS regex `/^(?:\s|<!--(?:(?!-->)[\s\S])*-->)*<!doctype\b/i`, the
/// page-script source scan: whitespace and comments, each comment ending at its first `-->`.
pub fn matches_leading_doctype(s: &str) -> bool {
    leading_doctype(s, true) == Some(true)
}

/// [`matches_leading_doctype`] where `s` may be only a prefix (`complete` false) of the input;
/// `None` when that prefix is too short to decide.
pub fn leading_doctype(s: &str, complete: bool) -> Option<bool> {
    // "<!doctype" plus the byte that must not continue the word.
    const LOOKAHEAD: usize = 10;
    // Running out of input decides only when `s` is the whole input.
    let undecided = if complete { Some(false) } else { None };
    let bytes = s.as_bytes();
    let mut i = 0;
    loop {
        let rest = &bytes[i..];
        if !complete && rest.len() < LOOKAHEAD {
            return None;
        }
        if rest.len() >= 9
            && rest[..9].eq_ignore_ascii_case(b"<!doctype")
            && !rest
                .get(9)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            return Some(true);
        }
        if rest.starts_with(b"<!--") {
            // The body starts after the opener, so `<!---->` is one empty comment.
            let Some(end) = rest[4..].windows(3).position(|w| w == b"-->") else {
                return undecided;
            };
            i += 4 + end + 3;
            continue;
        }
        match s[i..].chars().next() {
            Some(ch) if is_js_whitespace(ch) => i += ch.len_utf8(),
            Some(_) => return Some(false),
            None => return undecided,
        }
    }
}

/// JS `\s` outside Unicode mode.
fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// Pops the namespace scope `node` opened when it is the innermost one.
fn close_xml_scope(
    node: NodeId,
    scope: &mut Vec<(String, String)>,
    scope_lens: &mut Vec<(NodeId, usize)>,
) {
    let Some(&(open, len)) = scope_lens.last() else {
        return;
    };
    if open != node {
        return;
    }
    scope.truncate(len);
    scope_lens.pop();
}

/// Writes the pending `StreamStep` stack in order, tracking XML namespace scopes.
fn write_steps(
    cx: HtmlContext<'_>,
    stack: &mut Vec<StreamStep>,
    out: &mut dyn HtmlSink,
    entered: &mut FxHashSet<NodeId>,
) {
    let doc = cx.doc;
    let xml = doc.is_xml();
    let mut scope = Vec::new();
    let mut scope_lens = Vec::new();
    while let Some(step) = stack.pop() {
        match step {
            StreamStep::Open(node) => {
                open_serialized_node(cx, node, out, stack, entered, &mut scope, &mut scope_lens)
            }
            StreamStep::RawText(node) => out.push_str(doc.text(node).unwrap_or("")),
            StreamStep::Close(node) => {
                let Some(data) = doc.element(node) else {
                    out.push_str("</template>");
                    continue;
                };
                if xml {
                    close_xml_scope(node, &mut scope, &mut scope_lens);
                }
                write_end_tag(doc, data, out);
            }
        }
    }
}

/// Writes `node`'s open tag and queues its children and end tag on `stack`.
fn open_serialized_node(
    cx: HtmlContext<'_>,
    node: NodeId,
    out: &mut dyn HtmlSink,
    stack: &mut Vec<StreamStep>,
    entered: &mut FxHashSet<NodeId>,
    scope: &mut Vec<(String, String)>,
    scope_lens: &mut Vec<(NodeId, usize)>,
) {
    let doc = cx.doc;
    if is_tree_root(doc, node) {
        push_stream_children(doc, node, false, stack);
        return;
    }
    let scope_len = scope.len();
    let Some(data) = write_node_open(cx, node, out, scope) else {
        return;
    };
    let raw_text = is_raw_text_element(doc, data, cx.scripting);
    let parent = serialized_children(doc, cx.templates, node, entered);
    if doc.is_xml() {
        let child =
            parent.and_then(|parent| doc.links(parent).and_then(|links| links.first_child()));
        if child.is_none() {
            out.push_str("/>");
            scope.truncate(scope_len);
            return;
        }
        out.push('>');
        scope_lens.push((node, scope_len));
        stack.push(StreamStep::Close(node));
        if let Some(parent) = parent {
            push_stream_children(doc, parent, raw_text, stack);
        }
        return;
    }
    // A host's declarative template comes before its light children.
    if let Some((shadow, markup)) = shadow_root_to_write(cx, node) {
        for part in markup.start_tag() {
            out.push_str(part);
        }
        let has_shadow_children = doc
            .links(shadow)
            .and_then(|links| links.first_child())
            .is_some();
        if has_shadow_children {
            stack.push(StreamStep::Close(node));
            if let Some(parent) = parent {
                push_stream_children(doc, parent, raw_text, stack);
            }
            stack.push(StreamStep::Close(shadow));
            push_stream_children(doc, shadow, false, stack);
            return;
        }
        out.push_str("</template>");
    }
    stack.push(StreamStep::Close(node));
    if let Some(parent) = parent {
        push_stream_children(doc, parent, raw_text, stack);
    }
}

// No recursion: a deeply nested DOM overflowed the wasm call stack.
fn write_outer_html(
    cx: HtmlContext<'_>,
    root: NodeId,
    out: &mut dyn HtmlSink,
    entered: &mut FxHashSet<NodeId>,
) {
    let mut stack = vec![StreamStep::Open(root)];
    write_steps(cx, &mut stack, out, entered);
}

/// The end tag of `data`, with its qualified name in an XML document.
pub fn write_end_tag(doc: &Document, data: &ElementData, out: &mut dyn HtmlSink) {
    out.push_str("</");
    if doc.is_xml() {
        write_qualified_element_name(doc, data, out);
    } else {
        push_sanitized_name(out, doc.tag_name(data));
    }
    out.push('>');
}

/// Writes what comes before `node`'s content and queues the rest. Page JS can move nodes
/// between pulls, so the stream keeps the ids it has yet to write rather than follow links.
pub fn open_stream_node(
    cx: HtmlContext<'_>,
    node: NodeId,
    out: &mut dyn HtmlSink,
    stack: &mut Vec<StreamStep>,
    entered: &mut FxHashSet<NodeId>,
) {
    let mut scope = Vec::new();
    let mut scope_lens = Vec::new();
    open_serialized_node(cx, node, out, stack, entered, &mut scope, &mut scope_lens);
}

pub fn push_stream_children(
    doc: &Document,
    parent: NodeId,
    raw_text: bool,
    stack: &mut Vec<StreamStep>,
) {
    let mut cid = doc.last_child(parent);
    while let Some(id) = cid {
        cid = doc.prev_sibling(id);
        let is_text = doc
            .links(id)
            .is_some_and(|links| links.kind == NodeKind::Text);
        if raw_text && is_text {
            if doc.text(id).is_some() {
                stack.push(StreamStep::RawText(id));
            }
        } else if doc.links(id).is_some() {
            stack.push(StreamStep::Open(id));
        }
    }
}

pub fn is_attribute(doc: &Document, node: NodeId) -> Option<&str> {
    doc.attr(node, &LocalName::from("is"))
}

/// Writes `node` whole, or only the start tag of an element that can have content. Returns
/// that element: its content and end tag are left to the caller.
fn write_node_open<'a>(
    cx: HtmlContext<'a>,
    node: NodeId,
    out: &mut dyn HtmlSink,
    scope: &mut Vec<(String, String)>,
) -> Option<&'a ElementData> {
    let doc = cx.doc;
    let xml = doc.is_xml();
    match doc.links(node)?.kind {
        NodeKind::DocumentType => {
            if xml {
                write_doctype(doc, node, out);
            } else {
                out.push_str(cx.doctype);
            }
        }
        NodeKind::Comment => {
            out.push_str("<!--");
            let text = doc.text(node).unwrap_or("");
            if cx.escape_comments {
                push_escaped_markup_body(out, text, BodyKind::Comment, xml);
            } else {
                out.push_str(text);
            }
            out.push_str("-->");
        }
        NodeKind::ProcessingInstruction => {
            if xml || cx.escape_comments {
                write_processing_instruction(doc, node, out);
            }
        }
        NodeKind::Text => {
            let text = doc.text(node).unwrap_or("");
            if xml {
                push_escaped_xml::<false>(out, text);
            } else {
                push_escaped::<false>(out, text);
            }
        }
        NodeKind::Element => {
            let data = doc.element(node)?;
            if xml {
                write_xml_element_open(doc, data, out, scope);
                return Some(data);
            }
            write_html_element_open(cx, node, data, out);
            return (!is_void_element(doc, data)).then_some(data);
        }
        _ => {}
    }
    None
}

fn write_html_element_open(
    cx: HtmlContext<'_>,
    node: NodeId,
    data: &ElementData,
    out: &mut dyn HtmlSink,
) {
    let doc = cx.doc;
    out.push('<');
    push_sanitized_name(out, doc.tag_name(data));
    // Markup has no other place for the value, so it reads as an attribute there.
    // An attribute that the page set itself wins.
    let is_value = data.is_value();
    if let Some(is) = is_value.filter(|_| is_attribute(doc, node).is_none()) {
        out.push_str(" is=\"");
        push_escaped::<true>(out, is);
        out.push('"');
    }
    // Checkedness lives outside the attributes, so a snapshot writes it as one and
    // drops the attribute it replaces; outerHTML never reflects it, as in a browser.
    let live_checked = match cx.form {
        HtmlForm::Markup => None,
        HtmlForm::Snapshot => match doc.form_control_state(node) {
            Some(FormControlState::Checkbox { checked, .. }) => Some(*checked),
            Some(FormControlState::Radio { checked }) => Some(*checked),
            _ => None,
        },
    };
    if live_checked == Some(true) {
        out.push_str(" checked=\"\"");
    }
    let pool = doc.attr_pool();
    for (slot, attr) in (data.attr_start..).zip(pool.attrs(data)) {
        if live_checked.is_some() && &**pool.names.name(attr.name) == "checked" {
            continue;
        }
        out.push(' ');
        // A foreign attribute keeps its prefix: xlink:href is not href. The parser gives a
        // bare xmlns the empty prefix, which must not become ":xmlns".
        if let Some(prefix) = pool.prefix(slot).map(|p| &**p).filter(|p| !p.is_empty()) {
            push_sanitized_name(out, prefix);
            out.push(':');
        }
        push_sanitized_name(out, pool.names.name(attr.name));
        out.push_str("=\"");
        push_escaped::<true>(out, doc.strings().get(attr.value));
        out.push('"');
    }
    out.push('>');
}

fn write_xml_element_open(
    doc: &Document,
    data: &ElementData,
    out: &mut dyn HtmlSink,
    scope: &mut Vec<(String, String)>,
) {
    out.push('<');
    write_qualified_element_name(doc, data, out);
    let pool = doc.attr_pool();
    if let Some((prefix, uri)) = element_ns_binding(data) {
        declare_xmlns_if_needed(out, scope, &prefix, &uri);
    } else if !scope_binding_matches(scope, "", "") {
        declare_xmlns_if_needed(out, scope, "", "");
    }
    for (rel, attr) in data.attrs(pool).iter().enumerate() {
        let slot = data.attr_start + rel as u32;
        let stored_prefix = pool
            .prefix(slot)
            .map(|p| p.as_ref())
            .filter(|p: &&str| !p.is_empty());
        let attr_ns = attr.name.ns();
        let prefix = stored_prefix.or_else(|| canonical_attr_prefix(attr_ns));
        if let Some(uri) = attr_ns_uri(attr_ns, pool, slot) {
            if let Some(prefix) = prefix {
                declare_xmlns_if_needed(out, scope, prefix, &uri);
            }
        }
        out.push(' ');
        if let Some(prefix) = prefix {
            push_sanitized_name(out, prefix);
            out.push(':');
        }
        push_sanitized_name(out, pool.names.name(attr.name));
        out.push_str("=\"");
        push_escaped_xml::<true>(out, doc.strings().get(attr.value));
        out.push('"');
    }
}

fn write_doctype(doc: &Document, node: NodeId, out: &mut dyn HtmlSink) {
    let Some(info) = doc.doctype_info(node) else {
        return;
    };
    out.push_str("<!DOCTYPE ");
    push_sanitized_name(out, &info.name);
    if !info.public_id.is_empty() {
        out.push_str(" PUBLIC \"");
        out.push_str(&info.public_id);
        out.push('"');
        if !info.system_id.is_empty() {
            out.push_str(" \"");
            out.push_str(&info.system_id);
            out.push('"');
        }
    } else if !info.system_id.is_empty() {
        out.push_str(" SYSTEM \"");
        out.push_str(&info.system_id);
        out.push('"');
    }
    out.push('>');
}

fn write_processing_instruction(doc: &Document, node: NodeId, out: &mut dyn HtmlSink) {
    let Some(info) = doc.pi_info(node) else {
        return;
    };
    out.push_str("<?");
    push_sanitized_name(out, &info.target);
    if !info.data.is_empty() {
        out.push(' ');
        push_escaped_markup_body(
            out,
            &info.data,
            BodyKind::ProcessingInstruction,
            doc.is_xml(),
        );
    }
    out.push_str("?>");
}

fn write_qualified_element_name(doc: &Document, el: &ElementData, out: &mut dyn HtmlSink) {
    if let Some(prefix) = el
        .prefix()
        .map(|p| p.as_ref())
        .filter(|p: &&str| !p.is_empty())
    {
        push_sanitized_name(out, prefix);
        out.push(':');
    }
    push_sanitized_name(out, doc.tag_name(el));
}

fn element_ns_binding(el: &ElementData) -> Option<(String, String)> {
    let uri = match el.ns() {
        NamespaceId::Html => "http://www.w3.org/1999/xhtml".to_owned(),
        NamespaceId::Svg => "http://www.w3.org/2000/svg".to_owned(),
        NamespaceId::MathMl => "http://www.w3.org/1998/Math/MathML".to_owned(),
        NamespaceId::XLink => "http://www.w3.org/1999/xlink".to_owned(),
        NamespaceId::Xml => "http://www.w3.org/XML/1998/namespace".to_owned(),
        NamespaceId::Xmlns => "http://www.w3.org/2000/xmlns/".to_owned(),
        NamespaceId::None => return None,
        NamespaceId::Custom => el.custom_namespace()?.to_string(),
    };
    let prefix = el
        .prefix()
        .map(|p| p.as_ref())
        .filter(|p: &&str| !p.is_empty())
        .unwrap_or("")
        .to_owned();
    Some((prefix, uri))
}

fn attr_ns_uri(ns: NamespaceId, pool: &AttrPool, slot: u32) -> Option<String> {
    match ns {
        NamespaceId::None => None,
        NamespaceId::Html => Some("http://www.w3.org/1999/xhtml".to_owned()),
        NamespaceId::Svg => Some("http://www.w3.org/2000/svg".to_owned()),
        NamespaceId::MathMl => Some("http://www.w3.org/1998/Math/MathML".to_owned()),
        NamespaceId::XLink => Some("http://www.w3.org/1999/xlink".to_owned()),
        NamespaceId::Xml => Some("http://www.w3.org/XML/1998/namespace".to_owned()),
        NamespaceId::Xmlns => Some("http://www.w3.org/2000/xmlns/".to_owned()),
        NamespaceId::Custom => pool.custom_attr_ns(slot).map(|ns| ns.to_string()),
    }
}

fn canonical_attr_prefix(ns: NamespaceId) -> Option<&'static str> {
    match ns {
        NamespaceId::XLink => Some("xlink"),
        NamespaceId::Xml => Some("xml"),
        NamespaceId::Xmlns => Some("xmlns"),
        _ => None,
    }
}

fn scope_binding_matches(scope: &[(String, String)], prefix: &str, uri: &str) -> bool {
    for (bound_prefix, bound_uri) in scope.iter().rev() {
        if bound_prefix == prefix {
            return bound_uri == uri;
        }
    }
    prefix.is_empty() && uri.is_empty()
}

fn declare_xmlns_if_needed(
    out: &mut dyn HtmlSink,
    scope: &mut Vec<(String, String)>,
    prefix: &str,
    uri: &str,
) {
    if scope_binding_matches(scope, prefix, uri) {
        return;
    }
    push_xmlns_declaration(out, prefix, uri);
    scope.push((prefix.to_owned(), uri.to_owned()));
}

fn push_xmlns_declaration(out: &mut dyn HtmlSink, prefix: &str, uri: &str) {
    if prefix.is_empty() {
        out.push_str(" xmlns=\"");
    } else {
        out.push_str(" xmlns:");
        push_sanitized_name(out, prefix);
        out.push_str("=\"");
    }
    push_escaped_xml::<true>(out, uri);
    out.push('"');
}

fn is_void_element(doc: &Document, el: &ElementData) -> bool {
    let name: &str = doc.tag_name(el);
    VOID_ELEMENTS.contains(&name)
}

// With scripting on, the parser keeps <noscript> content as text, so it serializes unescaped
// like the other raw-text elements; with it off, its children are real nodes.
fn is_raw_text_element(doc: &Document, el: &ElementData, scripting: bool) -> bool {
    if doc.is_xml() {
        return false;
    }
    let name: &str = doc.tag_name(el);
    matches!(
        name,
        "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext"
    ) || (scripting && name == "noscript")
}

/// What a raw comment or processing-instruction body must not contain.
#[derive(Clone, Copy)]
enum BodyKind {
    Comment,
    ProcessingInstruction,
}

/// Escape sequences that could close or reopen a comment or processing instruction.
fn push_escaped_markup_body(out: &mut dyn HtmlSink, text: &str, kind: BodyKind, xml: bool) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if matches!(kind, BodyKind::Comment) && i == 0 {
            if bytes[i] == b'>' {
                out.push_str("&gt;");
                i += 1;
                continue;
            }
            if bytes[i] == b'-' && bytes.get(1) == Some(&b'>') {
                out.push_str("-&gt;");
                i += 2;
                continue;
            }
        }
        if matches!(kind, BodyKind::ProcessingInstruction)
            && bytes[i] == b'?'
            && bytes.get(i + 1) == Some(&b'>')
        {
            out.push_str("?&gt;");
            i += 2;
            continue;
        }
        if matches!(kind, BodyKind::Comment) {
            if xml && bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
                out.push_str("-&#45;");
                i += 2;
                continue;
            }
            if bytes[i..].starts_with(b"--!>") {
                out.push_str("--!&gt;");
                i += 4;
                continue;
            }
            if bytes[i..].starts_with(b"-->") {
                out.push_str("--&gt;");
                i += 3;
                continue;
            }
            if bytes[i..].starts_with(b"<!--") {
                out.push_str("&lt;!--");
                i += 4;
                continue;
            }
            if xml && bytes[i] == b'-' && i + 1 == bytes.len() {
                out.push_str("&#45;");
                i += 1;
                continue;
            }
        }
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
}

/// Whether `byte` is safe inside a serialized tag or attribute name.
#[inline]
fn is_name_byte_safe(byte: u8) -> bool {
    byte > 0x20
        && byte != 0x7F
        && !matches!(byte, b'<' | b'>' | b'/' | b'=' | b'"' | b'\'' | b'&' | b'`')
}

/// Write a tag, attribute, or PI name with markup-breaking bytes replaced by `_`.
fn push_sanitized_name(out: &mut dyn HtmlSink, name: &str) {
    if name.bytes().all(is_name_byte_safe) {
        out.push_str(name);
        return;
    }
    for ch in name.chars() {
        if ch.is_ascii() && !is_name_byte_safe(ch as u8) {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
}

fn push_escaped_xml<const ESCAPE_QUOTES: bool>(out: &mut dyn HtmlSink, text: &str) {
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        let entity = match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' if ESCAPE_QUOTES => "&quot;",
            _ => continue,
        };
        out.push_str(&text[start..index]);
        out.push_str(entity);
        start = index + ch.len_utf8();
    }
    out.push_str(&text[start..]);
}

// The HTML serialization of text, or of an attribute value, which also escapes quotes. Both
// escape `<` and `>`, as browsers do, so neither reads as markup when parsed again.
fn push_escaped<const ESCAPE_QUOTES: bool>(out: &mut dyn HtmlSink, text: &str) {
    // The bytes that can start an escape: & " < >, and 0xC2, which leads U+00A0 in UTF-8.
    // A table costs one load a byte where a match on five values costs a comparison each.
    const ESCAPES: [bool; 256] = {
        let mut table = [false; 256];
        let mut i = 0;
        let bytes = *b"&\"<>\xC2";
        while i < bytes.len() {
            table[bytes[i] as usize] = true;
            i += 1;
        }
        table
    };
    let bytes = text.as_bytes();
    let (mut start, mut at) = (0, 0);
    while at < bytes.len() {
        if !ESCAPES[bytes[at] as usize] {
            at += 1;
            continue;
        }
        let (entity, width) = match bytes[at] {
            b'&' => ("&amp;", 1),
            b'"' if ESCAPE_QUOTES => ("&quot;", 1),
            b'<' => ("&lt;", 1),
            b'>' => ("&gt;", 1),
            0xC2 if bytes.get(at + 1) == Some(&0xA0) => ("&nbsp;", 2),
            _ => {
                at += 1;
                continue;
            }
        };
        out.push_str(&text[start..at]);
        out.push_str(entity);
        at += width;
        start = at;
    }
    out.push_str(&text[start..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_sibling_template_serializes_its_own_content() {
        const TEMPLATES: usize = 5_000;
        let html = format!(
            "<!doctype html><div id=host>{}</div>",
            "<template><b>x</b></template>".repeat(TEMPLATES)
        );
        let doc = Document::from_html(&html);
        let host = doc
            .query_selector(doc.root(), "#host")
            .ok()
            .flatten()
            .expect("host");
        let out = serialize_inner_html(&doc, host);
        assert_eq!(out, "<template><b>x</b></template>".repeat(TEMPLATES));
    }
}
