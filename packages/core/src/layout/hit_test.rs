// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Hit testing: the element, caret, and pseudo-element at a point.

use std::panic;

use style::computed_values::pointer_events::T as PointerEvents;
use style::computed_values::visibility::T as Visibility;
use wasm_bindgen::prelude::*;
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::geometry::PhysicalPoint;

use crate::layout::scroll::{flat_tree_parent, is_display_contents, page_scroll, root_element};
use crate::wave_doc::WaveDoc;
use crate::{DomHandle, LayoutMode};

const MAX_ANCESTOR_DEPTH: usize = 10_000;

fn viewport_point(doc: &WaveDoc, x: f32, y: f32) -> PhysicalPoint {
    let scroll = page_scroll(doc);
    PhysicalPoint {
        x: x - scroll.x,
        y: y - scroll.y,
    }
}

/// Whether a document point lies inside the viewport, which CSSOM-View defines
/// as a client-space rectangle. A document point cancels the page scroll first.
fn client_point_in_viewport(doc: &WaveDoc, x: f32, y: f32) -> bool {
    let scroll = page_scroll(doc);
    let viewport = doc.viewport();
    let client_x = x - scroll.x;
    let client_y = y - scroll.y;
    client_x >= 0.0 && client_y >= 0.0 && client_x < viewport.width && client_y < viewport.height
}

fn top_hit_node(doc: &WaveDoc, x: f32, y: f32) -> Option<NodeId> {
    let point = viewport_point(doc, x, y);
    if let Some(hit) = doc.layout.hit_test(point) {
        if hit.node_id.is_some() {
            return hit.node_id;
        }
    }
    doc.layout
        .hit_test_stack(point)
        .into_iter()
        .find_map(|hit| hit.node_id)
}

fn is_slot_element(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|element| &*element.local_name == "slot")
}

fn resolve_element(doc: &Document, mut id: NodeId, flat_tree_text: bool) -> Option<NodeId> {
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let links = doc.links(id)?;
        match links.kind {
            NodeKind::Element => {
                if flat_tree_text && is_slot_element(doc, id) && is_display_contents(doc, id) {
                    id = flat_tree_parent(doc, id)?;
                    continue;
                }
                return Some(id);
            }
            NodeKind::Text | NodeKind::Document => {
                id = if flat_tree_text {
                    flat_tree_parent(doc, id)?
                } else {
                    links.parent?
                };
            }
            NodeKind::ShadowRoot => {
                id = doc.shadow_root_data(id)?.host;
            }
            _ => return None,
        }
    }
    None
}

fn is_hit_test_transparent(doc: &Document, node: NodeId) -> bool {
    doc.primary_styles(node).is_some_and(|styles| {
        *styles.get_pointer_events() == PointerEvents::None
            || *styles.get_visibility() != Visibility::Visible
    })
}

impl DomHandle {
    /// The element at a point in document coordinates. The shim adds the page
    /// scroll first, so a point below the fold is still an ordinary document
    /// point; the viewport bound belongs to
    /// [`DomHandle::element_from_point_in_viewport`].
    pub fn element_from_point(&self, x: f32, y: f32) -> i32 {
        self.element_from_point_impl(x, y, false, false)
    }

    /// Shared body of the `elementFromPoint` entries. `viewport_bound` enables
    /// the CSSOM-View viewport check; `flat_tree_text` resolves a hit text node
    /// via its flat-tree parent rather than its DOM parent.
    fn element_from_point_impl(
        &self,
        x: f32,
        y: f32,
        viewport_bound: bool,
        flat_tree_text: bool,
    ) -> i32 {
        if self.layout_mode.get() == LayoutMode::Off {
            return -1;
        }
        self.ensure_layout();
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return -1,
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let in_viewport = client_point_in_viewport(&doc, x, y);
            if viewport_bound && !in_viewport {
                return -1;
            }
            let fallback = if in_viewport {
                self.canvas_fallback(&doc)
            } else {
                -1
            };
            let Some(node) = top_hit_node(&doc, x, y) else {
                return fallback;
            };
            let Some(element) = resolve_element(&doc.dom, node, flat_tree_text) else {
                return -1;
            };
            self.external_node_id_i32(element)
        }));
        result.unwrap_or(-1)
    }

    /// The root element, the hit target for a point over the canvas exposed by
    /// a page shorter than the viewport (for example below a zero-height body).
    fn canvas_fallback(&self, doc: &WaveDoc) -> i32 {
        root_element(&doc.dom).map_or(-1, |root| self.external_node_id_i32(root))
    }
}

#[wasm_bindgen]
impl DomHandle {
    /// CSSOM-View `elementFromPoint(x, y)`. The shim converts client
    /// coordinates to document coordinates by adding the page scroll, so the
    /// spec's viewport bound is checked in client coordinates and the document
    /// hit test runs on the original point.
    #[wasm_bindgen(js_name = "elementFromPoint")]
    pub fn element_from_point_in_viewport(&self, x: f32, y: f32) -> i32 {
        self.element_from_point_impl(x, y, true, false)
    }

    /// Flat-tree element stack at `(x, y)` for `DocumentOrShadowRoot.elementsFromPoint`.
    #[wasm_bindgen(js_name = "elementsFromPoint")]
    pub fn elements_from_point_in_viewport(&self, x: f32, y: f32) -> Vec<u32> {
        if self.layout_mode.get() == LayoutMode::Off {
            return Vec::new();
        }
        self.ensure_layout();
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return Vec::new(),
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            if !client_point_in_viewport(&doc, x, y) {
                return Vec::new();
            }
            let point = viewport_point(&doc, x, y);
            let mut out = Vec::new();
            for hit in doc.layout.hit_test_stack(point) {
                let Some(node) = hit.node_id else {
                    continue;
                };
                let Some(element) = resolve_element(&doc.dom, node, true) else {
                    continue;
                };
                if is_display_contents(&doc.dom, element)
                    || is_hit_test_transparent(&doc.dom, element)
                {
                    continue;
                }
                let external = self.external_node_id_i32(element);
                if external >= 0 && !out.contains(&(external as u32)) {
                    out.push(external as u32);
                }
            }
            if out.is_empty() {
                let fallback = self.canvas_fallback(&doc);
                if fallback >= 0 {
                    out.push(fallback as u32);
                }
            }
            out
        }));
        result.unwrap_or_default()
    }

    /// Unbounded document-coordinate hit test for CDP pointer dispatch (which
    /// may target offscreen elements outside the current viewport and slotted
    /// text inside shadow trees).
    #[wasm_bindgen(js_name = "elementAtDocumentPoint")]
    pub fn element_at_document_point_js(&self, x: f32, y: f32) -> i32 {
        self.element_from_point_impl(x, y, false, true)
    }

    #[wasm_bindgen(js_name = "caretFromPoint")]
    pub fn caret_from_point(&self, x: f32, y: f32) -> JsValue {
        if self.layout_mode.get() == LayoutMode::Off {
            return JsValue::NULL;
        }
        self.ensure_layout();
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return JsValue::NULL,
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let point = viewport_point(&doc, x, y);
            doc.layout.caret_from_point(&doc.dom, point)
        }));
        match result {
            Ok(Some((node, offset))) => {
                let arr = js_sys::Array::new();
                arr.push(&JsValue::from_f64(f64::from(self.external_node_id(node))));
                arr.push(&JsValue::from_f64(offset as f64));
                arr.into()
            }
            _ => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "pseudoKindAtPoint")]
    pub fn pseudo_kind_at_point(&self, x: f32, y: f32) -> i32 {
        if self.layout_mode.get() == LayoutMode::Off {
            return 0;
        }
        self.ensure_layout();
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return 0,
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let point = viewport_point(&doc, x, y);
            let Some(mut id) = doc.layout.hit_test(point).and_then(|hit| hit.node_id) else {
                return 0;
            };
            for _ in 0..MAX_ANCESTOR_DEPTH {
                let Some(links) = doc.links(id) else {
                    return 0;
                };
                let Some(parent) = links.parent else {
                    return 0;
                };
                if doc.pe_by_index(parent, 1) == Some(id) {
                    return 1;
                }
                if doc.pe_by_index(parent, 0) == Some(id) {
                    return 2;
                }
                match links.kind {
                    NodeKind::Text => id = parent,
                    _ => return 0,
                }
            }
            0
        }));
        result.unwrap_or(0)
    }
}
