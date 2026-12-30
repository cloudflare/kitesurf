// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element lookup for computed styles shared by Stylo and Sand style extraction.

use sand::computed::{DisplayMode, StyleId, StylePool};
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};

/// The element whose computed style `node` takes: itself, or a text node's flat-tree parent.
/// Slotted text inherits from its slot, not from the light-tree parent it is written in.
pub fn resolve_element_node(doc: &Document, node: NodeId) -> Option<NodeId> {
    nearest_styled_element(doc, node, |_, _| true)
}

/// The nearest element around `node` that has a box, for values that are not inherited. A slot
/// is `display: contents`, so the text in it sits directly in the box around the slot.
pub fn resolve_box_element(doc: &Document, node: NodeId) -> Option<NodeId> {
    nearest_styled_element(doc, node, |pool, style| {
        pool.get(style).display != DisplayMode::Contents
    })
}

fn nearest_styled_element(
    doc: &Document,
    node: NodeId,
    accept: impl Fn(&StylePool, StyleId) -> bool,
) -> Option<NodeId> {
    let styles = doc.styles();
    let mut current = Some(node);
    while let Some(id) = current {
        if doc
            .style_id(id)
            .is_some_and(|style| accept(&styles.pool, style))
        {
            return Some(id);
        }
        current = flat_parent(doc, id);
    }
    None
}
