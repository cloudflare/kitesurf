// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM reads: selectors, node info, serialization, and tree walks.

use std::panic;

use html5ever::{local_name, LocalName, Namespace, QualName};
use wasm_bindgen::prelude::*;
use wave_dom::element::{ElementData, FormControlState, NamespaceId};
use wave_dom::flat_tree::light_children;
use wave_dom::{Document, NodeKind, ShadowRootMode};

use crate::NodeId;

use crate::{DomHandle, LayoutMode, NodeHandleMap};
use crate::dom::cdp::{
    check_node_budget, check_subtree_budget, describe_attributes, describe_node,
    describe_node_identity, describe_node_identity_code, identity_tag_table, subtree_size,
    AttributeList, Subtree, SubtreeBudgetError, NODE_IDENTITY_BUSY, NODE_IDENTITY_MISSING,
    SUBTREE_BUDGET_BYTES,
};

/// The outcomes `nodeInfo` distinguishes, for reads that mirror it.
pub(crate) enum NodeRead<T> {
    /// The id names no live node; `nodeInfo` throws.
    Missing,
    /// The document is mutably borrowed; `nodeInfo` returns null.
    Busy,
    Read(T),
}

/// Matches `describe_node_identity` (`nodeType === ELEMENT_NODE`).
fn is_dom_element(doc: &Document, id: NodeId) -> bool {
    doc.element(id).is_some()
}

fn sibling(doc: &Document, id: NodeId, forward: bool) -> Option<NodeId> {
    if forward {
        doc.links(id)?.next_sibling
    } else {
        doc.prev_sibling(id)
    }
}

fn element_from(doc: &Document, start: Option<NodeId>, forward: bool) -> Option<NodeId> {
    let mut current = start?;
    while !is_dom_element(doc, current) {
        current = sibling(doc, current, forward)?;
    }
    Some(current)
}

pub(crate) fn adjacent_sibling(
    doc: &Document,
    id: NodeId,
    forward: bool,
    elements_only: bool,
) -> Option<NodeId> {
    let next = sibling(doc, id, forward);
    if elements_only {
        element_from(doc, next, forward)
    } else {
        next
    }
}

/// A bit of `subtreeContent`: an element with an id, which can be a name on the window. The shim
/// has the same two constants.
const HAS_NAMES: u32 = 1;
/// A bit of `subtreeContent`: an element that loads or runs something when it enters the page, or
/// has to be told that it left.
pub(crate) const HAS_RESOURCES: u32 = 2;

fn is_html_template(doc: &Document, id: NodeId) -> bool {
    doc.element(id)
        .is_some_and(|data| data.ns.is_html() && &*data.local_name == "template")
}

/// The shim compares tag names in upper case and whatever their namespace. A selector can look into
/// a template's contents, so a template counts as having names.
fn node_content(doc: &Document, id: NodeId) -> u32 {
    let Some(data) = doc.element(id) else {
        return 0;
    };
    let local = &*data.local_name;
    let is_resource = ["iframe", "script", "link", "track"]
        .iter()
        .any(|name| local.eq_ignore_ascii_case(name));
    let mut content = 0;
    if unprefixed_id(doc, id).is_some() || is_html_template(doc, id) {
        content |= HAS_NAMES;
    }
    if is_resource {
        content |= HAS_RESOURCES;
    }
    content
}

/// Subtree `HAS_NAMES` and `HAS_RESOURCES` bits for insertion and removal hooks.
/// Leaves without either bit skip the document-connectivity walk.
pub(crate) fn subtree_content_of(doc: &Document, root: NodeId, if_connected: bool) -> u32 {
    let Some(links) = doc.links(root) else {
        return 0;
    };
    let own = node_content(doc, root);
    if links.first_child().is_none() && doc.attached_shadow_root_id(root).is_none() {
        if own == 0 || !if_connected || (own & HAS_NAMES) == 0 {
            return own;
        }
        return if doc.is_in_document(root) {
            own
        } else {
            own & HAS_RESOURCES
        };
    }
    if if_connected && !doc.is_in_document(root) {
        return own & HAS_RESOURCES;
    }
    let mut content = own;
    if content == HAS_NAMES | HAS_RESOURCES {
        return content;
    }
    let mut stack = Vec::new();
    if !is_html_template(doc, root) {
        push_children_rev(doc, root, &mut stack);
        stack.extend(doc.attached_shadow_root_id(root));
    }
    while let Some(id) = stack.pop() {
        content |= node_content(doc, id);
        if content == HAS_NAMES | HAS_RESOURCES {
            break;
        }
        if !is_html_template(doc, id) {
            push_children_rev(doc, id, &mut stack);
            stack.extend(doc.attached_shadow_root_id(id));
        }
    }
    content
}

fn push_children_rev(doc: &Document, parent: NodeId, stack: &mut Vec<NodeId>) {
    let mut child = doc.last_child(parent);
    while let Some(id) = child {
        child = doc.prev_sibling(id);
        stack.push(id);
    }
}

/// A budget error as JS, or null when the reply fits.
fn budget_error_json(error: Option<SubtreeBudgetError>) -> Result<JsValue, JsError> {
    let Some(error) = error else {
        return Ok(JsValue::NULL);
    };
    serde_wasm_bindgen::to_value(&error).map_err(|e| JsError::new(&e.to_string()))
}

/// The reply-budget error for `root`'s subtree, when the document and handle map can be borrowed.
fn subtree_budget_error(
    dom: &DomHandle,
    root: NodeId,
    subtree: Subtree,
) -> Option<SubtreeBudgetError> {
    let doc = dom.doc.try_borrow().ok()?;
    let handles = dom.node_handles.borrow();
    let error = check_subtree_budget(&doc, root, &dom.base_url, subtree, &handles);
    drop(handles);
    drop(doc);
    error
}

/// The reply-budget error for `root`'s own description, without its children.
fn node_budget_error(dom: &DomHandle, root: NodeId) -> Option<SubtreeBudgetError> {
    let doc = dom.doc.try_borrow().ok()?;
    let handles = dom.node_handles.borrow();
    let error = check_node_budget(&doc, root, &dom.base_url, &handles);
    drop(handles);
    drop(doc);
    error
}

fn find_html_title(doc: &Document) -> Option<NodeId> {
    let mut stack = vec![doc.root()];
    while let Some(id) = stack.pop() {
        if let Some(el) = doc.element(id) {
            if &*el.local_name == "title" && el.ns.is_html() {
                return Some(id);
            }
        }
        push_children_rev(doc, id, &mut stack);
    }
    None
}

fn find_title(doc: &Document) -> Option<NodeId> {
    let is_tag = |id: NodeId, local: &str, ns: NamespaceId| {
        doc.element(id)
            .is_some_and(|el| &*el.local_name == local && el.ns == ns)
    };
    let elements = |id| light_children(doc, id).filter(|&child| is_dom_element(doc, child));
    let svg_title = |svg| elements(svg).find(|&id| is_tag(id, "title", NamespaceId::Svg));
    let root = elements(doc.root()).next()?;
    if is_tag(root, "svg", NamespaceId::Svg) {
        return svg_title(root);
    }
    find_html_title(doc).or_else(|| {
        let body = elements(root).find(|&id| is_tag(id, "body", NamespaceId::Html))?;
        let mut children = elements(body);
        let only = children.next()?;
        if children.next().is_some() || !is_tag(only, "svg", NamespaceId::Svg) {
            return None;
        }
        svg_title(only)
    })
}

// Pre-order with an explicit stack, as write_outer_html: page-chosen depth must not
// overflow the wasm call stack.
fn collect_preorder(
    doc: &Document,
    start: NodeId,
    out: &mut Vec<u32>,
    node_handles: &mut NodeHandleMap,
    with_pseudos: bool,
) {
    let mut stack: Vec<NodeId> = Vec::new();
    let push_children = |id: NodeId, stack: &mut Vec<NodeId>| {
        if doc.links(id).is_none() {
            return;
        }
        let after = if with_pseudos {
            doc.pe_by_index(id, 0)
        } else {
            None
        };
        let before = if with_pseudos {
            doc.pe_by_index(id, 1)
        } else {
            None
        };
        stack.extend(after);
        push_children_rev(doc, id, stack);
        stack.extend(before);
    };
    push_children(start, &mut stack);
    while let Some(id) = stack.pop() {
        out.push(node_handles.external_for(id));
        push_children(id, &mut stack);
    }
}

pub(crate) fn collect_descendants(
    doc: &Document,
    start: NodeId,
    out: &mut Vec<u32>,
    node_handles: &mut NodeHandleMap,
) {
    collect_preorder(doc, start, out, node_handles, false);
}

pub(crate) fn collect_descendants_with_pseudos(
    doc: &Document,
    start: NodeId,
    out: &mut Vec<u32>,
    node_handles: &mut NodeHandleMap,
) {
    collect_preorder(doc, start, out, node_handles, true);
}

fn is_void_element(local: &LocalName) -> bool {
    matches!(
        *local,
        local_name!("area")
            | local_name!("base")
            | local_name!("br")
            | local_name!("col")
            | local_name!("embed")
            | local_name!("hr")
            | local_name!("img")
            | local_name!("input")
            | local_name!("link")
            | local_name!("meta")
            | local_name!("param")
            | local_name!("source")
            | local_name!("track")
            | local_name!("wbr")
    )
}

// With scripting on, the parser keeps <noscript> content as text, so it serializes unescaped
// like the other raw-text elements; with it off, its children are real nodes.
fn is_raw_text_element(local: &LocalName, scripting: bool) -> bool {
    matches!(
        *local,
        local_name!("script")
            | local_name!("style")
            | local_name!("xmp")
            | local_name!("iframe")
            | local_name!("noembed")
            | local_name!("noframes")
            | local_name!("plaintext")
    ) || (scripting && *local == local_name!("noscript"))
}

/// A step of a serialization that resumes across calls, so it holds ids rather than borrows.
#[derive(Clone, Copy)]
enum StreamStep {
    Open(NodeId),
    RawText(NodeId),
    Close(NodeId),
}

// `Markup` is what outerHTML returns: the attributes as they are. `Snapshot` also carries the
// checkedness a script or a click set, for a reader that parses the text into a new document.
#[derive(Clone, Copy, PartialEq)]
enum HtmlForm {
    Markup,
    Snapshot,
}

#[derive(Clone, Copy)]
struct HtmlContext<'a> {
    doc: &'a Document,
    form: HtmlForm,
    doctype: &'a str,
    scripting: bool,
    templates: &'a TemplateContents,
    // getHTML's shadow roots to write as declarative `<template shadowrootmode>` children.
    shadow_roots: Option<&'a ShadowRootsMarkup>,
}

/// A shadow root's options, written as the attributes of its declarative template.
#[derive(Clone, Copy)]
pub(crate) struct ShadowRootMarkup {
    closed: bool,
    delegates_focus: bool,
    serializable: bool,
    clonable: bool,
}

pub(crate) type ShadowRootsMarkup = std::collections::HashMap<NodeId, ShadowRootMarkup>;

impl ShadowRootMarkup {
    /// Flag bits from JS: closed (1), delegatesFocus (2), serializable (4), clonable (8).
    fn from_bits(bits: u8) -> Self {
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

/// The shadow root of `host` that this serialization writes, if any.
fn shadow_root_to_write<'a>(
    cx: HtmlContext<'a>,
    host: NodeId,
) -> Option<(NodeId, ShadowRootMarkup)> {
    let roots = cx.shadow_roots?;
    let id = cx.doc.attached_shadow_root_id(host)?;
    cx.doc.links(id)?;
    Some((id, *roots.get(&id)?))
}

pub(crate) type TemplateContents = std::collections::HashMap<NodeId, NodeId>;

/// The node whose children to write: a moved template's content, or none for a template this
/// walk already entered (in `entered`), which means the content holds its own template.
pub(crate) fn serialized_children(
    doc: &Document,
    templates: &TemplateContents,
    node: NodeId,
    entered: &mut Vec<NodeId>,
) -> Option<NodeId> {
    let is_template = doc
        .element(node)
        .is_some_and(|data| data.local_name == local_name!("template"));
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
    if entered.contains(&node) {
        return None;
    }
    entered.push(node);
    Some(contents)
}

/// The node whose light children DOM reads expose: a parsed template's contents fragment while
/// it still holds the parsed children, then the template element's own children.
pub(crate) fn children_parent(doc: &Document, node: NodeId) -> NodeId {
    let is_template = doc
        .element(node)
        .is_some_and(|data| data.ns.is_html() && &*data.local_name == "template");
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

/// Serializer output. A [`ByteCount`] pass sizes the `String` exactly, because growing a
/// document-sized `String` by doubling raised the Wasm high-water mark by about twice its size.
trait HtmlSink {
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

fn is_tree_root(doc: &Document, node: NodeId) -> bool {
    doc.links(node)
        .is_some_and(|links| matches!(links.kind, NodeKind::Document | NodeKind::ShadowRoot))
}

/// `outerHTML` of `node`. A document or shadow root has no markup of its own, so it
/// serializes its children.
fn write_node_outer_html<'a, S: HtmlSink>(cx: HtmlContext<'a>, node: NodeId, out: &mut S) {
    let mut entered = Vec::new();
    if is_tree_root(cx.doc, node) {
        let mut cid = cx.doc.links(node).and_then(|links| links.first_child());
        while let Some(id) = cid {
            cid = cx.doc.links(id).and_then(|links| links.next_sibling);
            write_outer_html(cx, id, out, &mut entered);
        }
    } else {
        write_outer_html(cx, node, out, &mut entered);
    }
}

fn write_inner_html<'a, S: HtmlSink>(cx: HtmlContext<'a>, node: NodeId, out: &mut S) {
    let raw_text = cx
        .doc
        .element(node)
        .is_some_and(|data| is_raw_text_element(&data.local_name, cx.scripting));
    let mut entered = Vec::new();
    if let Some((root, markup)) = shadow_root_to_write(cx, node) {
        for part in markup.start_tag() {
            out.push_str(part);
        }
        let mut cid = cx.doc.links(root).and_then(|links| links.first_child());
        while let Some(id) = cid {
            cid = cx.doc.links(id).and_then(|links| links.next_sibling);
            write_outer_html(cx, id, out, &mut entered);
        }
        out.push_str("</template>");
    }
    let Some(children_parent) = serialized_children(cx.doc, cx.templates, node, &mut entered)
    else {
        return;
    };
    let mut cid = cx
        .doc
        .links(children_parent)
        .and_then(|links| links.first_child());
    while let Some(id) = cid {
        cid = cx.doc.links(id).and_then(|links| links.next_sibling);
        let is_text = cx
            .doc
            .links(id)
            .is_some_and(|links| links.kind == NodeKind::Text);
        if raw_text && is_text {
            out.push_str(cx.doc.text(id).unwrap_or(""));
        } else {
            write_outer_html(cx, id, out, &mut entered);
        }
    }
}

/// Runs the same writer twice: once to count bytes, then into a `String` with that capacity
/// plus `spare` bytes.
fn serialize_exact<'a>(
    cx: HtmlContext<'a>,
    node: NodeId,
    count: fn(HtmlContext<'a>, NodeId, &mut ByteCount),
    write: fn(HtmlContext<'a>, NodeId, &mut String),
    spare: usize,
) -> String {
    let mut bytes = ByteCount(0);
    count(cx, node, &mut bytes);
    let mut out = String::with_capacity(bytes.0 + spare);
    write(cx, node, &mut out);
    debug_assert_eq!(out.len(), bytes.0);
    out
}

/// Whether `s` matches the JS regex `/^(?:\s|<!--(?:(?!-->)[\s\S])*-->)*<!doctype\b/i`, the
/// page-script source scan: whitespace and comments, each comment ending at its first `-->`.
pub(crate) fn matches_leading_doctype(s: &str) -> bool {
    leading_doctype(s, true) == Some(true)
}

/// [`matches_leading_doctype`] where `s` may be only a prefix (`complete` false) of the input;
/// `None` when that prefix is too short to decide.
fn leading_doctype(s: &str, complete: bool) -> Option<bool> {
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

// No recursion: a deeply nested DOM overflowed the wasm call stack. The position lives in
// the tree's own links, so a wide parent costs no list of pending children either.
fn write_outer_html<S: HtmlSink>(
    cx: HtmlContext<'_>,
    root: NodeId,
    out: &mut S,
    entered: &mut Vec<NodeId>,
) {
    let mut contents = Vec::new();
    let mut node = root;
    loop {
        let child = if node != root && is_raw_text(cx, node) {
            out.push_str(cx.doc.text(node).unwrap_or(""));
            None
        } else {
            enter_node(cx, node, out, entered, &mut contents)
        };
        match child.or_else(|| leave_node(cx, root, node, out, &mut contents)) {
            Some(next) => node = next,
            None => return,
        }
    }
}

fn is_raw_text(cx: HtmlContext<'_>, node: NodeId) -> bool {
    cx.doc
        .links(node)
        .filter(|links| links.kind == NodeKind::Text)
        .and_then(|links| cx.doc.element(links.parent?))
        .is_some_and(|parent| is_raw_text_element(&parent.local_name, cx.scripting))
}

/// Writes `node` up to the first node inside it, which it returns, or whole if it is empty.
/// `contents` gains a (content, template) pair when that node is a moved template's content.
fn enter_node<S: HtmlSink>(
    cx: HtmlContext<'_>,
    node: NodeId,
    out: &mut S,
    entered: &mut Vec<NodeId>,
    contents: &mut Vec<(NodeId, NodeId)>,
) -> Option<NodeId> {
    let doc = cx.doc;
    let first_child = |id: NodeId| doc.links(id).and_then(|links| links.first_child());
    let data = write_node_open(cx, node, out)?;
    let parent = serialized_children(doc, cx.templates, node, entered);
    // A host's declarative template comes before its children, which leave_node then turns to.
    // No template element can be a host, so those are always the host's own children.
    if let Some((shadow, markup)) = shadow_root_to_write(cx, node) {
        for part in markup.start_tag() {
            out.push_str(part);
        }
        let child = first_child(shadow);
        if child.is_some() {
            return child;
        }
        out.push_str("</template>");
    }
    let child = parent.and_then(first_child);
    if child.is_none() {
        write_end_tag(data, out);
    } else if let Some(content) = parent.filter(|&parent| parent != node) {
        contents.push((content, node));
    }
    child
}

/// The node that follows `node` and its subtree within `root`, after writing the end tags
/// in between. A moved template's content has no parent link, so `contents` leads back out.
fn leave_node<S: HtmlSink>(
    cx: HtmlContext<'_>,
    root: NodeId,
    mut node: NodeId,
    out: &mut S,
    contents: &mut Vec<(NodeId, NodeId)>,
) -> Option<NodeId> {
    let doc = cx.doc;
    // A template inside its own content is `root` again before the walk is done.
    // Only the outermost one ends it, once every content entered is left.
    while node != root || !contents.is_empty() {
        let links = doc.links(node)?;
        if links.next_sibling.is_some() {
            return links.next_sibling;
        }
        let parent = links.parent?;
        node = contents
            .pop_if(|&mut (content, _)| content == parent)
            .map_or(parent, |(_, template)| template);
        if let Some(shadow) = doc.shadow_root_data(node) {
            out.push_str("</template>");
            node = shadow.host;
            let child = doc.links(node)?.first_child();
            if child.is_some() {
                return child;
            }
        }
        write_end_tag(doc.element(node)?, out);
    }
    None
}

fn write_end_tag<S: HtmlSink>(data: &ElementData, out: &mut S) {
    out.push_str("</");
    out.push_str(&data.local_name);
    out.push('>');
}

/// Writes what comes before `node`'s content and queues the rest. Page JS can move nodes
/// between pulls, so the stream keeps the ids it has yet to write rather than follow links.
fn open_stream_node<S: HtmlSink>(
    cx: HtmlContext<'_>,
    node: NodeId,
    out: &mut S,
    stack: &mut Vec<StreamStep>,
    entered: &mut Vec<NodeId>,
) {
    if is_tree_root(cx.doc, node) {
        push_stream_children(cx.doc, node, false, stack);
        return;
    }
    let Some(data) = write_node_open(cx, node, out) else {
        return;
    };
    stack.push(StreamStep::Close(node));
    let raw_text = is_raw_text_element(&data.local_name, cx.scripting);
    if let Some(parent) = serialized_children(cx.doc, cx.templates, node, entered) {
        push_stream_children(cx.doc, parent, raw_text, stack);
    }
}

fn push_stream_children(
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

fn is_attribute(doc: &Document, node: NodeId) -> Option<&str> {
    doc.attr(node, &LocalName::from("is"))
}

/// Writes `node` whole, or only the start tag of an element that can have content. Returns
/// that element: its content and end tag are left to the caller.
fn write_node_open<'a, S: HtmlSink>(
    cx: HtmlContext<'a>,
    node: NodeId,
    out: &mut S,
) -> Option<&'a ElementData> {
    let doc = cx.doc;
    match doc.links(node)?.kind {
        NodeKind::DocumentType => out.push_str(cx.doctype),
        NodeKind::Comment => {
            out.push_str("<!--");
            out.push_str(doc.text(node).unwrap_or(""));
            out.push_str("-->");
        }
        NodeKind::Text => write_escaped::<false, _>(doc.text(node).unwrap_or(""), out),
        NodeKind::Element => {
            let data = doc.element(node)?;
            out.push('<');
            out.push_str(&data.local_name);
            // Markup has no other place for the value, so it reads as an attribute there.
            // An attribute that the page set itself wins.
            let is_value = data.is_value();
            if let Some(is) = is_value.filter(|_| is_attribute(doc, node).is_none()) {
                out.push_str(" is=\"");
                write_escaped::<true, _>(is, out);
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
                if live_checked.is_some() && &*attr.local == "checked" {
                    continue;
                }
                out.push(' ');
                // A foreign attribute keeps its prefix: xlink:href is not href. The parser gives a
                // bare xmlns the empty prefix, which must not become ":xmlns".
                if let Some(prefix) = pool.prefix(slot).map(|p| &**p).filter(|p| !p.is_empty()) {
                    out.push_str(prefix);
                    out.push(':');
                }
                out.push_str(&attr.local);
                out.push_str("=\"");
                write_escaped::<true, _>(doc.strings().get(attr.value), out);
                out.push('"');
            }
            out.push('>');

            return (!is_void_element(&data.local_name)).then_some(data);
        }
        _ => {}
    }
    None
}

// The HTML serialization of text, or of an attribute value, which also escapes quotes. Both
// escape `<` and `>`, as browsers do, so neither reads as markup when parsed again.
fn write_escaped<const ATTR: bool, S: HtmlSink>(s: &str, out: &mut S) {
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
    let bytes = s.as_bytes();
    let (mut start, mut at) = (0, 0);
    while at < bytes.len() {
        if !ESCAPES[bytes[at] as usize] {
            at += 1;
            continue;
        }
        let (entity, width) = match bytes[at] {
            b'&' => ("&amp;", 1),
            b'"' if ATTR => ("&quot;", 1),
            b'<' => ("&lt;", 1),
            b'>' => ("&gt;", 1),
            0xC2 if bytes.get(at + 1) == Some(&0xA0) => ("&nbsp;", 2),
            _ => {
                at += 1;
                continue;
            }
        };
        out.push_str(&s[start..at]);
        out.push_str(entity);
        at += width;
        start = at;
    }
    out.push_str(&s[start..]);
}

/// Serialized bytes that JS copies out in bounded chunks. The buffer is freed on the call after
/// the last chunk, once JS has copied that chunk.
#[wasm_bindgen]
pub struct OuterHtmlBytes {
    bytes: Vec<u8>,
    read: usize,
    len: usize,
}

impl OuterHtmlBytes {
    pub(crate) fn from_vec(bytes: Vec<u8>) -> Self {
        let len = bytes.len();
        OuterHtmlBytes {
            bytes,
            read: 0,
            len,
        }
    }
}

#[wasm_bindgen]
impl OuterHtmlBytes {
    #[wasm_bindgen(getter, js_name = "byteLength")]
    pub fn byte_length(&self) -> usize {
        self.len
    }

    /// Up to `max` (at least 1) further bytes; empty once everything has been read.
    #[wasm_bindgen(js_name = "nextChunk")]
    pub fn next_chunk(&mut self, max: usize) -> &[u8] {
        self.next_chunk_inner(max)
    }
}

impl OuterHtmlBytes {
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn next_chunk_inner(&mut self, max: usize) -> &[u8] {
        if self.read == self.bytes.len() {
            self.bytes = Vec::new();
            self.read = 0;
        }
        let start = self.read;
        self.read = self.bytes.len().min(start.saturating_add(max.max(1)));
        &self.bytes[start..self.read]
    }
}

// Enough of the output's start to find the marker and settle the leading-doctype check.
const STREAM_PREFIX_BYTES: usize = 64 * 1024;

#[allow(deprecated)] // std's SipHasher is the only keyed hasher without a new dependency.
pub(crate) type OutputHasher = std::hash::SipHasher;

#[allow(deprecated)]
pub(crate) fn output_hasher(key: (u64, u64)) -> OutputHasher {
    std::hash::SipHasher::new_with_keys(key.0, key.1)
}

pub(crate) fn output_hash_key() -> Result<(u64, u64), getrandom::Error> {
    let mut key = [0u8; 16];
    getrandom::getrandom(&mut key)?;
    let [a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p] = key;
    Ok((
        u64::from_le_bytes([a, b, c, d, e, f, g, h]),
        u64::from_le_bytes([i, j, k, l, m, n, o, p]),
    ))
}

/// First serialization pass: length, keyed hash, first marker offset and the output's start.
struct Probe<'m> {
    len: usize,
    hasher: OutputHasher,
    marker: &'m [u8],
    // Knuth-Morris-Pratt state: failure table and bytes of the marker matched so far.
    failure: Vec<usize>,
    matched: usize,
    marker_at: Option<usize>,
    prefix: String,
}

impl<'m> Probe<'m> {
    fn new(marker: &'m str, key: (u64, u64)) -> Self {
        let marker = marker.as_bytes();
        Probe {
            len: 0,
            hasher: output_hasher(key),
            marker,
            failure: failure_table(marker),
            matched: 0,
            marker_at: None,
            prefix: String::new(),
        }
    }

    fn find_marker(&mut self, bytes: &[u8]) {
        for (offset, &b) in bytes.iter().enumerate() {
            while self.matched > 0 && b != self.marker[self.matched] {
                self.matched = self.failure[self.matched - 1];
            }
            if b == self.marker[self.matched] {
                self.matched += 1;
            }
            if self.matched == self.marker.len() {
                self.marker_at = Some(self.len + offset + 1 - self.marker.len());
                return;
            }
        }
    }
}

/// Knuth-Morris-Pratt failure table: the longest proper border of each prefix of `marker`.
fn failure_table(marker: &[u8]) -> Vec<usize> {
    let mut failure = vec![0; marker.len()];
    let mut matched = 0;
    for i in 1..marker.len() {
        while matched > 0 && marker[i] != marker[matched] {
            matched = failure[matched - 1];
        }
        if marker[i] == marker[matched] {
            matched += 1;
        }
        failure[i] = matched;
    }
    failure
}

impl HtmlSink for Probe<'_> {
    fn push_str(&mut self, s: &str) {
        std::hash::Hasher::write(&mut self.hasher, s.as_bytes());
        let room = STREAM_PREFIX_BYTES.saturating_sub(self.prefix.len());
        if room > 0 {
            let mut take = room.min(s.len());
            while !s.is_char_boundary(take) {
                take -= 1;
            }
            self.prefix.push_str(&s[..take]);
        }
        if !self.marker.is_empty() && self.marker_at.is_none() {
            self.find_marker(s.as_bytes());
        }
        self.len += s.len();
    }
}

/// Second pass: the output with `cut` bytes at raw offset `at` replaced by `insert`, queued in
/// `pending` for JS to take. The raw bytes are hashed again to compare with the first pass.
struct StreamSink {
    pending: Vec<u8>,
    // Bytes at the start of `pending` already returned; compacted lazily, so a large node is
    // not shifted down on every chunk.
    taken: usize,
    hasher: OutputHasher,
    raw_pos: usize,
    at: usize,
    cut: usize,
    insert: Vec<u8>,
    inserted: bool,
}

impl HtmlSink for StreamSink {
    fn push_str(&mut self, s: &str) {
        std::hash::Hasher::write(&mut self.hasher, s.as_bytes());
        let mut rest = s.as_bytes();
        while !rest.is_empty() {
            if !self.inserted && self.raw_pos >= self.at {
                self.pending.extend_from_slice(&self.insert);
                self.inserted = true;
            }
            let taken = self.copy_before_next_edit(rest);
            rest = &rest[taken..];
            self.raw_pos += taken;
        }
    }
}

impl StreamSink {
    /// Copies what `rest` holds before the next edit point and returns how many bytes that took:
    /// up to the cut, nothing inside it, then everything after it.
    fn copy_before_next_edit(&mut self, rest: &[u8]) -> usize {
        let pos = self.raw_pos;
        if pos < self.at {
            let taken = rest.len().min(self.at - pos);
            self.pending.extend_from_slice(&rest[..taken]);
            return taken;
        }
        if pos < self.at + self.cut {
            return rest.len().min(self.at + self.cut - pos);
        }
        self.pending.extend_from_slice(rest);
        rest.len()
    }

    fn unread(&self) -> usize {
        self.pending.len() - self.taken
    }

    /// Drops what earlier pulls returned, once it is at least half of `pending`. JS has copied
    /// those bytes by the next pull.
    fn compact(&mut self) {
        if self.taken * 2 >= self.pending.len() {
            self.pending.drain(..self.taken);
            self.taken = 0;
        }
    }

    fn take(&mut self, n: usize) -> &[u8] {
        let start = self.taken;
        self.taken += n;
        &self.pending[start..self.taken]
    }

    fn clear(&mut self) {
        self.pending = Vec::new();
        self.taken = 0;
    }
}

/// `outerHTML` serialized as JS pulls it, so Wasm holds about one chunk or one text node,
/// whichever is larger, rather than the page. Page JS can change the DOM between pulls; the
/// stream then ends short, and the caller must discard the bytes and serialize in one go.
#[wasm_bindgen]
pub struct OuterHtmlStream {
    stack: Vec<StreamStep>,
    doctype: String,
    scripting: bool,
    sink: StreamSink,
    expected_hash: u64,
    expected_raw_len: usize,
    len: usize,
    emitted: usize,
    torn: bool,
    // The templates whose content this walk has entered, kept across pulls so the stream makes the
    // same choices as the one-pass serialization.
    entered: Vec<NodeId>,
}

impl OuterHtmlStream {
    /// Runs serialization steps until `max` bytes are pending or the tree is done.
    fn fill(&mut self, doc: &Document, templates: &TemplateContents, max: usize) {
        while self.sink.unread() < max {
            let Some(step) = self.stack.pop() else {
                return;
            };
            match step {
                StreamStep::Open(id) => {
                    if doc.links(id).is_none() {
                        self.torn = true;
                        return;
                    }
                    let cx = HtmlContext {
                        doc,
                        form: HtmlForm::Markup,
                        doctype: &self.doctype,
                        scripting: self.scripting,
                        templates,
                        shadow_roots: None,
                    };
                    let (sink, stack) = (&mut self.sink, &mut self.stack);
                    open_stream_node(cx, id, sink, stack, &mut self.entered);
                }
                StreamStep::RawText(id) => {
                    let is_text = doc
                        .links(id)
                        .is_some_and(|links| links.kind == NodeKind::Text);
                    match doc.text(id).filter(|_| is_text) {
                        Some(text) => self.sink.push_str(text),
                        None => {
                            self.torn = true;
                            return;
                        }
                    }
                }
                StreamStep::Close(id) => match doc.element(id) {
                    Some(data) => write_end_tag(data, &mut self.sink),
                    None => {
                        self.torn = true;
                        return;
                    }
                },
            }
        }
    }
}

#[wasm_bindgen]
impl OuterHtmlStream {
    #[wasm_bindgen(getter, js_name = "byteLength")]
    pub fn byte_length(&self) -> usize {
        self.len
    }

    /// Up to `max` (at least 1) further bytes of `dom`'s output; empty once `byteLength` bytes
    /// were returned. If the tree changed since the first pass, the last chunk is withheld, so
    /// a torn stream always ends short of `byteLength`.
    #[wasm_bindgen(js_name = "nextChunk")]
    pub fn next_chunk(&mut self, dom: &DomHandle, max: usize) -> &[u8] {
        self.next_chunk_inner(dom, max)
    }
}

impl OuterHtmlStream {
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn next_chunk_inner(&mut self, dom: &DomHandle, max: usize) -> &[u8] {
        let remaining = self.len - self.emitted;
        if remaining == 0 || self.torn {
            self.sink.clear();
            return &[];
        }
        self.sink.compact();
        let want = max.max(1).min(remaining);
        let Ok(doc) = dom.doc.try_borrow() else {
            return self.tear();
        };
        let templates = dom.template_contents.borrow();
        self.fill(&doc, &templates, want);
        let last = want == remaining;
        if last {
            // One byte past the end shows whether the tree now serializes longer.
            self.fill(&doc, &templates, want + 1);
        }
        drop(doc);
        let n = want.min(self.sink.unread());
        if self.torn || n == 0 || (last && !self.ends_consistently(n)) {
            return self.tear();
        }
        self.emitted += n;
        self.sink.take(n)
    }
}

impl OuterHtmlStream {
    /// Whether taking the `n` pending bytes ends the output exactly as the first pass saw it.
    fn ends_consistently(&self, n: usize) -> bool {
        n == self.len - self.emitted
            && self.stack.is_empty()
            && self.sink.unread() == n
            && self.sink.raw_pos == self.expected_raw_len
            && std::hash::Hasher::finish(&self.sink.hasher) == self.expected_hash
    }

    fn tear(&mut self) -> &'static [u8] {
        self.torn = true;
        self.stack = Vec::new();
        self.sink.clear();
        &[]
    }
}

impl DomHandle {
    fn edit_linked_rules(
        &self,
        node_id: u32,
        edit: impl FnOnce(&mut Document, NodeId) -> bool,
    ) -> bool {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return false;
        };
        let has_changed = edit(&mut doc.dom, internal_id);
        drop(doc);
        if has_changed {
            self.layout_dirty.set(true);
        }
        has_changed
    }
}

#[wasm_bindgen]
impl DomHandle {
    /// Starts [`OuterHtmlStream`] with the marker and doctype rule of `outerHTMLBytes`. Returns
    /// `None` when the stream cannot apply that rule from the output's start; use
    /// `outerHTMLBytes` then.
    #[wasm_bindgen(js_name = "outerHTMLStream")]
    pub fn outer_html_stream(
        &self,
        node_id: u32,
        marker: &str,
        doctype: &str,
    ) -> Option<OuterHtmlStream> {
        self.outer_html_stream_inner(node_id, marker, doctype)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn outer_html_stream_inner(
        &self,
        node_id: u32,
        marker: &str,
        doctype: &str,
    ) -> Option<OuterHtmlStream> {
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        doc.links(internal_id)?;

        // First pass: the output's length, keyed hash, first marker offset and its start.
        let key = output_hash_key().ok()?;
        let mut probe = Probe::new(marker, key);
        let templates = self.template_contents.borrow();
        let native_doctype = if marker.is_empty() { doctype } else { "" };
        let cx = HtmlContext {
            doc: &doc,
            form: HtmlForm::Markup,
            doctype: native_doctype,
            scripting: self.scripting,
            templates: &templates,
            shadow_roots: None,
        };
        write_node_outer_html(cx, internal_id, &mut probe);
        drop(doc);

        let (at, cut, insert) = marker_edit(&probe, marker, doctype)?;
        let len = probe.len - cut + insert.len();
        Some(OuterHtmlStream {
            stack: vec![StreamStep::Open(internal_id)],
            doctype: native_doctype.to_owned(),
            scripting: self.scripting,
            sink: StreamSink {
                pending: Vec::new(),
                taken: 0,
                hasher: output_hasher(key),
                raw_pos: 0,
                at,
                cut,
                inserted: insert.is_empty(),
                insert,
            },
            expected_hash: std::hash::Hasher::finish(&probe.hasher),
            expected_raw_len: probe.len,
            len,
            emitted: 0,
            torn: false,
            entered: Vec::new(),
        })
    }
}

/// Where the streamed output removes `marker` and, unless the output already starts with a
/// doctype after spaces and comments, inserts `doctype`: `(at, cut, insert)`. `None` when the
/// marker or the leading-doctype answer lies past the prefix the probe kept.
fn marker_edit(probe: &Probe<'_>, marker: &str, doctype: &str) -> Option<(usize, usize, Vec<u8>)> {
    let Some(at) = probe.marker_at else {
        return Some((usize::MAX, 0, Vec::new()));
    };
    let prefix = &probe.prefix;
    if at + marker.len() > prefix.len() {
        return None;
    }

    let stripped = [&prefix[..at], &prefix[at + marker.len()..]].concat();
    let complete = prefix.len() == probe.len;
    let keep = doctype.is_empty() || leading_doctype(&stripped, complete)?;
    let insert = if keep {
        Vec::new()
    } else {
        doctype.as_bytes().to_vec()
    };
    Some((at, marker.len(), insert))
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "title")]
    pub fn title(&self) -> String {
        match self.doc.try_borrow() {
            Ok(d) => find_title(&d)
                .map(|id| d.text_content(id))
                .unwrap_or_default(),
            Err(_) => String::new(),
        }
    }

    #[wasm_bindgen(js_name = "baseURL")]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Navigate to `url` within the document; its fragment decides which element `:target`
    /// matches. Returns `false` for an unparseable URL, leaving the document unchanged.
    #[wasm_bindgen(js_name = "setUrl")]
    pub fn set_url(&mut self, url: &str) -> bool {
        let updated = self.update_url(url, Document::set_url);
        if updated {
            self.layout_dirty.set(true);
        }
        updated
    }

    /// Take the URL of a pushed or replaced history entry: relative URLs resolve against it, but
    /// `:target` stays. Returns `false` for an unparseable URL, as `setUrl` does.
    #[wasm_bindgen(js_name = "setHistoryUrl")]
    pub fn set_history_url(&mut self, url: &str) -> bool {
        self.update_url(url, Document::set_history_url)
    }

    fn update_url(&mut self, url: &str, update: fn(&mut Document, url::Url)) -> bool {
        let Ok(parsed) = url::Url::parse(url) else {
            return false;
        };
        let parsed = Self::hierarchical_url(parsed);
        let document_url = parsed.to_string();
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return false;
        };
        update(&mut doc, parsed);
        drop(doc);
        self.base_url = document_url;
        true
    }

    /// The document base URL that the engine's own fetches resolve element URLs against: the
    /// first `<base href>`, else `baseURL()`. A borrowed document reports `baseURL()`.
    #[wasm_bindgen(js_name = "documentBaseURL")]
    pub fn document_base_url(&self) -> String {
        match self.doc.try_borrow_mut() {
            Ok(mut d) => {
                d.refresh_base_url();
                let url = d.base_url().to_string();
                drop(d);
                url
            }
            Err(_) => self.base_url.clone(),
        }
    }

    /// The URL the engine requested for a `<link rel=stylesheet>`, which keys its fetched text.
    /// It stays put when `<base href>` changes later. `undefined` before the link loads.
    #[wasm_bindgen(js_name = "linkedStylesheetURL")]
    pub fn linked_stylesheet_url(&self, node_id: u32) -> Option<String> {
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        let url = doc.linked_stylesheet_url(internal_id).map(str::to_string);
        drop(doc);
        url
    }

    /// Whether the stylesheet owned by `node_id` is disabled, by a script or because its set is
    /// not the preferred one. `undefined` when the node owns no sheet.
    #[wasm_bindgen(js_name = "styleSheetDisabled")]
    pub fn style_sheet_disabled(&self, node_id: u32) -> Option<bool> {
        let internal_id = self.resolve_node_id(node_id)?;
        self.doc
            .try_borrow_mut()
            .ok()?
            .stylesheet_disabled(internal_id)
    }

    /// Set the disabled flag of the stylesheet owned by `node_id`. A disabled sheet stays
    /// associated with its owner but leaves the cascade. Returns `false` when the node owns
    /// no stylesheet, as before the linked sheet has loaded.
    #[wasm_bindgen(js_name = "setStyleSheetDisabled")]
    pub fn set_style_sheet_disabled(&self, node_id: u32, disabled: bool) -> bool {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let changed = {
            let Ok(mut doc) = self.doc.try_borrow_mut() else {
                return false;
            };
            let changed = doc.stylesheet_disabled(internal_id) != Some(disabled);
            if !doc.set_stylesheet_disabled(internal_id, disabled) {
                return false;
            }
            changed
        };
        self.layout_dirty.set(true);
        // The stylist is dirty, but a cached computed style only recomputes for a node with a
        // restyle hint: a sheet that leaves the cascade has to damage the tree explicitly.
        if changed {
            self.force_full_restyle();
        }
        true
    }

    /// The number of the load that the sheet of the link `node_id` came from, 0 while it has none.
    /// Rules read from an earlier load are out of date.
    #[wasm_bindgen(js_name = "linkedSheetLoad")]
    pub fn linked_sheet_load(&self, node_id: u32) -> u32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return 0;
        };
        self.doc
            .try_borrow()
            .map_or(0, |doc| doc.linked_sheet_load(internal_id))
    }

    /// Give the sheet of the link `node_id` other rules, one text for each. Returns `false` when
    /// the link has no sheet in the cascade.
    #[wasm_bindgen(js_name = "setLinkedRules")]
    pub fn set_linked_rules(&self, node_id: u32, rules: Vec<String>) -> bool {
        self.edit_linked_rules(node_id, |doc, node| doc.set_linked_rules(node, rules))
    }

    /// Put `rule` in the place of `removed` rules from `index` on. Returns `false` when the rules
    /// are not here, before the first edit and after a load; the caller then sets all of them.
    #[wasm_bindgen(js_name = "spliceLinkedRule")]
    pub fn splice_linked_rule(
        &self,
        node_id: u32,
        index: u32,
        removed: u32,
        rule: Option<String>,
    ) -> bool {
        self.edit_linked_rules(node_id, |doc, node| {
            doc.splice_linked_rule(node, index as usize, removed as usize, rule)
        })
    }

    /// Moves whenever the first connected `<base href>` can change, so callers re-resolve
    /// `baseURI` only then. Any connected move counts; -1 means the document is borrowed.
    #[wasm_bindgen(js_name = "baseEpoch")]
    pub fn base_epoch(&self) -> f64 {
        self.doc
            .try_borrow()
            .map_or(-1.0, |d| f64::from(d.base_epoch()))
    }

    /// The document described as CDP `DOM.getDocument` with `depth` (negative for the whole
    /// tree) and `pierce`.
    #[wasm_bindgen(js_name = "getDocument", unchecked_return_type = "KsNodeInfo | null")]
    pub fn get_document(&self, depth: i32, pierce: bool) -> Result<JsValue, JsError> {
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Ok(JsValue::NULL),
        };
        let doc_id = doc.root();
        let subtree = Subtree { depth, pierce };
        let mut node_handles = self.node_handles.borrow_mut();
        let cdp = describe_node(
            &doc,
            doc_id,
            &self.base_url,
            Some(subtree),
            &mut node_handles,
        );
        drop(node_handles);
        drop(doc);
        let node = cdp.ok_or_else(|| JsError::new("document node missing"))?;
        serde_wasm_bindgen::to_value(&node).map_err(|e| JsError::new(&e.to_string()))
    }

    /// `node_id` with its children to `depth` (negative for all), as CDP describes a node.
    #[wasm_bindgen(js_name = "nodeSubtree", unchecked_return_type = "KsNodeInfo | null")]
    pub fn node_subtree(&self, node_id: u32, depth: i32, pierce: bool) -> Result<JsValue, JsError> {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return Ok(JsValue::NULL);
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Ok(JsValue::NULL),
        };
        if doc.links(internal_id).is_none() {
            drop(doc);
            return Ok(JsValue::NULL);
        }
        let subtree = Subtree { depth, pierce };
        let mut node_handles = self.node_handles.borrow_mut();
        let cdp = describe_node(
            &doc,
            internal_id,
            &self.base_url,
            Some(subtree),
            &mut node_handles,
        );
        drop(node_handles);
        drop(doc);
        match cdp {
            Some(node) => {
                serde_wasm_bindgen::to_value(&node).map_err(|e| JsError::new(&e.to_string()))
            }
            None => Ok(JsValue::NULL),
        }
    }

    #[wasm_bindgen(
        js_name = "documentBudgetError",
        unchecked_return_type = "KsSubtreeBudgetError | null"
    )]
    pub fn document_budget_error(&self, depth: i32, pierce: bool) -> Result<JsValue, JsError> {
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return Ok(JsValue::NULL),
        };
        let root = doc.root();
        drop(doc);
        budget_error_json(subtree_budget_error(self, root, Subtree { depth, pierce }))
    }

    #[wasm_bindgen(
        js_name = "nodeSubtreeBudgetError",
        unchecked_return_type = "KsSubtreeBudgetError | null"
    )]
    pub fn node_subtree_budget_error(
        &self,
        node_id: u32,
        depth: i32,
        pierce: bool,
    ) -> Result<JsValue, JsError> {
        let Some(root) = self.resolve_node_id(node_id) else {
            return Ok(JsValue::NULL);
        };
        budget_error_json(subtree_budget_error(self, root, Subtree { depth, pierce }))
    }

    /// The estimated serialized size past which one CDP reply is no longer safe to send.
    #[wasm_bindgen(js_name = "subtreeBudgetBytes")]
    pub fn subtree_budget_bytes(&self) -> f64 {
        SUBTREE_BUDGET_BYTES as f64
    }

    /// The estimated serialized size of one subtree. A caller that combines several reads into a
    /// single reply sums these, since the cap applies to the reply and not to each read.
    #[wasm_bindgen(js_name = "nodeSubtreeBytes")]
    pub fn node_subtree_bytes(&self, node_id: u32, depth: i32, pierce: bool) -> f64 {
        let Some(root) = self.resolve_node_id(node_id) else {
            return 0.0;
        };
        let Ok(doc) = self.doc.try_borrow() else {
            return 0.0;
        };
        let handles = self.node_handles.borrow();
        let size = subtree_size(
            &doc,
            root,
            &self.base_url,
            Subtree { depth, pierce },
            &handles,
        );
        drop(handles);
        drop(doc);
        size.at_least_bytes as f64
    }

    #[wasm_bindgen(
        js_name = "nodeDescriptionBudgetError",
        unchecked_return_type = "KsSubtreeBudgetError | null"
    )]
    pub fn node_description_budget_error(&self, node_id: u32) -> Result<JsValue, JsError> {
        let Some(root) = self.resolve_node_id(node_id) else {
            return Ok(JsValue::NULL);
        };
        budget_error_json(node_budget_error(self, root))
    }

    #[wasm_bindgen(js_name = "querySelector")]
    pub fn query_selector(&self, selector: &str) -> Result<i32, JsError> {
        self.query_selector_inner(selector)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn query_selector_inner(&self, selector: &str) -> Result<i32, JsError> {
        self.flush_slot_assignments();
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Ok(-1),
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            doc.query_selector(doc.root(), selector)
        }));
        match result {
            Ok(Ok(Some(id))) => Ok(self.external_node_id_i32(id)),
            Ok(Ok(None)) => Ok(-1),
            Ok(Err(e)) => Err(JsError::new(&format!("{e}"))),
            Err(_) => Ok(-1),
        }
    }

    #[wasm_bindgen(js_name = "getElementById")]
    pub fn get_element_by_id(&self, id: &str) -> i32 {
        self.flush_slot_assignments();
        let Ok(doc) = self.doc.try_borrow() else {
            return -1;
        };
        match doc.get_element_by_id(id) {
            Some(nid) if doc.attr(nid, &local_name!("id")) == Some(id) => {
                self.external_node_id_i32(nid)
            }
            _ => -1,
        }
    }

    #[wasm_bindgen(js_name = "canonicalizeSelector")]
    pub fn canonicalize_selector(&self, selector: &str) -> Option<String> {
        let doc = self.doc.try_borrow().ok()?;
        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            doc.try_parse_selector_list(selector).ok().map(|list| {
                use cssparser::ToCss as _;
                list.to_css_string()
            })
        }))
        .ok()
        .flatten()
    }

    #[wasm_bindgen(js_name = "canonicalizeSelectorNs")]
    pub fn canonicalize_selector_ns(
        &self,
        selector: &str,
        #[wasm_bindgen(unchecked_param_type = "Record<string, string>")] prefixes: JsValue,
    ) -> Option<String> {
        let map: std::collections::HashMap<String, String> =
            serde_wasm_bindgen::from_value(prefixes).ok()?;
        let default_ns = map.get("").cloned();
        let prefix_list: Vec<(String, String)> =
            map.into_iter().filter(|(k, _)| !k.is_empty()).collect();
        let doc = self.doc.try_borrow().ok()?;
        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            doc.try_parse_selector_list_with_namespaces(
                selector,
                default_ns.as_deref(),
                &prefix_list,
            )
            .ok()
            .map(|list| {
                use cssparser::ToCss as _;
                list.to_css_string()
            })
        }))
        .ok()
        .flatten()
    }

    #[wasm_bindgen(js_name = "querySelectorAll")]
    pub fn query_selector_all(&self, selector: &str) -> Result<Vec<i32>, JsError> {
        self.query_selector_all_inner(selector)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn query_selector_all_inner(&self, selector: &str) -> Result<Vec<i32>, JsError> {
        self.flush_slot_assignments();
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Ok(Vec::new()),
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            doc.query_selector_all(doc.root(), selector)
        }));
        match result {
            Ok(Ok(ids)) => Ok(ids
                .into_iter()
                .map(|id| self.external_node_id_i32(id))
                .collect()),
            Ok(Err(e)) => Err(JsError::new(&format!("{e}"))),
            Err(_) => Ok(Vec::new()),
        }
    }

    #[wasm_bindgen(js_name = "querySelectorAllInSubtree")]
    pub fn query_selector_all_in_subtree(
        &self,
        root_id: u32,
        selector: &str,
    ) -> Result<Vec<i32>, JsError> {
        self.flush_slot_assignments();
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Ok(Vec::new()),
        };
        let root = self
            .resolve_node_id(root_id)
            .filter(|id| doc.links(*id).is_some());
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| match root {
            Some(root) => doc.query_selector_all(root, selector),
            // querySelectorAll throws for an invalid selector before it looks at the tree, so a
            // root that is gone must still parse it rather than just match nothing.
            None => doc.try_parse_selector_list(selector).map(|_| Vec::new()),
        }));
        match result {
            Ok(Ok(ids)) => Ok(ids
                .into_iter()
                .map(|id| self.external_node_id_i32(id))
                .collect()),
            Ok(Err(e)) => Err(JsError::new(&e)),
            Err(_) => Ok(Vec::new()),
        }
    }

    #[wasm_bindgen(js_name = "querySelectorInSubtree")]
    pub fn query_selector_in_subtree(&self, root_id: u32, selector: &str) -> Result<i32, JsError> {
        self.flush_slot_assignments();
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Ok(-1),
        };
        let root = self
            .resolve_node_id(root_id)
            .filter(|id| doc.links(*id).is_some());
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| match root {
            Some(root) => doc.query_selector(root, selector),
            None => doc.try_parse_selector_list(selector).map(|_| None),
        }));
        match result {
            Ok(Ok(Some(id))) => Ok(self.external_node_id_i32(id)),
            Ok(Ok(None)) => Ok(-1),
            Ok(Err(e)) => Err(JsError::new(&e)),
            Err(_) => Ok(-1),
        }
    }

    #[wasm_bindgen(js_name = "matchesInSubtree")]
    pub fn matches_in_subtree(&self, node_id: u32, selector: &str) -> Result<bool, JsError> {
        self.matches_in_subtree_text(node_id, selector)
    }

    /// Byte-taking twin of `matchesInSubtree`. Selector text can come from a sheet the page
    /// cannot read, and wasm-bindgen marshals `&str` through `charCodeAt`/`encodeInto`, which
    /// page JS can replace. The caller encodes the text itself and passes the bytes instead.
    /// Invalid UTF-8 matches nothing.
    #[wasm_bindgen(js_name = "matchesInSubtreeBytes")]
    pub fn matches_in_subtree_bytes(&self, node_id: u32, selector: &[u8]) -> Result<bool, JsError> {
        match std::str::from_utf8(selector) {
            Ok(text) => self.matches_in_subtree_text(node_id, text),
            Err(_) => Ok(false),
        }
    }

    fn matches_in_subtree_text(&self, node_id: u32, selector: &str) -> Result<bool, JsError> {
        self.flush_slot_assignments();
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Ok(false),
        };
        let selector_list = doc
            .try_parse_selector_list(selector)
            .map_err(|e| JsError::new(&format!("{e}")))?;
        let Some(node) = self
            .resolve_node_id(node_id)
            .filter(|id| doc.links(*id).is_some())
        else {
            return Ok(false);
        };

        let m = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            doc.matches_selector_raw(node, &selector_list)
        }));
        Ok(m.unwrap_or(false))
    }

    #[wasm_bindgen(js_name = "closestInTree")]
    pub fn closest_in_tree(&self, node_id: u32, selector: &str) -> Result<i32, JsError> {
        self.flush_slot_assignments();
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Ok(-1),
        };
        let selector_list = doc
            .try_parse_selector_list(selector)
            .map_err(|e| JsError::new(&format!("{e}")))?;
        let Some(node) = self
            .resolve_node_id(node_id)
            .filter(|id| doc.links(*id).is_some())
        else {
            return Ok(-1);
        };

        let r = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            doc.closest_raw(node, &selector_list)
        }));
        match r {
            Ok(Some(matched)) => Ok(self.external_node_id_i32(matched)),
            _ => Ok(-1),
        }
    }

    #[wasm_bindgen(js_name = "outerHTML")]
    pub fn outer_html(&self, node_id: u32) -> String {
        self.outer_html_as(node_id, HtmlForm::Markup, self.scripting)
    }

    // For a node of a document with no browsing context, whose <noscript> holds real nodes
    // even in a scripted handle: its text is escaped like any other element's.
    #[wasm_bindgen(js_name = "outerHTMLWithoutScripting")]
    pub fn outer_html_without_scripting(&self, node_id: u32) -> String {
        self.outer_html_as(node_id, HtmlForm::Markup, false)
    }

    /// The node as markup that also carries live checkedness, for a caller that parses it
    /// into a new document; outerHTML is what the page and a CDP client see.
    #[wasm_bindgen(js_name = "snapshotHTML")]
    pub fn snapshot_html(&self, node_id: u32) -> String {
        self.outer_html_as(node_id, HtmlForm::Snapshot, self.scripting)
    }

    fn outer_html_as(&self, node_id: u32, form: HtmlForm, scripting: bool) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return String::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return String::new(),
        };
        if doc.links(internal_id).is_none() {
            return String::new();
        }
        let templates = self.template_contents.borrow();
        let cx = HtmlContext {
            doc: &doc,
            form,
            doctype: "",
            scripting,
            templates: &templates,
            shadow_roots: None,
        };
        serialize_exact(
            cx,
            internal_id,
            write_node_outer_html,
            write_node_outer_html,
            0,
        )
    }

    /// Only the caller knows the source spelling of the doctype. Without a legacy marker,
    /// its position comes from the native DocumentType, including any preceding comments.
    #[wasm_bindgen(js_name = "outerHTMLBytes")]
    pub fn outer_html_bytes(&self, node_id: u32, marker: &str, doctype: &str) -> OuterHtmlBytes {
        OuterHtmlBytes::from_vec(self.outer_html_utf8(node_id, marker, doctype))
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn outer_html_utf8(&self, node_id: u32, marker: &str, doctype: &str) -> Vec<u8> {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        if doc.links(internal_id).is_none() {
            return Vec::new();
        }
        let templates = self.template_contents.borrow();
        let cx = HtmlContext {
            doc: &doc,
            form: HtmlForm::Markup,
            doctype: if marker.is_empty() { doctype } else { "" },
            scripting: self.scripting,
            templates: &templates,
            shadow_roots: None,
        };
        let mut out = serialize_exact(
            cx,
            internal_id,
            write_node_outer_html,
            write_node_outer_html,
            if marker.is_empty() { 0 } else { doctype.len() },
        );
        drop(doc);
        if !marker.is_empty() {
            if let Some(at) = out.find(marker) {
                out.replace_range(at..at + marker.len(), "");
                if !doctype.is_empty() && !matches_leading_doctype(&out) {
                    out.insert_str(at, doctype);
                }
            }
        }
        out.into_bytes()
    }

    #[wasm_bindgen(js_name = "innerHTML")]
    pub fn inner_html(&self, node_id: u32) -> String {
        self.inner_html_as(node_id, self.scripting)
    }

    #[wasm_bindgen(js_name = "innerHTMLWithoutScripting")]
    pub fn inner_html_without_scripting(&self, node_id: u32) -> String {
        self.inner_html_as(node_id, false)
    }

    fn inner_html_as(&self, node_id: u32, scripting: bool) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return String::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return String::new(),
        };
        if doc.links(internal_id).is_none() {
            return String::new();
        }
        let templates = self.template_contents.borrow();
        let cx = HtmlContext {
            doc: &doc,
            form: HtmlForm::Markup,
            doctype: "",
            scripting,
            templates: &templates,
            shadow_roots: None,
        };
        serialize_exact(cx, internal_id, write_inner_html, write_inner_html, 0)
    }

    /// `getHTML()`: innerHTML that also writes the listed shadow roots as declarative templates.
    /// `roots` holds shadow root ids and `flags` their [`ShadowRootMarkup`] bits, index by index.
    /// `scriptless` serializes as `innerHTMLWithoutScripting` does.
    #[wasm_bindgen(js_name = "getHTML")]
    pub fn get_html(&self, node_id: u32, roots: &[u32], flags: &[u8], scriptless: bool) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return String::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return String::new(),
        };
        if doc.links(internal_id).is_none() {
            return String::new();
        }
        let shadow_roots: ShadowRootsMarkup = roots
            .iter()
            .zip(flags)
            .filter_map(|(&root, &bits)| {
                Some((
                    self.resolve_node_id(root)?,
                    ShadowRootMarkup::from_bits(bits),
                ))
            })
            .collect();
        let templates = self.template_contents.borrow();
        let cx = HtmlContext {
            doc: &doc,
            form: HtmlForm::Markup,
            doctype: "",
            scripting: self.scripting && !scriptless,
            templates: &templates,
            shadow_roots: Some(&shadow_roots),
        };
        serialize_exact(cx, internal_id, write_inner_html, write_inner_html, 0)
    }

    #[wasm_bindgen(js_name = "textContent")]
    pub fn text_content(&self, node_id: u32) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return String::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return String::new(),
        };
        if doc.links(internal_id).is_none() {
            return String::new();
        }
        doc.text_content(internal_id)
    }

    #[wasm_bindgen(js_name = "nodeInfo", unchecked_return_type = "KsNodeInfo | null")]
    pub fn node_info(&self, node_id: u32) -> Result<JsValue, JsError> {
        let internal_id = self
            .resolve_node_id(node_id)
            .ok_or_else(|| JsError::new("node not found"))?;
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Ok(JsValue::NULL),
        };
        let info = describe_node(
            &doc,
            internal_id,
            &self.base_url,
            None,
            &mut self.node_handles.borrow_mut(),
        )
        .ok_or_else(|| JsError::new("node not found"))?;
        serde_wasm_bindgen::to_value(&info).map_err(|e| JsError::new(&e.to_string()))
    }

    /// `nodeInfo`'s `attributes` and `attributeNamespaces` alone. The shim's attribute cache
    /// reads it, so an element wrapper never keeps a full `nodeInfo` record.
    #[wasm_bindgen(
        js_name = "attributeList",
        unchecked_return_type = "KsAttributeList | null"
    )]
    pub fn attribute_list(&self, node_id: u32) -> Result<JsValue, JsError> {
        match self.read_attribute_list(node_id) {
            NodeRead::Missing => Err(JsError::new("node not found")),
            NodeRead::Busy => Ok(JsValue::NULL),
            NodeRead::Read(list) => {
                serde_wasm_bindgen::to_value(&list).map_err(|e| JsError::new(&e.to_string()))
            }
        }
    }

    pub(crate) fn read_attribute_list(&self, node_id: u32) -> NodeRead<AttributeList> {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return NodeRead::Missing;
        };
        let Ok(doc) = self.doc.try_borrow() else {
            return NodeRead::Busy;
        };
        let list = describe_attributes(&doc, internal_id);
        drop(doc);
        match list {
            Some(list) => NodeRead::Read(list),
            None => NodeRead::Missing,
        }
    }

    /// The first non-empty value of an attribute whose qualified name is `id`, as found in
    /// `nodeInfo`'s attribute list. Named-global stamping reads it for every `[id]` element and
    /// every insertion, where building the full `nodeInfo` record dominated allocation.
    #[wasm_bindgen(js_name = "idAttribute")]
    pub fn id_attribute(&self, node_id: u32) -> Option<String> {
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        let value = if doc.element(internal_id).is_some() {
            unprefixed_id(&doc, internal_id).map(str::to_owned)
        } else {
            None
        };
        drop(doc);
        value
    }

    /// Single preorder light-DOM pass collecting the buckets needed during document startup
    /// (`namedIds`, declarative shadow templates, `<svg><use>`, preload links, iframes, scripts).
    #[wasm_bindgen(js_name = "startupScan", unchecked_return_type = "KsStartupScan")]
    pub fn startup_scan(&self) -> Result<JsValue, JsError> {
        let scan = self.collect_startup_scan();
        serde_wasm_bindgen::to_value(&scan).map_err(|e| JsError::new(&e.to_string()))
    }

    pub(crate) fn collect_startup_scan(&self) -> StartupScanResult {
        self.flush_slot_assignments();
        let mut out = StartupScanResult::default();
        let mut entries: Vec<ShadowTemplateEntry> = Vec::new();
        {
            let doc = match self.doc.try_borrow() {
                Ok(d) => d,
                Err(_) => return out,
            };
            let doc_ref: &Document = &doc;
            let mut handles = self.node_handles.borrow_mut();
            let mut seen_ids: rustc_hash::FxHashSet<&str> = rustc_hash::FxHashSet::default();
            let mut stack: Vec<(NodeId, bool, bool, bool)> = Vec::new();
            let mut child = doc_ref.last_child(doc_ref.root());
            while let Some(id) = child {
                child = doc_ref.prev_sibling(id);
                stack.push((id, false, false, false));
            }
            while let Some((id, in_svg, in_template, in_shadow)) = stack.pop() {
                if doc_ref.links(id).is_none() {
                    continue;
                }
                let mut child_in_svg = in_svg;
                let mut child_in_template = in_template;
                let mut attached_shadow = None;
                if let Some(data) = doc_ref.element(id) {
                    attached_shadow = if doc_ref.scripting() {
                        doc_ref.attached_shadow_root_id(id)
                    } else {
                        None
                    };
                    if let Some(shadow) = attached_shadow {
                        entries.push(ShadowTemplateEntry::Declarative {
                            host: id,
                            root: shadow,
                        });
                    }
                    let state = scan_startup_element(
                        doc_ref,
                        data,
                        id,
                        in_svg,
                        in_template,
                        in_shadow,
                        &mut handles,
                        &mut seen_ids,
                        &mut out,
                        &mut entries,
                    );
                    child_in_svg = state.0;
                    child_in_template = state.1;
                }
                let is_template = doc_ref
                    .element(id)
                    .is_some_and(|el| el.ns.is_html() && &*el.local_name == "template");
                let children_parent = if is_template && doc_ref.scripting() {
                    doc_ref
                        .template_contents(id)
                        .filter(|&contents| doc_ref.links(contents).is_some())
                        .unwrap_or(id)
                } else {
                    id
                };
                if is_template {
                    child_in_template = true;
                }
                if let Some(shadow) = attached_shadow {
                    stack.push((shadow, child_in_svg, child_in_template, true));
                }
                let mut child = doc_ref.last_child(children_parent);
                while let Some(child_id) = child {
                    child = doc_ref.prev_sibling(child_id);
                    stack.push((child_id, child_in_svg, child_in_template, in_shadow));
                }
            }
            drop(handles);
            drop(doc);
        }
        let mut pending_roots = Vec::new();
        match self.doc.try_borrow_mut() {
            Ok(mut doc) => {
                let mut handles = self.node_handles.borrow_mut();
                for entry in entries {
                    match entry {
                        ShadowTemplateEntry::Existing(id) => {
                            out.shadow_templates.push(handles.external_for(id));
                        }
                        ShadowTemplateEntry::Declarative { host, root } => {
                            if let Some(template) = synthesize_shadow_template(&mut doc, host, root)
                            {
                                out.shadow_templates.push(handles.external_for(template));
                                pending_roots.push(root);
                            }
                        }
                    }
                }
            }
            Err(_) => {
                let mut handles = self.node_handles.borrow_mut();
                for entry in entries {
                    if let ShadowTemplateEntry::Existing(id) = entry {
                        out.shadow_templates.push(handles.external_for(id));
                    }
                }
            }
        }
        crate::dom::shadow::set_pending_declarative_roots(pending_roots);
        out
    }

    // Wrapper creation does not need CDP ids, child counts or attribute snapshots.
    #[wasm_bindgen(
        js_name = "nodeIdentity",
        unchecked_return_type = "KsNodeIdentity | null"
    )]
    pub fn node_identity(&self, node_id: u32) -> Result<JsValue, JsError> {
        let internal_id = self
            .resolve_node_id(node_id)
            .ok_or_else(|| JsError::new("node not found"))?;
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return Ok(JsValue::NULL),
        };
        let info = describe_node_identity(&doc, internal_id);
        drop(doc);
        let info = info.ok_or_else(|| JsError::new("node not found"))?;
        serde_wasm_bindgen::to_value(&info).map_err(|e| JsError::new(&e.to_string()))
    }

    // Integer code for common nodes so wrapper creation skips serde object decoding.
    #[wasm_bindgen(js_name = "nodeIdentityCode")]
    pub fn node_identity_code(&self, node_id: u32) -> i32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return NODE_IDENTITY_MISSING;
        };
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return NODE_IDENTITY_BUSY,
        };
        let code = describe_node_identity_code(&doc, internal_id).unwrap_or(NODE_IDENTITY_MISSING);
        drop(doc);
        code
    }

    #[wasm_bindgen(js_name = "identityTagTable")]
    pub fn identity_tag_table(&self) -> String {
        identity_tag_table()
    }

    /// An element's namespace (`""` for none), prefix (`""` for none) and local name, which
    /// `nodeInfo` folds into one name and omits the HTML and null namespaces from.
    #[wasm_bindgen(js_name = "elementName")]
    pub fn element_name(&self, node_id: u32) -> Option<Vec<String>> {
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        let el = doc.element(internal_id)?;
        let name = vec![
            doc.element_namespace(internal_id)
                .unwrap_or_default()
                .to_string(),
            el.prefix().map_or_else(String::new, |p| p.to_string()),
            el.local_name.to_string(),
        ];
        drop(doc);
        Some(name)
    }

    #[wasm_bindgen(js_name = "childIds")]
    pub fn child_ids(&self, node_id: u32) -> Vec<u32> {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        if doc.links(internal_id).is_none() {
            return Vec::new();
        }
        let mut handles = self.node_handles.borrow_mut();
        let ids = light_children(&doc, children_parent(&doc, internal_id))
            .map(|id| handles.external_for(id))
            .collect();
        drop(handles);
        drop(doc);
        ids
    }

    /// The number of children of `node_id`, or 0 for an unknown node.
    #[wasm_bindgen(js_name = "childCount")]
    pub fn child_count(&self, node_id: u32) -> u32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return 0;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let count = doc.child_count(children_parent(&doc, internal_id));
        drop(doc);
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// The child of `node_id` at `index`, or -1 past the end. Edge and append reads use it so a
    /// large parent is not copied out through `childIds` on every mutation.
    #[wasm_bindgen(js_name = "childIdAt")]
    pub fn child_id_at(&self, node_id: u32, index: u32) -> i32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        let child = doc.child_at(children_parent(&doc, internal_id), index as usize);
        drop(doc);
        child.map_or(-1, |id| self.external_node_id_i32(id))
    }

    /// The last child of `node_id`, or -1. An append asks for it, and counting the children first
    /// to read it by index would walk all of them for every append.
    #[wasm_bindgen(js_name = "lastChildId")]
    pub fn last_child_id(&self, node_id: u32) -> i32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        let child = doc.last_child(children_parent(&doc, internal_id));
        drop(doc);
        child.map_or(-1, |id| self.external_node_id_i32(id))
    }

    /// The position of `node_id` among its siblings, or -1 without a parent. Live ranges need it
    /// for every removal, where a list of the siblings would wrap each of them.
    #[wasm_bindgen(js_name = "childIndex")]
    pub fn child_index(&self, node_id: u32) -> i32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        let parent = doc.links(internal_id).and_then(|links| links.parent);
        let index =
            parent.and_then(|id| light_children(&doc, id).position(|child| child == internal_id));
        drop(doc);
        index.map_or(-1, |index| i32::try_from(index).unwrap_or(i32::MAX))
    }

    /// The first element child of `node_id`, or -1 when there is none.
    #[wasm_bindgen(js_name = "firstElementChildId")]
    pub fn first_element_child_id(&self, node_id: u32) -> i32 {
        self.edge_element_child_id(node_id, false)
    }

    /// The last element child of `node_id`, or -1 when there is none.
    #[wasm_bindgen(js_name = "lastElementChildId")]
    pub fn last_element_child_id(&self, node_id: u32) -> i32 {
        self.edge_element_child_id(node_id, true)
    }

    fn edge_element_child_id(&self, node_id: u32, from_end: bool) -> i32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        let parent = children_parent(&doc, internal_id);
        let mut elements = light_children(&doc, parent).filter(|&id| is_dom_element(&doc, id));
        let found = if from_end {
            elements.next_back()
        } else {
            elements.next()
        };
        drop(doc);
        found.map_or(-1, |id| self.external_node_id_i32(id))
    }

    /// The number of element children of `node_id`, or 0 for an unknown node.
    #[wasm_bindgen(js_name = "childElementCount")]
    pub fn child_element_count(&self, node_id: u32) -> u32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return 0;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let count = light_children(&doc, children_parent(&doc, internal_id))
            .filter(|&cid| is_dom_element(&doc, cid))
            .count();
        drop(doc);
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// External ids of the element children of `node_id` in tree order.
    #[wasm_bindgen(js_name = "elementChildIds")]
    pub fn element_child_ids(&self, node_id: u32) -> Vec<u32> {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        let mut handles = self.node_handles.borrow_mut();
        let ids = light_children(&doc, children_parent(&doc, internal_id))
            .filter(|&cid| is_dom_element(&doc, cid))
            .map(|cid| handles.external_for(cid))
            .collect();
        drop(handles);
        drop(doc);
        ids
    }

    /// The element child of `node_id` at `index`, or -1 past the end. A loop that inserts and reads
    /// `children[i]` uses it, as a list would be out of date after every insertion.
    #[wasm_bindgen(js_name = "elementChildIdAt")]
    pub fn element_child_id_at(&self, node_id: u32, index: u32) -> i32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        let child = light_children(&doc, children_parent(&doc, internal_id))
            .filter(|&id| is_dom_element(&doc, id))
            .nth(index as usize);
        drop(doc);
        child.map_or(-1, |id| self.external_node_id_i32(id))
    }

    /// The next (`forward = true`) or previous (`forward = false`) element sibling of `node_id`,
    /// or -1 when there is none.
    #[wasm_bindgen(js_name = "adjacentElementSiblingId")]
    pub fn adjacent_element_sibling_id(&self, node_id: u32, forward: bool) -> i32 {
        self.adjacent_id(node_id, forward, true)
    }

    /// The next (`forward = true`) or previous (`forward = false`) sibling of `node_id`, or -1 when
    /// there is none.
    #[wasm_bindgen(js_name = "adjacentSiblingId")]
    pub fn adjacent_sibling_id(&self, node_id: u32, forward: bool) -> i32 {
        self.adjacent_id(node_id, forward, false)
    }

    fn adjacent_id(&self, node_id: u32, forward: bool, elements_only: bool) -> i32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        let found = adjacent_sibling(&doc, internal_id, forward, elements_only);
        drop(doc);
        found.map_or(-1, |id| self.external_node_id_i32(id))
    }

    #[wasm_bindgen(js_name = "parentId")]
    pub fn parent_id(&self, node_id: u32) -> i32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        match doc.links(internal_id).and_then(|links| links.parent) {
            Some(p) => self.external_node_id_i32(p),
            None => -1,
        }
    }

    #[wasm_bindgen(js_name = "isInclusiveAncestor")]
    pub fn is_inclusive_ancestor(&self, ancestor_id: u32, node_id: u32) -> bool {
        let (Some(ancestor), Some(mut cur)) = (
            self.resolve_node_id(ancestor_id),
            self.resolve_node_id(node_id),
        ) else {
            return false;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if doc.links(ancestor).is_none() {
            return false;
        }
        while cur != ancestor {
            let Some(parent) = doc.links(cur).and_then(|links| links.parent) else {
                return false;
            };
            cur = parent;
        }
        true
    }

    #[wasm_bindgen(js_name = "descendantsOf")]
    pub fn descendants_of(&self, node_id: u32) -> Vec<u32> {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        collect_descendants(
            &doc,
            internal_id,
            &mut out,
            &mut self.node_handles.borrow_mut(),
        );
        out
    }

    /// The custom element name that a built-in element was created with, by a script or by the `is`
    /// attribute of its markup.
    #[wasm_bindgen(js_name = "isValue")]
    pub fn is_value(&self, node_id: u32) -> Option<String> {
        let node_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        let created_with = doc.element(node_id)?.is_value();
        let is_value = created_with
            .or_else(|| is_attribute(&doc, node_id))
            .map(str::to_owned);
        drop(doc);
        is_value
    }

    /// HTML elements under `root_id` in the order that custom element upgrades follow, by name (any
    /// hyphenated one if empty) and `is` value (`*` adds all with one); templates hold none.
    #[wasm_bindgen(js_name = "customElementCandidates")]
    pub fn custom_element_candidates(
        &self,
        root_id: u32,
        include_root: bool,
        local_name: &str,
        is: &str,
    ) -> Vec<u32> {
        let Some(root) = self.resolve_node_id(root_id) else {
            return Vec::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        let mut handles = self.node_handles.borrow_mut();
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if doc.links(id).is_none() {
                continue;
            }
            if let Some(data) = doc.element(id).filter(|d| d.ns.is_html()) {
                let local = &*data.local_name;
                let is_value = || data.is_value().or_else(|| is_attribute(&doc, id));
                let matches = match (local_name.is_empty(), is.is_empty()) {
                    (true, true) => local.contains('-'),
                    (true, false) => local.contains('-') || is_value().is_some(),
                    (false, true) => local == local_name,
                    (false, false) => local == local_name && is_value() == Some(is),
                };
                if matches && (include_root || id != root) {
                    out.push(handles.external_for(id));
                }
                if local == "template" {
                    continue;
                }
            }
            let mut child = doc.last_child(id);
            while let Some(cid) = child {
                child = doc.prev_sibling(cid);
                stack.push(cid);
            }
            stack.extend(doc.attached_shadow_root_id(id));
        }
        drop(handles);
        drop(doc);
        out
    }

    /// What `root_id`'s subtree holds that inserting or removing it has to act on, as `HAS_NAMES`
    /// and `HAS_RESOURCES`. It may report too much, so that one cheap walk can rule out the rest.
    #[wasm_bindgen(js_name = "subtreeContent")]
    pub fn subtree_content(&self, root_id: u32, if_connected: bool) -> u32 {
        let Some(root) = self.resolve_node_id(root_id) else {
            return 0;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let content = subtree_content_of(&doc, root, if_connected);
        drop(doc);
        content
    }

    /// Pairs of resource node ID and kind, in shadow-including tree order.
    #[wasm_bindgen(js_name = "insertedResourceDescendants")]
    pub fn inserted_resource_descendants(&self, root_id: u32) -> Vec<u32> {
        const MAX_DEPTH: usize = 100_000;
        let Some(root) = self.resolve_node_id(root_id) else {
            return Vec::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return Vec::new(),
        };
        let mut ancestor = root;
        let mut connected = false;
        for _ in 0..MAX_DEPTH {
            if ancestor == doc.root() {
                connected = true;
                break;
            }
            let Some(links) = doc.links(ancestor) else {
                break;
            };
            match links
                .parent
                .or_else(|| doc.shadow_root_data(ancestor).map(|data| data.host))
            {
                Some(parent) if parent != ancestor => ancestor = parent,
                _ => break,
            }
        }
        if !connected {
            return Vec::new();
        }
        let mut handles = self.node_handles.borrow_mut();
        let mut out = Vec::new();
        let mut stack = vec![(root, 0)];
        while let Some((id, depth)) = stack.pop() {
            if doc.links(id).is_none() {
                continue;
            }
            if let Some(data) = doc.element(id).filter(|data| data.ns.is_html()) {
                let local = &*data.local_name;
                let kind = match local {
                    "iframe" => 0,
                    "script" => 1,
                    "link" => 2,
                    "track" => 3,
                    _ => 4,
                };
                if id != root && kind != 4 {
                    out.extend([handles.external_for(id), kind]);
                }
                if local == "template" {
                    continue;
                }
            }
            if depth < MAX_DEPTH {
                let mut child = doc.last_child(id);
                while let Some(cid) = child {
                    child = doc.prev_sibling(cid);
                    stack.push((cid, depth + 1));
                }
                stack.extend(
                    doc.attached_shadow_root_id(id)
                        .map(|child| (child, depth + 1)),
                );
            }
        }
        drop(handles);
        drop(doc);
        out
    }

    #[wasm_bindgen(js_name = "innerTextRendered", unchecked_return_type = "string | null")]
    pub fn inner_text_rendered(&self, node_id: u32) -> JsValue {
        if self.layout_mode.get() == LayoutMode::Off {
            return JsValue::NULL;
        }
        self.ensure_style();
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return JsValue::NULL;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return JsValue::NULL,
        };
        let res = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            crate::dom::inner_text::inner_text(&doc, internal_id, Some(&doc.layout))
        }))
        .unwrap_or(None);
        drop(doc);
        match res {
            Some(s) => JsValue::from_str(&s),
            None => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "serialize")]
    pub fn serialize(&self) -> Result<Vec<u8>, JsError> {
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Ok(Vec::new()),
        };
        Ok(doc.outer_html(doc.root()).into_bytes())
    }

    #[wasm_bindgen(js_name = "fromSerialized")]
    pub fn from_serialized(bytes: &[u8], base_url: &str) -> Result<DomHandle, JsError> {
        let html = std::str::from_utf8(bytes)
            .map_err(|e| JsError::new(&format!("serialized DOM is not UTF-8: {e}")))?;
        Ok(DomHandle::new(html, base_url))
    }
}

enum ShadowTemplateEntry {
    Existing(NodeId),
    Declarative { host: NodeId, root: NodeId },
}

/// Adds a template child that lets the DOM shim claim a declarative shadow root the Wave parser
/// already attached, and registers it before the host's own template children.
fn synthesize_shadow_template(doc: &mut Document, host: NodeId, root: NodeId) -> Option<NodeId> {
    let data = doc.shadow_root_data(root)?;
    let (mode, options) = (data.mode, data.options);
    let template = doc.create_element(LocalName::from("template"), NamespaceId::Html, None);
    let mut declare = |name: &str, value: &str| {
        let attr = QualName::new(None, Namespace::from(""), LocalName::from(name));
        doc.set_attribute_by_qname(template, &attr, value);
    };
    let value = match mode {
        ShadowRootMode::Open => "open",
        ShadowRootMode::Closed => "closed",
    };
    declare("shadowrootmode", value);
    for (name, declared) in [
        ("shadowrootdelegatesfocus", options.delegates_focus),
        ("shadowrootserializable", options.serializable),
        ("shadowrootclonable", options.clonable),
    ] {
        if declared {
            declare(name, "");
        }
    }
    if let Some(first) = doc.links(host).and_then(|links| links.first_child()) {
        doc.insert_before(first, template);
    } else {
        doc.append_child(host, template);
    }
    Some(template)
}

fn scan_startup_element<'a>(
    doc: &'a Document,
    data: &ElementData,
    id: NodeId,
    in_svg: bool,
    in_template: bool,
    in_shadow: bool,
    handles: &mut NodeHandleMap,
    seen_ids: &mut rustc_hash::FxHashSet<&'a str>,
    out: &mut StartupScanResult,
    entries: &mut Vec<ShadowTemplateEntry>,
) -> (bool, bool) {
    if !in_template && !in_shadow && data.attr_len() > 0 {
        record_named_id(doc, id, seen_ids, out);
    }
    let local = &*data.local_name;
    if local == "template" {
        if !in_shadow && has_unprefixed_attr(doc, id, data, &local_name!("shadowrootmode")) {
            entries.push(ShadowTemplateEntry::Existing(id));
        }
        // Template contents stay inert for document buckets, but declarative
        // shadow roots nested inside them still attach.
        return (in_svg, true);
    }
    if in_template || in_shadow {
        return (in_svg, in_template);
    }
    let mut child_in_svg = in_svg;
    if local == "svg" {
        child_in_svg = true;
    } else if in_svg && local == "use" {
        out.svg_uses.push(handles.external_for(id));
    } else if local == "link" {
        if has_preload_rel(doc, id, data) {
            out.preload_links.push(handles.external_for(id));
        }
    } else if local == "iframe" {
        out.iframes.push(handles.external_for(id));
    } else if local == "select"
        && (has_unprefixed_attr(doc, id, data, &local_name!("multiple"))
            || has_unprefixed_attr(doc, id, data, &local_name!("size")))
    {
        out.sized_selects.push(handles.external_for(id));
    } else if local == "script" {
        out.scripts.push(handles.external_for(id));
    }
    (child_in_svg, false)
}

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StartupScanResult {
    pub(crate) named_ids: String,
    pub(crate) shadow_templates: Vec<u32>,
    pub(crate) svg_uses: Vec<u32>,
    pub(crate) preload_links: Vec<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) sized_selects: Vec<u32>,
    pub(crate) iframes: Vec<u32>,
    pub(crate) scripts: Vec<u32>,
}

fn unprefixed_id<'a>(doc: &'a Document, node: NodeId) -> Option<&'a str> {
    let el = doc.element(node)?;
    let attrs = doc.attr_pool().attrs(el);
    for (index, attr) in attrs.iter().enumerate() {
        if doc.attr_prefix(node, index).is_none()
            && attr.ns == NamespaceId::None
            && attr.local == local_name!("id")
        {
            let value = doc.strings().get(attr.value);
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn has_unprefixed_attr(
    doc: &Document,
    node: NodeId,
    data: &ElementData,
    local: &LocalName,
) -> bool {
    let attrs = doc.attr_pool().attrs(data);
    attrs
        .iter()
        .enumerate()
        .any(|(index, attr)| doc.attr_prefix(node, index).is_none() && attr.local == *local)
}

fn has_preload_rel(doc: &Document, node: NodeId, data: &ElementData) -> bool {
    let attrs = doc.attr_pool().attrs(data);
    attrs.iter().enumerate().any(|(index, attr)| {
        doc.attr_prefix(node, index).is_none()
            && attr.local == local_name!("rel")
            && doc
                .strings()
                .get(attr.value)
                .split_ascii_whitespace()
                .any(|t| t.eq_ignore_ascii_case("preload"))
    })
}

// Every non-empty id is a named property, not only valid JS identifiers.
fn record_named_id<'a>(
    doc: &'a Document,
    node: NodeId,
    seen: &mut rustc_hash::FxHashSet<&'a str>,
    out: &mut StartupScanResult,
) {
    let Some(id_val) = unprefixed_id(doc, node) else {
        return;
    };
    if !seen.insert(id_val) {
        return;
    }
    if !out.named_ids.is_empty() {
        out.named_ids.push('\0');
    }
    out.named_ids.push_str(id_val);
}
