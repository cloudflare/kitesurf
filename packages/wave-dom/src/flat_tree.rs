// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shadow flat-tree slot assignment, traversal, and HTML serialization.

use markup5ever::{local_name, LocalName};
use rustc_hash::FxHashMap;

use crate::element::{ElementData, NamespaceId};
use crate::{Damage, Document, NodeId, NodeKind, TreeLinks};

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Assign `shadow_root`'s light-DOM children to its slots and mark assignment clean.
pub fn assign_slots(doc: &mut Document, shadow_root: NodeId) {
    let Some(host) = doc.shadow_root_data(shadow_root).map(|data| data.host) else {
        return;
    };
    let slots = collect_slots(doc, shadow_root);
    let previous = clear_assignments(doc, host, &slots);
    let slot_map = first_slots_by_name(doc, &slots);
    assign_host_children(doc, host, &slot_map);
    mark_slots_clean(doc, shadow_root);
    // A restyle only reports changed styles, and a node can change slots without one. Its box
    // still moves, so this needs the same damage as moving the node in the DOM.
    for (&slot, assigned) in slots.iter().zip(&previous) {
        if doc.slot_assignments.get(&slot) != assigned.as_ref() {
            doc.mark_damage(Damage::ALL);
            doc.mark_layout_dirty(slot);
            doc.restyle_for_slot_change(slot, assigned.as_deref().unwrap_or_default());
        }
    }
}

/// Reassign every dirty shadow root in the document.
pub fn assign_all_dirty_slots(doc: &mut Document) {
    let shadows = (0..doc.shadows.len() as u32).filter_map(|index| doc.shadows.get(index));
    let dirty = shadows.filter(|data| data.slot_assignment_dirty);
    let roots = dirty.filter_map(|data| doc.element(data.host)?.shadow_root());
    let mut roots: Vec<NodeId> = roots.collect();
    roots.sort_unstable_by_key(|root| root.index());
    for root in roots {
        assign_slots(doc, root);
    }
}

fn collect_slots(doc: &Document, shadow_root: NodeId) -> Vec<NodeId> {
    let mut slots = Vec::new();
    let mut stack = Vec::new();
    push_light_children_reversed(doc, shadow_root, &mut stack);
    while let Some(node) = stack.pop() {
        if is_slot_element(doc, node) {
            slots.push(node);
        }
        push_light_children_reversed(doc, node, &mut stack);
    }
    slots
}

fn first_slots_by_name(doc: &Document, slots: &[NodeId]) -> FxHashMap<String, NodeId> {
    let mut map = FxHashMap::default();
    let name_attr = local_name!("name");
    for &slot in slots {
        let name = doc.attr(slot, &name_attr).unwrap_or("");
        map.entry(name.to_owned()).or_insert(slot);
    }
    map
}

fn clear_assignments(
    doc: &mut Document,
    host: NodeId,
    slots: &[NodeId],
) -> Vec<Option<Vec<NodeId>>> {
    let mut previous = Vec::with_capacity(slots.len());
    for slot in slots {
        let assigned = doc.slot_assignments.remove(slot);
        for node in assigned.iter().flatten() {
            doc.assigned_slot.remove(node);
        }
        previous.push(assigned);
    }
    let mut child = doc.links(host).and_then(|links| links.first_child());
    while let Some(id) = child {
        child = doc.links(id).and_then(|links| links.next_sibling);
        doc.assigned_slot.remove(&id);
    }
    previous
}

fn assign_host_children(doc: &mut Document, host: NodeId, slots: &FxHashMap<String, NodeId>) {
    let slot_attr = local_name!("slot");
    let mut child = doc.links(host).and_then(|links| links.first_child());
    while let Some(id) = child {
        child = doc.links(id).and_then(|links| links.next_sibling);
        let Some(slot) = matching_slot(doc, id, &slot_attr, slots) else {
            continue;
        };
        doc.slot_assignments.entry(slot).or_default().push(id);
        doc.assigned_slot.insert(id, slot);
    }
}

fn matching_slot(
    doc: &Document,
    child: NodeId,
    slot_attr: &LocalName,
    slots: &FxHashMap<String, NodeId>,
) -> Option<NodeId> {
    let kind = doc.links(child)?.kind;
    match kind {
        NodeKind::Text => slots.get("").copied(),
        NodeKind::Element => {
            let name = doc.attr(child, slot_attr).unwrap_or("");
            slots.get(name).copied()
        }
        _ => None,
    }
}

fn mark_slots_clean(doc: &mut Document, shadow_root: NodeId) {
    let Some(payload_idx) = doc.links(shadow_root).map(|links| links.payload_idx()) else {
        return;
    };
    if let Some(data) = doc.shadows.get_mut(payload_idx) {
        data.slot_assignment_dirty = false;
    }
}

/// Return `node`'s parent in the flat tree.
#[inline]
pub fn flat_parent(doc: &Document, node: NodeId) -> Option<NodeId> {
    if !doc.has_shadow_roots() {
        return doc.links(node)?.parent;
    }
    flat_parent_with_shadows(doc, node)
}

/// `flat_parent` for a document with shadow roots, outlined so the plain tree stays small.
#[cold]
#[inline(never)]
fn flat_parent_with_shadows(doc: &Document, node: NodeId) -> Option<NodeId> {
    if let Some(&slot) = doc.assigned_slot.get(&node) {
        return Some(slot);
    }
    let parent = doc.links(node)?.parent?;
    let Some(parent_links) = doc.links(parent) else {
        return Some(parent);
    };
    match parent_links.kind {
        NodeKind::ShadowRoot => doc.shadow_root_data(parent).map(|data| data.host),
        NodeKind::Element if is_slot_element(doc, parent) && slot_has_assigned(doc, parent) => None,
        _ => Some(parent),
    }
}

/// Return `node`'s children in the flat tree.
pub fn flat_children(doc: &Document, node: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    for_each_flat_child(doc, node, |child| out.push(child));
    out
}

/// Visit `node`'s children in the flat tree without allocating.
#[inline]
pub fn for_each_flat_child(doc: &Document, node: NodeId, mut f: impl FnMut(NodeId)) {
    if !doc.has_shadow_roots() {
        let mut child = doc.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            child = doc.links(id).and_then(|links| links.next_sibling);
            f(id);
        }
        return;
    }
    if let Some(shadow) = doc.element(node).and_then(|el| el.shadow_root()) {
        for_each_light_child(doc, shadow, &mut f);
        return;
    }
    if is_shadow_slot(doc, node) {
        if let Some(assigned) = assigned_nodes(doc, node) {
            for &child in assigned {
                f(child);
            }
            return;
        }
    }
    for_each_light_child(doc, node, &mut f);
}

#[inline]
fn for_each_light_child(doc: &Document, node: NodeId, mut f: impl FnMut(NodeId)) {
    let mut child = doc.links(node).and_then(|links| links.first_child());
    while let Some(id) = child {
        child = doc.links(id).and_then(|links| links.next_sibling);
        f(id);
    }
}

fn assigned_nodes(doc: &Document, slot: NodeId) -> Option<&[NodeId]> {
    let nodes = doc.slot_assignments.get(&slot)?;
    if nodes.is_empty() {
        return None;
    }
    Some(nodes.as_slice())
}

fn slot_has_assigned(doc: &Document, slot: NodeId) -> bool {
    doc.slot_assignments
        .get(&slot)
        .is_some_and(|nodes| !nodes.is_empty())
}

fn is_slot_element(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| el.ns.is_html() && &*el.local_name == "slot")
}

fn is_shadow_slot(doc: &Document, node: NodeId) -> bool {
    is_slot_element(doc, node) && containing_shadow_root(doc, node).is_some()
}

/// Zero-allocation iterator over a node's light-DOM children.
pub struct LightChildren<'a> {
    doc: &'a Document,
    front: Option<NodeId>,
    back: Option<NodeId>,
}

/// Return an iterator over `node`'s light-DOM children.
pub fn light_children(doc: &Document, node: NodeId) -> LightChildren<'_> {
    LightChildren {
        doc,
        front: doc.links(node).and_then(|links| links.first_child()),
        back: doc.last_child(node),
    }
}

impl Iterator for LightChildren<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        let current = self.front?;
        if self.front == self.back {
            self.front = None;
            self.back = None;
        } else {
            self.front = self.doc.links(current)?.next_sibling;
        }
        Some(current)
    }
}

impl DoubleEndedIterator for LightChildren<'_> {
    fn next_back(&mut self) -> Option<NodeId> {
        let current = self.back?;
        if self.front == self.back {
            self.front = None;
            self.back = None;
        } else {
            self.back = self.doc.prev_sibling(current);
        }
        Some(current)
    }
}

impl std::iter::FusedIterator for LightChildren<'_> {}

/// Return the shadow root that encloses `node` in the light tree.
pub fn containing_shadow_root(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut current = doc.links(node).and_then(|links| links.parent);
    while let Some(id) = current {
        let links = doc.links(id)?;
        if links.kind == NodeKind::ShadowRoot {
            return Some(id);
        }
        current = links.parent;
    }
    None
}

/// Concatenate the text of `node`'s descendants in the light tree.
pub fn text_content(doc: &Document, node: NodeId) -> String {
    let Some(links) = doc.links(node) else {
        return String::new();
    };
    match links.kind {
        NodeKind::Text => return doc.text(node).unwrap_or_default().to_owned(),
        kind if !is_text_container(kind) => return String::new(),
        _ => {}
    }
    let mut out = String::new();
    let mut current = links.first_child();
    while let Some(id) = current {
        let Some(links) = doc.links(id) else {
            break;
        };
        match links.kind {
            NodeKind::Text => out.push_str(doc.text(id).unwrap_or_default()),
            kind if is_text_container(kind) && links.first_child().is_some() => {
                current = links.first_child();
                continue;
            }
            _ => {}
        }
        current = skip_light_subtree(doc, node, links);
    }
    out
}

fn is_text_container(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Element | NodeKind::ShadowRoot | NodeKind::Document
    )
}

/// The node after `links`' subtree in light-tree pre-order, found through parent links instead
/// of a stack of pending siblings. Stops at `root` even if its later siblings are reachable.
#[inline]
pub(crate) fn skip_light_subtree<'a>(
    doc: &'a Document,
    root: NodeId,
    mut links: &'a TreeLinks,
) -> Option<NodeId> {
    loop {
        if links.next_sibling.is_some() {
            return links.next_sibling;
        }
        let parent = links.parent.filter(|&parent| parent != root)?;
        links = doc.links(parent)?;
    }
}

enum SerializeStep {
    Open(NodeId),
    Close { node: NodeId, scope_len: usize },
}

/// Serialize `node` and its descendants as HTML.
pub fn serialize_outer_html(doc: &Document, node: NodeId) -> String {
    let mut out = String::new();
    if doc.links(node).is_some() {
        let mut stack = vec![SerializeStep::Open(node)];
        let mut scope = Vec::new();
        write_serialized(doc, &mut stack, &mut out, &mut scope);
    }
    out
}

/// Serialize `node`'s children as HTML.
pub fn serialize_inner_html(doc: &Document, node: NodeId) -> String {
    let mut out = String::new();
    let mut stack = Vec::new();
    push_serialize_children_reversed(doc, serialization_children_parent(doc, node), &mut stack);
    let mut scope = Vec::new();
    write_serialized(doc, &mut stack, &mut out, &mut scope);
    out
}

fn serialization_children_parent(doc: &Document, node: NodeId) -> NodeId {
    let Some(el) = doc.element(node) else {
        return node;
    };
    if el.ns.is_html() && &*el.local_name == "template" {
        if let Some(contents) = el.template_contents() {
            return contents;
        }
    }
    node
}

fn is_raw_text_element(doc: &Document, el: &ElementData) -> bool {
    let name: &str = &el.local_name;
    if !el.ns.is_html() {
        return false;
    }
    matches!(
        name,
        "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext"
    ) || (doc.scripting() && name == "noscript")
}

fn text_parent_is_raw(doc: &Document, node: NodeId) -> bool {
    let Some(parent) = doc.links(node).and_then(|links| links.parent) else {
        return false;
    };
    doc.element(parent)
        .is_some_and(|el| is_raw_text_element(doc, el))
}

fn write_serialized(
    doc: &Document,
    stack: &mut Vec<SerializeStep>,
    out: &mut String,
    scope: &mut Vec<(String, String)>,
) {
    while let Some(step) = stack.pop() {
        match step {
            SerializeStep::Open(node) => write_node_open(doc, node, stack, out, scope),
            SerializeStep::Close { node, scope_len } => {
                write_node_close(doc, node, out);
                if doc.is_xml() {
                    scope.truncate(scope_len);
                }
            }
        }
    }
}

fn write_node_open(
    doc: &Document,
    node: NodeId,
    stack: &mut Vec<SerializeStep>,
    out: &mut String,
    scope: &mut Vec<(String, String)>,
) {
    let Some(links) = doc.links(node) else {
        return;
    };
    match links.kind {
        NodeKind::Element => write_element_open(doc, node, stack, out, scope),
        NodeKind::Text => {
            if let Some(text) = doc.text(node) {
                if doc.is_xml() {
                    push_escaped_xml::<false>(out, text);
                } else if text_parent_is_raw(doc, node) {
                    out.push_str(text);
                } else {
                    push_escaped::<false>(out, text);
                }
            }
        }
        NodeKind::Comment => {
            if let Some(text) = doc.text(node) {
                out.push_str("<!--");
                push_escaped_markup_body(out, text, BodyKind::Comment, doc.is_xml());
                out.push_str("-->");
            }
        }
        NodeKind::Document | NodeKind::ShadowRoot => {
            push_serialize_children_reversed(doc, node, stack);
        }
        NodeKind::DocumentType => {
            if doc.is_xml() {
                write_doctype(doc, node, out);
            }
        }
        NodeKind::ProcessingInstruction => write_processing_instruction(doc, node, out),
    }
}

fn write_doctype(doc: &Document, node: NodeId, out: &mut String) {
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

fn write_processing_instruction(doc: &Document, node: NodeId, out: &mut String) {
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

fn write_qualified_element_name(el: &ElementData, out: &mut String) {
    if let Some(prefix) = el
        .prefix()
        .map(|p| p.as_ref())
        .filter(|p: &&str| !p.is_empty())
    {
        push_sanitized_name(out, prefix);
        out.push(':');
    }
    push_sanitized_name(out, &el.local_name);
}

fn write_element_open(
    doc: &Document,
    node: NodeId,
    stack: &mut Vec<SerializeStep>,
    out: &mut String,
    scope: &mut Vec<(String, String)>,
) {
    let Some(el) = doc.element(node) else {
        return;
    };
    let scope_len = scope.len();
    out.push('<');
    write_qualified_element_name(el, out);
    let pool = doc.attr_pool();
    let xml = doc.is_xml();
    if xml {
        if let Some((prefix, uri)) = element_ns_binding(el) {
            declare_xmlns_if_needed(out, scope, &prefix, &uri);
        } else if !scope_binding_matches(scope, "", "") {
            declare_xmlns_if_needed(out, scope, "", "");
        }
    }
    for (rel, attr) in el.attrs(pool).iter().enumerate() {
        let slot = el.attr_start + rel as u32;
        let stored_prefix = pool
            .prefix(slot)
            .map(|p| p.as_ref())
            .filter(|p: &&str| !p.is_empty());
        let prefix = stored_prefix.or_else(|| canonical_attr_prefix(attr.ns));
        if xml {
            if let Some(uri) = attr_ns_uri(attr.ns, pool, slot) {
                if let Some(prefix) = prefix {
                    declare_xmlns_if_needed(out, scope, prefix, &uri);
                }
            }
        }
        out.push(' ');
        if let Some(prefix) = prefix {
            push_sanitized_name(out, prefix);
            out.push(':');
        }
        push_sanitized_name(out, &attr.local);
        out.push_str("=\"");
        let value = doc.strings().get(attr.value);
        if xml {
            push_escaped_xml::<true>(out, value);
        } else {
            push_escaped::<true>(out, value);
        }
        out.push('"');
    }
    let children_parent = serialization_children_parent(doc, node);
    let has_children = doc
        .links(children_parent)
        .and_then(|links| links.first_child())
        .is_some();
    if xml {
        if !has_children {
            out.push_str("/>");
            if !scope.is_empty() {
                scope.truncate(scope_len);
            }
            return;
        }
        out.push('>');
        stack.push(SerializeStep::Close { node, scope_len });
        push_serialize_children_reversed(doc, children_parent, stack);
        return;
    }
    out.push('>');
    if is_void_element(el) {
        return;
    }
    stack.push(SerializeStep::Close { node, scope_len });
    push_serialize_children_reversed(doc, children_parent, stack);
}

fn element_ns_binding(el: &ElementData) -> Option<(String, String)> {
    let uri = match el.ns {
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

fn attr_ns_uri(ns: NamespaceId, pool: &crate::element::AttrPool, slot: u32) -> Option<String> {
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
    out: &mut String,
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

fn push_xmlns_declaration(out: &mut String, prefix: &str, uri: &str) {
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

fn write_node_close(doc: &Document, node: NodeId, out: &mut String) {
    let Some(el) = doc.element(node) else {
        return;
    };
    out.push_str("</");
    if doc.is_xml() {
        write_qualified_element_name(el, out);
    } else {
        push_sanitized_name(out, &el.local_name);
    }
    out.push('>');
}

fn push_serialize_children_reversed(doc: &Document, node: NodeId, stack: &mut Vec<SerializeStep>) {
    let mut child = doc.last_child(node);
    while let Some(id) = child {
        stack.push(SerializeStep::Open(id));
        child = doc.prev_sibling(id);
    }
}

fn push_light_children_reversed(doc: &Document, node: NodeId, stack: &mut Vec<NodeId>) {
    let mut child = doc.last_child(node);
    while let Some(id) = child {
        stack.push(id);
        child = doc.prev_sibling(id);
    }
}

fn is_void_element(el: &ElementData) -> bool {
    let name: &str = &el.local_name;
    el.ns.is_html() && VOID_ELEMENTS.contains(&name)
}

/// What a raw comment or processing-instruction body must not contain.
#[derive(Clone, Copy)]
enum BodyKind {
    Comment,
    ProcessingInstruction,
}

/// Escape sequences that could close or reopen a comment or processing instruction.
fn push_escaped_markup_body(out: &mut String, text: &str, kind: BodyKind, xml: bool) {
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
fn push_sanitized_name(out: &mut String, name: &str) {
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

fn push_escaped_xml<const ESCAPE_QUOTES: bool>(out: &mut String, text: &str) {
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

fn push_escaped<const ESCAPE_QUOTES: bool>(out: &mut String, text: &str) {
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        let entity = match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' if ESCAPE_QUOTES => "&quot;",
            '\u{00A0}' => "&nbsp;",
            _ => continue,
        };
        out.push_str(&text[start..index]);
        out.push_str(entity);
        start = index + ch.len_utf8();
    }
    out.push_str(&text[start..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::{NamespaceId, ShadowRootMode};
    use crate::Document;
    use markup5ever::LocalName;

    fn html_element(doc: &mut Document, name: &str) -> NodeId {
        doc.create_element(LocalName::from(name), NamespaceId::Html, None)
    }

    fn text_node(doc: &mut Document, text: &str) -> NodeId {
        doc.create_text(text)
    }

    fn set_attr(doc: &mut Document, node: NodeId, name: &str, value: &str) {
        doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value);
    }

    fn shadow_host(doc: &mut Document) -> (NodeId, NodeId) {
        let host = html_element(doc, "div");
        doc.append_child(doc.root(), host);
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root attaches");
        (host, shadow)
    }

    #[test]
    fn light_children_can_meet_in_the_middle_without_wrapping() {
        let mut doc = Document::new();
        let parent = html_element(&mut doc, "p");
        assert_eq!(light_children(&doc, parent).next_back(), None);
        let a = text_node(&mut doc, "a");
        let b = html_element(&mut doc, "span");
        let c = text_node(&mut doc, "c");
        for child in [a, b, c] {
            doc.append_child(parent, child);
        }
        assert_eq!(
            light_children(&doc, parent).rev().collect::<Vec<_>>(),
            [c, b, a]
        );
        let mut children = light_children(&doc, parent);
        assert_eq!(children.next(), Some(a));
        assert_eq!(children.next_back(), Some(c));
        assert_eq!(children.next_back(), Some(b));
        assert_eq!(children.next(), None);
        assert_eq!(children.next_back(), None);
    }

    #[test]
    fn flat_child_fast_path_matches_light_dom_and_shadow_docs() {
        let mut plain = Document::new();
        let parent = html_element(&mut plain, "div");
        plain.append_child(plain.root(), parent);
        let first = html_element(&mut plain, "span");
        let text = text_node(&mut plain, "hi");
        let last = html_element(&mut plain, "p");
        for child in [first, text, last] {
            plain.append_child(parent, child);
        }
        let mut fast = Vec::new();
        for_each_flat_child(&plain, parent, |child| fast.push(child));
        assert_eq!(fast, vec![first, text, last]);
        assert_eq!(flat_children(&plain, parent), fast);
        assert_eq!(light_children(&plain, parent).collect::<Vec<_>>(), fast);
        assert_eq!(flat_parent(&plain, first), Some(parent));
        assert_eq!(flat_parent(&plain, plain.root()), None);

        let mut shadowed = Document::new();
        let _ = shadow_host(&mut shadowed);
        let parent = html_element(&mut shadowed, "div");
        shadowed.append_child(shadowed.root(), parent);
        let first = html_element(&mut shadowed, "span");
        let text = text_node(&mut shadowed, "hi");
        let last = html_element(&mut shadowed, "p");
        for child in [first, text, last] {
            shadowed.append_child(parent, child);
        }
        let mut slow = Vec::new();
        for_each_flat_child(&shadowed, parent, |child| slow.push(child));
        assert_eq!(slow, vec![first, text, last]);
        assert_eq!(slow.len(), fast.len());
        assert_eq!(flat_children(&shadowed, parent), slow);
        assert_eq!(flat_parent(&shadowed, first), Some(parent));
    }

    #[test]
    fn slot_assignment_matches_named_and_default_slots() {
        let mut doc = Document::new();
        let (host, shadow) = shadow_host(&mut doc);

        let named = html_element(&mut doc, "slot");
        set_attr(&mut doc, named, "name", "title");
        let named_fallback = text_node(&mut doc, "named fallback");
        doc.append_child(named, named_fallback);

        let default = html_element(&mut doc, "slot");
        let default_fallback = text_node(&mut doc, "default fallback");
        doc.append_child(default, default_fallback);

        let empty = html_element(&mut doc, "slot");
        set_attr(&mut doc, empty, "name", "empty");
        let empty_fallback = text_node(&mut doc, "empty fallback");
        doc.append_child(empty, empty_fallback);

        let duplicate = html_element(&mut doc, "slot");
        set_attr(&mut doc, duplicate, "name", "title");
        for slot in [named, default, empty, duplicate] {
            doc.append_child(shadow, slot);
        }

        let heading = html_element(&mut doc, "h1");
        set_attr(&mut doc, heading, "slot", "title");
        let paragraph = html_element(&mut doc, "p");
        let tail = text_node(&mut doc, "tail");
        let orphan = html_element(&mut doc, "span");
        set_attr(&mut doc, orphan, "slot", "missing");
        for child in [heading, paragraph, tail, orphan] {
            doc.append_child(host, child);
        }

        assign_slots(&mut doc, shadow);

        assert_eq!(doc.slot_assignments.get(&named), Some(&vec![heading]));
        assert_eq!(
            doc.slot_assignments.get(&default),
            Some(&vec![paragraph, tail])
        );
        assert!(!doc.slot_assignments.contains_key(&empty));
        assert!(!doc.slot_assignments.contains_key(&duplicate));
        assert_eq!(doc.assigned_slot.get(&heading), Some(&named));
        assert_eq!(doc.assigned_slot.get(&paragraph), Some(&default));
        assert_eq!(doc.assigned_slot.get(&tail), Some(&default));
        assert!(!doc.assigned_slot.contains_key(&orphan));
        assert_eq!(
            doc.shadow_root_data(shadow)
                .map(|data| data.slot_assignment_dirty),
            Some(false)
        );

        assert_eq!(flat_parent(&doc, heading), Some(named));
        assert_eq!(flat_parent(&doc, paragraph), Some(default));
        assert_eq!(flat_parent(&doc, tail), Some(default));
        assert_eq!(flat_parent(&doc, named_fallback), None);
        assert_eq!(flat_parent(&doc, default_fallback), None);
        assert_eq!(flat_parent(&doc, empty_fallback), Some(empty));
        assert_eq!(flat_children(&doc, named), vec![heading]);
        assert_eq!(flat_children(&doc, default), vec![paragraph, tail]);
        assert_eq!(flat_children(&doc, empty), vec![empty_fallback]);
    }

    #[test]
    fn reassigning_slots_clears_prior_assignments() {
        let mut doc = Document::new();
        let (host, shadow) = shadow_host(&mut doc);

        let named = html_element(&mut doc, "slot");
        set_attr(&mut doc, named, "name", "title");
        let default = html_element(&mut doc, "slot");
        doc.append_child(shadow, named);
        doc.append_child(shadow, default);

        let child = html_element(&mut doc, "span");
        set_attr(&mut doc, child, "slot", "title");
        doc.append_child(host, child);
        assign_slots(&mut doc, shadow);
        assert_eq!(doc.assigned_slot.get(&child), Some(&named));

        set_attr(&mut doc, child, "slot", "other");
        assign_slots(&mut doc, shadow);
        assert!(!doc.assigned_slot.contains_key(&child));
        assert!(!doc.slot_assignments.contains_key(&named));

        set_attr(&mut doc, child, "slot", "title");
        assign_slots(&mut doc, shadow);
        doc.detach_node(child);
        assign_slots(&mut doc, shadow);
        assert!(!doc.assigned_slot.contains_key(&child));
        assert!(!doc.slot_assignments.contains_key(&named));
    }

    #[test]
    fn only_a_changed_assignment_damages_boxes() {
        let mut doc = Document::new();
        let (host, shadow) = shadow_host(&mut doc);
        let named = html_element(&mut doc, "slot");
        set_attr(&mut doc, named, "name", "title");
        let default = html_element(&mut doc, "slot");
        doc.append_child(shadow, named);
        doc.append_child(shadow, default);
        let child = html_element(&mut doc, "span");
        doc.append_child(host, child);
        let mut damage_of = |node: NodeId, name: &str, value: &str| {
            doc.resolve_styles();
            doc.take_damage();
            set_attr(&mut doc, node, name, value);
            doc.resolve_styles();
            (doc.assigned_slot(child), doc.damage())
        };

        let (slot, damage) = damage_of(child, "slot", "title");
        assert_eq!(slot, Some(named));
        assert!(damage.contains(Damage::CONSTRUCT_BOX | Damage::LAYOUT));
        let (slot, damage) = damage_of(child, "title", "unrelated");
        assert_eq!(slot, Some(named));
        assert!(!damage.contains(Damage::CONSTRUCT_BOX));
        assert!(!damage.contains(Damage::LAYOUT));
        let (slot, damage) = damage_of(named, "name", "renamed");
        assert_eq!(slot, None);
        assert!(damage.contains(Damage::CONSTRUCT_BOX | Damage::LAYOUT));
    }

    #[test]
    fn dirty_slotted_nodes_flag_the_shadow_elements_around_their_slots() {
        let mut doc = Document::new();
        let (host, shadow) = shadow_host(&mut doc);
        let inner_host = html_element(&mut doc, "div");
        doc.append_child(shadow, inner_host);
        let slot = html_element(&mut doc, "slot");
        doc.append_child(inner_host, slot);
        let inner_shadow = doc
            .attach_shadow(inner_host, ShadowRootMode::Open)
            .expect("inner shadow root attaches");
        let wrapper = html_element(&mut doc, "div");
        doc.append_child(inner_shadow, wrapper);
        let inner_slot = html_element(&mut doc, "slot");
        doc.append_child(wrapper, inner_slot);
        let unrelated = html_element(&mut doc, "div");
        doc.append_child(inner_shadow, unrelated);
        let child = html_element(&mut doc, "p");
        doc.append_child(host, child);
        doc.resolve_styles();
        doc.clear_all_layout_dirty();
        let flags_around = |doc: &Document| {
            let around = [host, inner_host, slot, wrapper, inner_slot];
            around.map(|id| doc.has_dirty_layout_descendants(id))
        };
        assert_eq!(flags_around(&doc), [false; 5]);

        doc.mark_layout_dirty(child);
        assert_eq!(flags_around(&doc), [true; 5]);
        assert!(!doc.has_dirty_layout_descendants(unrelated));
        doc.clear_all_layout_dirty();
        assert_eq!(flags_around(&doc), [false; 5]);
        assert!(!doc.is_layout_dirty(child));
    }

    #[test]
    fn flat_tree_traversal_crosses_shadow_boundary() {
        let mut doc = Document::new();
        let (host, shadow) = shadow_host(&mut doc);

        let slot = html_element(&mut doc, "slot");
        let direct = html_element(&mut doc, "span");
        doc.append_child(shadow, slot);
        doc.append_child(shadow, direct);

        let slotted = html_element(&mut doc, "p");
        doc.append_child(host, slotted);
        assign_all_dirty_slots(&mut doc);

        assert_eq!(doc.assigned_slot.get(&slotted), Some(&slot));
        assert_eq!(flat_parent(&doc, slotted), Some(slot));
        assert_eq!(flat_parent(&doc, slot), Some(host));
        assert_eq!(flat_parent(&doc, direct), Some(host));
        assert_eq!(flat_parent(&doc, host), Some(doc.root()));
        assert_eq!(flat_children(&doc, host), vec![slot, direct]);
        assert_eq!(flat_children(&doc, slot), vec![slotted]);

        let mut collected = Vec::new();
        for_each_flat_child(&doc, host, |child| collected.push(child));
        assert_eq!(collected, vec![slot, direct]);
        assert_eq!(
            light_children(&doc, host).collect::<Vec<_>>(),
            vec![slotted]
        );
        assert_eq!(containing_shadow_root(&doc, slot), Some(shadow));
        assert_eq!(containing_shadow_root(&doc, direct), Some(shadow));
        assert_eq!(containing_shadow_root(&doc, host), None);
        assert_eq!(containing_shadow_root(&doc, slotted), None);
    }

    #[test]
    fn serializes_elements_attributes_and_escaped_text() {
        let mut doc = Document::new();
        let div = html_element(&mut doc, "div");
        set_attr(&mut doc, div, "id", "main");
        set_attr(&mut doc, div, "title", "a & \"b\" < c > d");
        let text = text_node(&mut doc, "x & y < z > w");
        doc.append_child(div, text);

        let br = html_element(&mut doc, "br");
        doc.append_child(div, br);
        let img = html_element(&mut doc, "img");
        set_attr(&mut doc, img, "src", "x.png");
        doc.append_child(div, img);
        let comment = doc.create_comment("note");
        doc.append_child(div, comment);
        let nested = html_element(&mut doc, "span");
        let inner_text = text_node(&mut doc, "inner");
        doc.append_child(nested, inner_text);
        doc.append_child(div, nested);

        assert_eq!(
            serialize_outer_html(&doc, div),
            "<div id=\"main\" title=\"a &amp; &quot;b&quot; &lt; c &gt; d\">x &amp; y &lt; z &gt; w<br><img src=\"x.png\"><!--note--><span>inner</span></div>"
        );
        assert_eq!(
            serialize_inner_html(&doc, div),
            "x &amp; y &lt; z &gt; w<br><img src=\"x.png\"><!--note--><span>inner</span>"
        );
        assert_eq!(text_content(&doc, div), "x & y < z > winner");
        assert_eq!(serialize_outer_html(&doc, text), "x &amp; y &lt; z &gt; w");
    }

    #[test]
    fn void_elements_omit_closing_tags() {
        let mut doc = Document::new();
        for name in VOID_ELEMENTS {
            let element = html_element(&mut doc, name);
            assert_eq!(serialize_outer_html(&doc, element), format!("<{name}>"));
            assert_eq!(serialize_inner_html(&doc, element), "");
        }
    }

    #[test]
    fn appending_light_child_after_resolve_reassigns_slots() {
        let mut doc = Document::new();
        let (host, shadow) = shadow_host(&mut doc);
        let slot = html_element(&mut doc, "slot");
        doc.append_child(shadow, slot);
        doc.resolve_styles();
        let span = html_element(&mut doc, "span");
        doc.append_child(host, span);
        doc.resolve_styles();
        assert_eq!(flat_parent(&doc, span), Some(slot));

        let second = html_element(&mut doc, "span");
        doc.append_child(host, second);
        doc.resolve_styles();
        assert_eq!(flat_parent(&doc, second), Some(slot));
        assert_eq!(flat_children(&doc, slot), vec![span, second]);
    }

    #[test]
    fn serialization_handles_template_contents_raw_text_and_nbsp() {
        let mut doc = Document::new();
        let template = html_element(&mut doc, "template");
        let contents = doc.create_node(NodeKind::Document);
        doc.element_mut(template)
            .expect("template element")
            .ensure_rare()
            .template_contents = Some(contents);
        let inner = html_element(&mut doc, "span");
        doc.append_child(contents, inner);
        let direct = html_element(&mut doc, "p");
        doc.append_child(template, direct);
        assert_eq!(
            serialize_outer_html(&doc, template),
            "<template><span></span></template>"
        );
        assert_eq!(serialize_inner_html(&doc, template), "<span></span>");

        let script = html_element(&mut doc, "script");
        let script_text = text_node(&mut doc, "if (a < b && c > d) {}");
        doc.append_child(script, script_text);
        assert_eq!(
            serialize_outer_html(&doc, script),
            "<script>if (a < b && c > d) {}</script>"
        );

        let div = html_element(&mut doc, "div");
        let nbsp_text = text_node(&mut doc, "a\u{00A0}b");
        doc.append_child(div, nbsp_text);
        set_attr(&mut doc, div, "title", "x\u{00A0}y");
        assert_eq!(
            serialize_outer_html(&doc, div),
            "<div title=\"x&nbsp;y\">a&nbsp;b</div>"
        );
    }

    #[test]
    fn xml_serialization_emits_pi_doctype_prefix_and_self_closing_elements() {
        use crate::parse::parse_xml;
        use crate::Viewport;
        use url::Url;

        let url = Url::parse("https://example.test/").expect("url parses");
        let doc = parse_xml(
            "<!DOCTYPE root SYSTEM \"sys\"><?pi data?><root xmlns:foo=\"urn:test\"><foo:bar><br/></foo:bar></root>",
            url,
            Viewport::default(),
        );
        assert!(doc.is_xml());
        let doctype = doc.doctype_node().expect("doctype node");
        assert_eq!(
            doc.doctype_info(doctype).map(|d| d.name.as_str()),
            Some("root")
        );
        assert_eq!(
            doc.links(doc.root())
                .and_then(|l| l.first_child())
                .and_then(|id| doc.links(id))
                .map(|l| l.kind),
            Some(NodeKind::DocumentType)
        );
        assert_eq!(
            serialize_outer_html(&doc, doctype),
            "<!DOCTYPE root SYSTEM \"sys\">"
        );

        let mut stack = vec![doc.root()];
        let mut root_el = None;
        let mut foo_bar = None;
        let mut pi = None;
        while let Some(node) = stack.pop() {
            let Some(links) = doc.links(node) else {
                continue;
            };
            if links.kind == NodeKind::ProcessingInstruction {
                pi = Some(node);
            }
            if let Some(el) = doc.element(node) {
                if &*el.local_name == "root" {
                    root_el = Some(node);
                }
                if &*el.local_name == "bar" {
                    foo_bar = Some(node);
                }
            }
            let mut child = links.first_child();
            while let Some(id) = child {
                stack.push(id);
                child = doc.links(id).and_then(|l| l.next_sibling);
            }
        }
        assert!(root_el.is_some());
        let pi = pi.expect("pi node");
        let info = doc.pi_info(pi).expect("pi info");
        assert_eq!(info.target, "pi");
        assert_eq!(info.data, "data");
        assert_eq!(serialize_outer_html(&doc, pi), "<?pi data?>");

        let foo_bar = foo_bar.expect("foo:bar element");
        assert_eq!(
            doc.element(foo_bar).map(|el| el.ns),
            Some(NamespaceId::Custom)
        );
        assert_eq!(
            doc.element_namespace(foo_bar),
            Some(markup5ever::Namespace::from("urn:test"))
        );
        let html = serialize_outer_html(&doc, foo_bar);
        assert!(html.starts_with("<foo:bar"), "{html}");
        assert!(html.contains("xmlns:foo=\"urn:test\""), "{html}");
        assert!(html.contains("<br/>"), "{html}");
        assert!(serialize_outer_html(&doc, doc.root()).contains("<?pi data?>"));
    }

    #[test]
    fn xml_serialization_tracks_in_scope_known_and_custom_namespaces() {
        let mut doc = Document::new();
        doc.set_xml(true);
        let root = html_element(&mut doc, "div");
        let svg = doc.create_element(LocalName::from("svg"), NamespaceId::Svg, None);
        let anchor = doc.create_element(LocalName::from("a"), NamespaceId::Svg, None);
        doc.set_attr(
            anchor,
            LocalName::from("href"),
            NamespaceId::XLink,
            Some(markup5ever::Prefix::from("xlink")),
            "https://example.test/",
        );
        let nested_html = html_element(&mut doc, "span");
        let sibling = html_element(&mut doc, "p");
        let doc_root = doc.root();
        doc.append_child(doc_root, root);
        doc.append_child(doc_root, sibling);
        doc.append_child(root, svg);
        doc.append_child(svg, anchor);
        doc.append_child(svg, nested_html);
        let out = serialize_outer_html(&doc, root);
        assert!(
            out.starts_with("<div xmlns=\"http://www.w3.org/1999/xhtml\">"),
            "{out}"
        );
        assert!(
            out.contains("<svg xmlns=\"http://www.w3.org/2000/svg\">"),
            "{out}"
        );
        assert!(
            out.contains("xmlns:xlink=\"http://www.w3.org/1999/xlink\""),
            "{out}"
        );
        assert!(
            out.contains("xlink:href=\"https://example.test/\""),
            "{out}"
        );
        assert!(
            out.contains("<span xmlns=\"http://www.w3.org/1999/xhtml\"/>"),
            "{out}"
        );
        let sibling_out = serialize_outer_html(&doc, sibling);
        assert_eq!(sibling_out, "<p xmlns=\"http://www.w3.org/1999/xhtml\"/>");
    }

    #[test]
    fn xml_serialization_self_closes_html_void_names() {
        let mut doc = Document::new();
        doc.set_xml(true);
        let br = html_element(&mut doc, "br");
        doc.append_child(doc.root(), br);
        assert_eq!(
            serialize_outer_html(&doc, br),
            "<br xmlns=\"http://www.w3.org/1999/xhtml\"/>"
        );
        let img = html_element(&mut doc, "img");
        let text = text_node(&mut doc, "x");
        doc.append_child(img, text);
        doc.append_child(doc.root(), img);
        assert_eq!(
            serialize_outer_html(&doc, img),
            "<img xmlns=\"http://www.w3.org/1999/xhtml\">x</img>"
        );
    }

    #[test]
    fn shadow_root_serializes_children_without_host_content() {
        let mut doc = Document::new();
        let (host, shadow) = shadow_host(&mut doc);

        let shadow_child = html_element(&mut doc, "span");
        doc.append_child(shadow, shadow_child);
        let light_child = html_element(&mut doc, "p");
        doc.append_child(host, light_child);

        assert_eq!(serialize_outer_html(&doc, host), "<div><p></p></div>");
        assert_eq!(serialize_outer_html(&doc, shadow), "<span></span>");
        assert_eq!(serialize_inner_html(&doc, shadow), "<span></span>");
        assert_eq!(text_content(&doc, host), "");
    }

    fn append_element(doc: &mut Document, parent: NodeId, name: &str) -> NodeId {
        let node = html_element(doc, name);
        assert!(doc.append_child(parent, node));
        node
    }

    fn append_text(doc: &mut Document, parent: NodeId, text: &str) {
        let node = text_node(doc, text);
        assert!(doc.append_child(parent, node));
    }

    #[test]
    fn text_content_reads_light_descendants_in_order_within_the_root() {
        let mut doc = Document::new();
        let root = doc.root();
        let outer = append_element(&mut doc, root, "section");
        let div = append_element(&mut doc, outer, "div");
        append_text(&mut doc, div, "a");
        let span = append_element(&mut doc, div, "span");
        append_text(&mut doc, span, "b");
        let em = append_element(&mut doc, span, "em");
        append_text(&mut doc, em, "c");
        let comment = doc.create_comment("skip");
        doc.append_child(div, comment);
        append_text(&mut doc, div, "d");
        let empty = append_element(&mut doc, div, "p");
        append_text(&mut doc, div, "e");
        append_text(&mut doc, outer, "outside");

        assert_eq!(text_content(&doc, div), "abcde");
        assert_eq!(text_content(&doc, span), "bc");
        assert_eq!(text_content(&doc, em), "c");
        assert_eq!(text_content(&doc, empty), "");
        assert_eq!(text_content(&doc, root), "abcdeoutside");
    }

    #[test]
    fn text_content_of_leaves_empty_and_stale_nodes() {
        let mut doc = Document::new();
        let text = text_node(&mut doc, "leaf");
        let blank = text_node(&mut doc, "");
        let comment = doc.create_comment("note");
        let pi = doc.create_processing_instruction("pi", "data");
        assert_eq!(text_content(&doc, text), "leaf");
        assert_eq!(text_content(&doc, blank), "");
        assert_eq!(text_content(&doc, comment), "");
        assert_eq!(text_content(&doc, pi), "");

        let holder = html_element(&mut doc, "div");
        assert_eq!(text_content(&doc, holder), "");
        for child in [blank, comment, pi] {
            assert!(doc.append_child(holder, child));
        }
        let shell = append_element(&mut doc, holder, "span");
        assert_eq!(text_content(&doc, shell), "");
        assert_eq!(text_content(&doc, holder), "");
        doc.append_child(holder, text);
        assert_eq!(text_content(&doc, holder), "leaf");

        doc.remove_node(holder);
        assert_eq!(text_content(&doc, holder), "");
        assert_eq!(text_content(&doc, text), "");
    }

    #[test]
    fn text_content_excludes_template_contents_and_shadow_trees() {
        let mut doc = Document::new();
        let root = doc.root();
        let template = append_element(&mut doc, root, "template");
        let contents = doc.create_node(NodeKind::Document);
        doc.element_mut(template)
            .expect("template element")
            .ensure_rare()
            .template_contents = Some(contents);
        let inner = append_element(&mut doc, contents, "span");
        append_text(&mut doc, inner, "inner");
        append_text(&mut doc, template, "direct");
        assert_eq!(text_content(&doc, template), "direct");
        assert_eq!(text_content(&doc, contents), "inner");

        let (host, shadow) = shadow_host(&mut doc);
        append_text(&mut doc, shadow, "shadow ");
        let slot = append_element(&mut doc, shadow, "slot");
        append_text(&mut doc, slot, "fallback");
        let tail = append_element(&mut doc, shadow, "b");
        append_text(&mut doc, tail, " tail");
        let light = append_element(&mut doc, host, "p");
        append_text(&mut doc, light, "light");
        assign_slots(&mut doc, shadow);
        assert_eq!(flat_children(&doc, slot), vec![light]);

        assert_eq!(text_content(&doc, host), "light");
        assert_eq!(text_content(&doc, shadow), "shadow fallback tail");
        assert_eq!(text_content(&doc, slot), "fallback");
        assert_eq!(text_content(&doc, root), "directlight");
    }

    #[test]
    fn comments_and_pis_cannot_close_or_reopen_markup() {
        let mut doc = Document::new();
        let comment = doc.create_comment("--><img src=x><!--");
        let html = serialize_outer_html(&doc, comment);
        assert_eq!(html, "<!----&gt;<img src=x>&lt;!---->");
        let leading_gt = doc.create_comment(">");
        assert_eq!(serialize_outer_html(&doc, leading_gt), "<!--&gt;-->");
        let leading_arrow = doc.create_comment("->");
        assert_eq!(serialize_outer_html(&doc, leading_arrow), "<!---&gt;-->");
        let safe = doc.create_comment("note");
        assert_eq!(serialize_outer_html(&doc, safe), "<!--note-->");

        let pi = doc.create_processing_instruction("pi", "a?>b");
        assert_eq!(serialize_outer_html(&doc, pi), "<?pi a?&gt;b?>");
    }

    #[test]
    fn xml_comments_never_contain_double_hyphens() {
        let mut doc = Document::new();
        doc.set_xml(true);
        let comment = doc.create_comment("a--b-");
        let out = serialize_outer_html(&doc, comment);
        assert_eq!(out, "<!--a-&#45;b&#45;-->");
        assert!(!out[4..out.len() - 3].contains("--"), "{out}");
        let safe = doc.create_comment("plain");
        assert_eq!(serialize_outer_html(&doc, safe), "<!--plain-->");
    }

    #[test]
    fn crafted_names_cannot_break_out_of_tags_or_attributes() {
        let mut doc = Document::new();
        let el = doc.create_element(
            LocalName::from("div onclick=alert(1)"),
            NamespaceId::Html,
            None,
        );
        set_attr(&mut doc, el, "x\" onmouseover=\"evil", "v");
        doc.append_child(doc.root(), el);
        let html = serialize_outer_html(&doc, el);
        assert_eq!(
            html,
            "<div_onclick_alert(1) x__onmouseover__evil=\"v\"></div_onclick_alert(1)>"
        );
        assert!(!html.contains(" onclick="), "{html}");
        assert!(!html.contains(" onmouseover="), "{html}");

        let safe = html_element(&mut doc, "div");
        set_attr(&mut doc, safe, "id", "ok");
        assert_eq!(serialize_outer_html(&doc, safe), "<div id=\"ok\"></div>");
    }
}
