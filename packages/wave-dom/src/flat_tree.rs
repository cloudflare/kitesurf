// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shadow flat-tree slot assignment and traversal.

use markup5ever::{local_name, LocalName};
use rustc_hash::FxHashMap;

use crate::stylo_bridge::WaveNode;
use crate::{Damage, Document, NodeId, NodeKind, TreeLinks};
#[cfg(test)]
use crate::serialize::{serialize_inner_html, serialize_outer_html, VOID_ELEMENTS};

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
    if !std::mem::take(&mut doc.slots_dirty) {
        return;
    }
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
    doc.push_children_reversed(shadow_root, &mut stack);
    while let Some(node) = stack.pop() {
        if is_slot_element(doc, node) {
            slots.push(node);
        }
        doc.push_children_reversed(node, &mut stack);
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
        doc.slotted_handles.remove(slot);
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
            drop_unslotted_styles(doc, id);
            continue;
        };
        doc.slot_assignments.entry(slot).or_default().push(id);
        doc.slotted_handles
            .entry(slot)
            .or_default()
            .push(WaveNode::new(id));
        doc.assigned_slot.insert(id, slot);
    }
}

/// Without a slot, `root` is not in the flat tree. It has no style there, and no pass renews one.
fn drop_unslotted_styles(doc: &Document, root: NodeId) {
    let has_stylo = doc
        .stylo_data(root)
        .is_some_and(|data| data.borrow().has_styles());
    if doc.style_id(root).is_none() && !has_stylo {
        return;
    }
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let Some(data) = doc.stylo_data(node) {
            *data.borrow_mut() = style::data::ElementData::default();
        }
        doc.styles.borrow_mut().release_node(node);
        stack.extend(doc.element(node).and_then(|element| element.shadow_root()));
        doc.push_children(node, &mut stack);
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
        .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "slot")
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

#[cfg(test)]
mod tests;
