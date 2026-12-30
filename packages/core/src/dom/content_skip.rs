// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Query for nodes inside contents that an ancestor skips rendering.

use html5ever::local_name;
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wasm_bindgen::prelude::*;
use wave_dom::flat_tree::{flat_parent, light_children};
use wave_dom::{Document, NodeId};

use crate::DomHandle;

/// Whether `node` lies inside contents that one of its flat-tree ancestors skips. Walks from the
/// document down should ask `is_skipped_by_parent` instead, which looks at one level only.
pub(crate) fn is_content_skipped(doc: &Document, node: NodeId) -> bool {
    let mut child = node;
    loop {
        if is_skipped_by_parent(doc, child) {
            return true;
        }
        let Some(parent) = flat_parent(doc, child) else {
            return false;
        };
        child = parent;
    }
}

/// Whether the flat-tree parent of `node` skips it.
pub(crate) fn is_skipped_by_parent(doc: &Document, node: NodeId) -> bool {
    flat_parent(doc, node).is_some_and(|parent| {
        has_no_box(doc, parent)
            || skips_own_contents(doc, parent)
            || (is_closed_details(doc, parent) && !is_first_summary_child(doc, parent, node))
    })
}

/// Whether `node` is a `<noscript>` that gets no box while scripts run.
pub(crate) fn has_no_box(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| wave_layout::box_builder::hides_no_box(doc, el))
}

/// Whether `node` or a flat-tree ancestor is an `auto` element whose contents are skipped now.
pub(crate) fn is_auto_content_skipped(
    doc: &Document,
    node: NodeId,
    layout: &wave_layout::LayoutEngine,
) -> bool {
    let mut current = Some(node);
    while let Some(id) = current {
        if layout.is_auto_skipped(id) {
            return true;
        }
        current = flat_parent(doc, id);
    }
    false
}

/// Whether `node`'s own computed style skips its contents.
pub(crate) fn skips_own_contents(doc: &Document, node: NodeId) -> bool {
    let Some(style) = doc.style_id(node) else {
        return false;
    };
    let styles = doc.styles();
    let ext = styles.pool.get(style).ext;
    matches!(
        styles.pool.ext_value(ext, PropertyId::ContentVisibility),
        Some(ExtValue::Keyword("hidden"))
    )
}

fn is_closed_details(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| el.ns().is_html() && *doc.tag_name(el) == local_name!("details"))
        && doc.attr(node, &local_name!("open")).is_none()
}

fn is_first_summary_child(doc: &Document, parent: NodeId, child: NodeId) -> bool {
    let is_summary = |node: NodeId| {
        doc.element(node)
            .is_some_and(|el| el.ns().is_html() && *doc.tag_name(el) == local_name!("summary"))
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
        let Some(doc) = self.borrow_doc() else {
            return false;
        };
        is_content_skipped(&doc, internal)
    }
}
