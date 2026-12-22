// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shadow roots and slot assignment.

use std::cell::RefCell;
use std::collections::HashSet;

use wasm_bindgen::prelude::*;
use wave_dom::{NodeId, ShadowRootMode};

use crate::DomHandle;

// Shadow roots the Wave parser attached from declarative templates. The DOM shim owns the
// declarative registry and must claim each one through attachShadow before pages see it.
thread_local! {
    static PENDING_DECLARATIVE_ROOTS: RefCell<HashSet<NodeId>> = RefCell::new(HashSet::new());
}

pub(crate) fn set_pending_declarative_roots(roots: Vec<NodeId>) {
    PENDING_DECLARATIVE_ROOTS.with(|pending| {
        let mut pending = pending.borrow_mut();
        pending.clear();
        pending.extend(roots);
    });
}

fn is_pending_declarative(root: NodeId) -> bool {
    PENDING_DECLARATIVE_ROOTS.with(|pending| pending.borrow().contains(&root))
}

fn claim_pending_declarative(root: NodeId) -> bool {
    PENDING_DECLARATIVE_ROOTS.with(|pending| pending.borrow_mut().remove(&root))
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "attachShadow")]
    pub fn attach_shadow(&self, host_id: u32, mode: &str) -> i32 {
        let mode = match mode {
            "open" => ShadowRootMode::Open,
            "closed" => ShadowRootMode::Closed,
            _ => return -1,
        };
        let Some(host_id) = self.resolve_node_id(host_id) else {
            return -1;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        if doc.element(host_id).is_none() {
            return -1;
        }
        if let Some(existing) = doc.attached_shadow_root_id(host_id) {
            if is_pending_declarative(existing) {
                let same_mode = doc
                    .shadow_root_data(existing)
                    .is_some_and(|data| data.mode == mode);
                if !same_mode || !claim_pending_declarative(existing) {
                    return -1;
                }
            }
            return self.external_node_id_i32(existing);
        }
        let Some(id) = doc.attach_shadow(host_id, mode) else {
            return -1;
        };
        drop(doc);
        self.layout_dirty.set(true);
        self.external_node_id_i32(id)
    }

    #[wasm_bindgen(js_name = "shadowRootId")]
    pub fn shadow_root_id(&self, host_id: u32) -> i32 {
        let Some(host_id) = self.resolve_node_id(host_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        doc.attached_shadow_root_id(host_id)
            .filter(|&id| !is_pending_declarative(id))
            .map(|id| self.external_node_id_i32(id))
            .unwrap_or(-1)
    }

    /// The shadow roots attached in `node_id`'s subtree, including inside those roots and inside
    /// materialized template contents, the tree getHTML serializes, so that getHTML can pick its
    /// serializable roots without scanning every root ever attached.
    #[wasm_bindgen(js_name = "shadowRootsIn")]
    pub fn shadow_roots_in(&self, node_id: u32) -> Vec<u32> {
        let Some(start) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        let templates = self.template_contents.borrow();
        let mut roots = Vec::new();
        let mut stack = vec![start];
        while let Some(id) = stack.pop() {
            if doc.links(id).is_none() {
                continue;
            }
            if let Some(root) = doc.attached_shadow_root_id(id) {
                roots.push(root);
                stack.push(root);
            }
            let contents = templates
                .get(&id)
                .copied()
                .filter(|&contents| doc.links(contents).is_some())
                .or_else(|| {
                    doc.template_contents(id)
                        .filter(|&contents| doc.links(contents).is_some())
                });
            stack.extend(doc.children(contents.unwrap_or(id)));
        }
        drop(templates);
        drop(doc);
        roots
            .into_iter()
            .map(|root| self.external_node_id(root))
            .collect()
    }

    #[wasm_bindgen(js_name = "assignedNodesOf")]
    pub fn assigned_nodes_of(&self, slot_id: u32) -> Vec<u32> {
        let Some(slot_id) = self.resolve_node_id(slot_id) else {
            return Vec::new();
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        doc.flush_slot_assignments();
        doc.assigned_nodes(slot_id)
            .map(|v| {
                v.iter()
                    .copied()
                    .map(|id| self.external_node_id(id))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "assignedSlotOf")]
    pub fn assigned_slot_of(&self, node_id: u32) -> i32 {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        doc.flush_slot_assignments();
        doc.assigned_slot(node_id)
            .map(|id| self.external_node_id_i32(id))
            .unwrap_or(-1)
    }

    #[wasm_bindgen(js_name = "containingShadowRootId")]
    pub fn containing_shadow_root_id(&self, node_id: u32) -> i32 {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        doc.containing_shadow_root_id(node_id)
            .map(|id| self.external_node_id_i32(id))
            .unwrap_or(-1)
    }

    /// The shadow root whose slots a change to `node_id`'s children can fill: the node itself, the
    /// root it hosts, or the root it is in. A page without shadow trees gets its -1 at once.
    #[wasm_bindgen(js_name = "affectedShadowRootId")]
    pub fn affected_shadow_root_id(&self, node_id: u32) -> i32 {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        if !doc.has_shadow_roots() {
            return -1;
        }
        let is_root = doc.shadow_root_data(node_id).is_some();
        let root = is_root
            .then_some(node_id)
            .or_else(|| {
                doc.attached_shadow_root_id(node_id)
                    .filter(|&id| !is_pending_declarative(id))
            })
            .or_else(|| doc.containing_shadow_root_id(node_id));
        drop(doc);
        root.map_or(-1, |id| self.external_node_id_i32(id))
    }

    #[wasm_bindgen(js_name = "detachedRoots")]
    pub fn detached_roots(&self, node_ids: Vec<u32>) -> Vec<i32> {
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return vec![-1; node_ids.len()],
        };
        let root = doc.root();
        let mut out = Vec::with_capacity(node_ids.len());
        for external in node_ids {
            let Some(mut cur) = self.resolve_node_id(external) else {
                out.push(-2);
                continue;
            };
            if doc.links(cur).is_none() {
                out.push(-2);
                continue;
            }
            for _ in 0..100_000 {
                let Some(links) = doc.links(cur).copied() else {
                    break;
                };
                if let Some(p) = links.parent {
                    cur = p;
                } else if let Some(d) = doc.shadow_root_data(cur) {
                    cur = d.host;
                } else {
                    break;
                }
            }
            out.push(if cur == root {
                -1
            } else {
                self.external_node_id_i32(cur)
            });
        }
        drop(doc);
        out
    }

    #[wasm_bindgen(js_name = "shadowHostId")]
    pub fn shadow_host_id(&self, node_id: u32) -> i32 {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        doc.shadow_root_data(node_id)
            .map(|d| self.external_node_id_i32(d.host))
            .unwrap_or(-1)
    }
}
