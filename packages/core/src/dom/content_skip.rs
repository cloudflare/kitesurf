// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Query for nodes inside contents that an ancestor skips rendering.

use ::style::values::computed::ContentVisibility;
use html5ever::local_name;
use wasm_bindgen::prelude::*;
use wave_dom::flat_tree::{flat_parent, light_children};
use wave_dom::{Document, NodeId};

use crate::DomHandle;

const MAX_ANCESTOR_HOPS: u32 = 4096;

/// Whether `node` lies inside contents that one of its flat-tree ancestors skips. Walks from the
/// document down should ask `is_skipped_by_parent` instead, which looks at one level only.
pub(crate) fn is_content_skipped(doc: &Document, node: NodeId) -> bool {
    let mut child = node;
    for _ in 0..MAX_ANCESTOR_HOPS {
        if is_skipped_by_parent(doc, child) {
            return true;
        }
        let Some(parent) = flat_parent(doc, child) else {
            return false;
        };
        child = parent;
    }
    false
}

/// Whether the flat-tree parent of `node` skips it.
pub(crate) fn is_skipped_by_parent(doc: &Document, node: NodeId) -> bool {
    flat_parent(doc, node).is_some_and(|parent| {
        skips_own_contents(doc, parent)
            || (is_closed_details(doc, parent) && !is_first_summary_child(doc, parent, node))
    })
}

/// Whether `node` or a flat-tree ancestor is an `auto` element whose contents are skipped now.
pub(crate) fn is_auto_content_skipped(
    doc: &Document,
    node: NodeId,
    layout: &wave_layout::LayoutEngine,
) -> bool {
    let mut current = Some(node);
    for _ in 0..MAX_ANCESTOR_HOPS {
        let Some(id) = current else {
            return false;
        };
        if layout.is_auto_skipped(id) {
            return true;
        }
        current = flat_parent(doc, id);
    }
    false
}

/// Whether `node`'s own computed style skips its contents.
pub(crate) fn skips_own_contents(doc: &Document, node: NodeId) -> bool {
    doc.primary_styles(node)
        .is_some_and(|styles| *styles.get_content_visibility() == ContentVisibility::Hidden)
}

fn is_closed_details(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| el.ns.is_html() && el.local_name == local_name!("details"))
        && doc.attr(node, &local_name!("open")).is_none()
}

fn is_first_summary_child(doc: &Document, parent: NodeId, child: NodeId) -> bool {
    let is_summary = |node: NodeId| {
        doc.element(node)
            .is_some_and(|el| el.ns.is_html() && el.local_name == local_name!("summary"))
    };
    is_summary(child) && light_children(doc, parent).find(|&node| is_summary(node)) == Some(child)
}

#[wasm_bindgen]
impl DomHandle {
    /// Whether `node_id` lies inside contents that an ancestor skips rendering.
    #[wasm_bindgen(js_name = "isContentSkipped")]
    pub fn is_content_skipped_query(&self, node_id: u32) -> bool {
        let Some(internal) = self.resolve_node_id(node_id) else {
            return false;
        };
        self.ensure_style();
        let Ok(doc) = self.doc.try_borrow() else {
            return false;
        };
        is_content_skipped(&doc, internal)
    }
}
