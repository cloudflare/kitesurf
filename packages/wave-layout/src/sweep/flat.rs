// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The flat tree for the sweep: children follow shadow roots and slot assignment, and a `details`
//! element shows its summary first and hides the rest while it is closed.

use markup5ever::{local_name, LocalName};
use wave_dom::element::ElementData;
use wave_dom::flat_tree::{containing_shadow_root, flat_parent, for_each_flat_child};
use wave_dom::{Document, NodeId, NodeKind};

use super::styles::Styles;
use crate::box_builder::is_closed_details;
use crate::style_extract::DisplayMode;

/// Whether the children of `el` need the flat tree: a `details`, a slot or a shadow host.
#[inline]
pub(super) fn needs_flat(el: &ElementData) -> bool {
    el.shadow_root().is_some()
        || (el.ns.is_html()
            && (el.local_name == local_name!("details") || el.local_name == local_name!("slot")))
}

/// The first child of `node` in the flat tree.
#[inline]
pub(super) fn first_child(doc: &Document, node: NodeId, flat: bool) -> Option<NodeId> {
    if flat || doc.has_shadow_roots() {
        return flat_first_child(doc, node);
    }
    doc.links(node)?.first_child()
}

/// The node after `node` and all that is in it, inside of `container`.
#[inline]
pub(super) fn after(doc: &Document, container: NodeId, node: NodeId, flat: bool) -> Option<NodeId> {
    if !flat && !doc.has_shadow_roots() {
        return after_plain(doc, container, node);
    }
    after_flat(doc, container, node)
}

/// The node after `node` or the nearest ancestor with a sibling, without shadow roots.
#[inline]
fn after_plain(doc: &Document, container: NodeId, node: NodeId) -> Option<NodeId> {
    let mut links = doc.links(node)?;
    loop {
        if links.next_sibling.is_some() {
            return links.next_sibling;
        }
        // Children of an element without a box are on one level with its siblings.
        let parent = links.parent.filter(|&parent| parent != container)?;
        links = doc.links(parent)?;
    }
}

/// The node after `node` in the flat tree, following shadow roots and slots.
#[inline(never)]
fn after_flat(doc: &Document, container: NodeId, node: NodeId) -> Option<NodeId> {
    let mut current = node;
    loop {
        let parent = flat_parent(doc, current)?;
        if parent == container {
            return flat_next_sibling(doc, container, current);
        }
        if let Some(next) = flat_next_sibling(doc, parent, current) {
            return Some(next);
        }
        current = parent;
    }
}

/// Whether `node` is an HTML element named `name`. The atom compare does not read the
/// name as a string, so a common element costs only a pointer compare.
#[inline]
fn is_html(doc: &Document, node: NodeId, name: LocalName) -> bool {
    doc.element(node)
        .is_some_and(|el| el.ns.is_html() && el.local_name == name)
}

/// Whether `node` is an HTML `details` element.
#[inline]
pub(super) fn is_details(doc: &Document, node: NodeId) -> bool {
    is_html(doc, node, local_name!("details"))
}

/// The summary that a `details` element shows first, as the box builder finds it.
#[inline]
pub(super) fn summary(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut child = doc.links(node)?.first_child();
    while let Some(id) = child {
        if is_html(doc, id, local_name!("summary")) {
            return Some(id);
        }
        child = doc.links(id)?.next_sibling;
    }
    None
}

/// A `details` element without a summary: the old engine makes a summary line of its own.
#[inline]
pub(super) fn is_details_island(doc: &Document, node: NodeId) -> bool {
    is_details(doc, node) && summary(doc, node).is_none()
}

/// A `details` element that hides its content.
#[inline]
pub(super) fn is_closed(doc: &Document, node: NodeId) -> bool {
    is_details(doc, node) && is_closed_details(doc, node)
}

/// Whether a closed `details` has content besides its summary that makes a box. The box builder
/// puts it in an anonymous block that establishes a formatting context, which keeps the margin
/// above it inside the element.
pub(super) fn has_hidden_box(doc: &Document, styles: &mut Styles<'_>, details: NodeId) -> bool {
    let summary = summary(doc, details);
    let mut child = doc.links(details).and_then(|links| links.first_child());
    while let Some(id) = child {
        if Some(id) != summary && makes_box(doc, styles, id) {
            return true;
        }
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    false
}

fn makes_box(doc: &Document, styles: &mut Styles<'_>, node: NodeId) -> bool {
    let Some(links) = doc.links(node) else {
        return false;
    };
    match links.kind {
        NodeKind::Text => doc.text(node).is_some_and(|text| !text.is_empty()),
        NodeKind::Element => {
            let display = doc
                .element(node)
                .and_then(|el| styles.of(el))
                .map(|id| styles.get(id).style.display);
            match display {
                Some(DisplayMode::None) => false,
                Some(DisplayMode::Contents) => {
                    let mut child = links.first_child();
                    while let Some(id) = child {
                        if makes_box(doc, styles, id) {
                            return true;
                        }
                        child = doc.links(id).and_then(|links| links.next_sibling);
                    }
                    false
                }
                Some(_) | None => true,
            }
        }
        _ => false,
    }
}

#[inline(never)]
fn flat_first_child(doc: &Document, node: NodeId) -> Option<NodeId> {
    if is_details(doc, node) {
        return summary(doc, node).or_else(|| doc.links(node)?.first_child());
    }
    if let Some(shadow) = doc.element(node).and_then(|el| el.shadow_root()) {
        return doc.links(shadow)?.first_child();
    }
    if is_html(doc, node, local_name!("slot")) {
        let mut first = None;
        for_each_flat_child(doc, node, |child| first = first.or(Some(child)));
        return first;
    }
    doc.links(node)?.first_child()
}

#[inline(never)]
fn flat_next_sibling(doc: &Document, parent: NodeId, node: NodeId) -> Option<NodeId> {
    if is_details(doc, parent) {
        return details_next(doc, parent, node);
    }
    if doc.has_shadow_roots()
        && is_html(doc, parent, local_name!("slot"))
        && containing_shadow_root(doc, parent).is_some()
    {
        let mut found = false;
        let mut next = None;
        for_each_flat_child(doc, parent, |child| {
            if found {
                next = next.or(Some(child));
            }
            found |= child == node;
        });
        if found {
            return next;
        }
    }
    doc.links(node)?.next_sibling
}

/// The child of a `details` element after `node`: the summary comes first and a closed one shows
/// nothing else.
#[inline(never)]
fn details_next(doc: &Document, parent: NodeId, node: NodeId) -> Option<NodeId> {
    if is_closed_details(doc, parent) {
        return None;
    }
    let first = doc.links(parent)?.first_child();
    if is_html(doc, node, local_name!("summary")) {
        return if first.is_some_and(|id| is_html(doc, id, local_name!("summary"))) {
            doc.links(node)?.next_sibling
        } else {
            first
        };
    }
    let mut next = doc.links(node)?.next_sibling;
    if next.is_some_and(|id| is_html(doc, id, local_name!("summary"))) {
        next = doc.links(next?)?.next_sibling;
    }
    next
}
