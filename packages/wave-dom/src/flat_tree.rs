// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shadow flat-tree slot assignment, traversal, and HTML serialization.

use markup5ever::{local_name, LocalName};
use rustc_hash::FxHashMap;

use crate::element::ElementData;
use crate::{Document, NodeId, NodeKind};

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
    clear_assignments(doc, host, &slots);
    let slot_map = first_slots_by_name(doc, &slots);
    assign_host_children(doc, host, &slot_map);
    mark_slots_clean(doc, shadow_root);
}

/// Reassign every dirty shadow root in the document.
pub fn assign_all_dirty_slots(doc: &mut Document) {
    let count = doc.nodes.len();
    for index in 0..count {
        let Some(node) = u32::try_from(index).ok().and_then(NodeId::from_index) else {
            continue;
        };
        let dirty = doc
            .links(node)
            .is_some_and(|links| links.kind == NodeKind::ShadowRoot)
            && doc
                .shadow_root_data(node)
                .is_some_and(|data| data.slot_assignment_dirty);
        if dirty {
            assign_slots(doc, node);
        }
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

fn clear_assignments(doc: &mut Document, host: NodeId, slots: &[NodeId]) {
    for &slot in slots {
        if let Some(assigned) = doc.slot_assignments.remove(&slot) {
            for node in assigned {
                doc.assigned_slot.remove(&node);
            }
        }
    }
    let mut child = doc.links(host).and_then(|links| links.first_child);
    while let Some(id) = child {
        child = doc.links(id).and_then(|links| links.next_sibling);
        doc.assigned_slot.remove(&id);
    }
}

fn assign_host_children(doc: &mut Document, host: NodeId, slots: &FxHashMap<String, NodeId>) {
    let slot_attr = local_name!("slot");
    let mut child = doc.links(host).and_then(|links| links.first_child);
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
    let Some(payload_idx) = doc.links(shadow_root).map(|links| links.payload_idx) else {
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
        let mut child = doc.links(node).and_then(|links| links.first_child);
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
    let mut child = doc.links(node).and_then(|links| links.first_child);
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
    next: Option<NodeId>,
}

/// Return an iterator over `node`'s light-DOM children.
pub fn light_children(doc: &Document, node: NodeId) -> LightChildren<'_> {
    LightChildren {
        doc,
        next: doc.links(node).and_then(|links| links.first_child),
    }
}

impl Iterator for LightChildren<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        let current = self.next?;
        self.next = self.doc.links(current).and_then(|links| links.next_sibling);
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
    let mut out = String::new();
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        let Some(links) = doc.links(current) else {
            continue;
        };
        match links.kind {
            NodeKind::Text => {
                if let Some(text) = doc.text(current) {
                    out.push_str(text);
                }
            }
            NodeKind::Element | NodeKind::ShadowRoot | NodeKind::Document => {
                push_light_children_reversed(doc, current, &mut stack);
            }
            _ => {}
        }
    }
    out
}

enum SerializeStep {
    Open(NodeId),
    Close(NodeId),
}

/// Serialize `node` and its descendants as HTML.
pub fn serialize_outer_html(doc: &Document, node: NodeId) -> String {
    let mut out = String::new();
    if doc.links(node).is_some() {
        let mut stack = vec![SerializeStep::Open(node)];
        write_serialized(doc, &mut stack, &mut out);
    }
    out
}

/// Serialize `node`'s children as HTML.
pub fn serialize_inner_html(doc: &Document, node: NodeId) -> String {
    let mut out = String::new();
    let mut stack = Vec::new();
    push_serialize_children_reversed(doc, node, &mut stack);
    write_serialized(doc, &mut stack, &mut out);
    out
}

fn write_serialized(doc: &Document, stack: &mut Vec<SerializeStep>, out: &mut String) {
    while let Some(step) = stack.pop() {
        match step {
            SerializeStep::Open(node) => write_node_open(doc, node, stack, out),
            SerializeStep::Close(node) => write_node_close(doc, node, out),
        }
    }
}

fn write_node_open(doc: &Document, node: NodeId, stack: &mut Vec<SerializeStep>, out: &mut String) {
    let Some(links) = doc.links(node) else {
        return;
    };
    match links.kind {
        NodeKind::Element => write_element_open(doc, node, stack, out),
        NodeKind::Text => {
            if let Some(text) = doc.text(node) {
                push_escaped::<false>(out, text);
            }
        }
        NodeKind::Comment => {
            if let Some(text) = doc.text(node) {
                out.push_str("<!--");
                out.push_str(text);
                out.push_str("-->");
            }
        }
        NodeKind::Document | NodeKind::ShadowRoot => {
            push_serialize_children_reversed(doc, node, stack);
        }
        NodeKind::DocumentType => {}
    }
}

fn write_element_open(
    doc: &Document,
    node: NodeId,
    stack: &mut Vec<SerializeStep>,
    out: &mut String,
) {
    let Some(el) = doc.element(node) else {
        return;
    };
    out.push('<');
    out.push_str(&el.local_name);
    let pool = doc.attr_pool();
    for (rel, attr) in el.attrs(pool).iter().enumerate() {
        out.push(' ');
        let slot = el.attr_start + rel as u32;
        let prefix = pool
            .prefix(slot)
            .map(|p| p.as_ref())
            .filter(|p: &&str| !p.is_empty());
        if let Some(prefix) = prefix {
            out.push_str(prefix);
            out.push(':');
        }
        out.push_str(&attr.local);
        out.push_str("=\"");
        push_escaped::<true>(out, doc.strings().get(attr.value));
        out.push('"');
    }
    out.push('>');
    if is_void_element(el) {
        return;
    }
    stack.push(SerializeStep::Close(node));
    push_serialize_children_reversed(doc, node, stack);
}

fn write_node_close(doc: &Document, node: NodeId, out: &mut String) {
    let Some(el) = doc.element(node) else {
        return;
    };
    out.push_str("</");
    out.push_str(&el.local_name);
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

fn push_escaped<const ESCAPE_QUOTES: bool>(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut start = 0;
    for (index, &byte) in bytes.iter().enumerate() {
        let entity = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' if ESCAPE_QUOTES => "&quot;",
            _ => continue,
        };
        out.push_str(&text[start..index]);
        out.push_str(entity);
        start = index + 1;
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
}
