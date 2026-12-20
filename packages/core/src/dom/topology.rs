// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Paged linear-memory DOM topology table for zero-copy JS tree reads.

use blitz_dom::node::ElementData;
use blitz_dom::{local_name, ns, BaseDocument, Node, NodeData};
use blitz_traits::NodeId;
use wasm_bindgen::prelude::*;

use crate::{DomHandle, NodeHandleMap};

/// Eight `u32` words per external node slot (32 bytes, power of two).
pub(crate) const TOPO_STRIDE: usize = 8;
/// External IDs are grouped into 256-slot pages (8 KiB each) so churn does not pin dead pages.
pub(crate) const TOPO_PAGE_SHIFT: usize = 8;
pub(crate) const TOPO_PAGE_SLOTS: usize = 1 << TOPO_PAGE_SHIFT;
const TOPO_PAGE_MASK: usize = TOPO_PAGE_SLOTS - 1;
pub(crate) const TOPO_PAGE_WORDS: usize = TOPO_PAGE_SLOTS * TOPO_STRIDE;

/// Sentinel meaning no parent, no child, no sibling, or an unmapped directory page.
pub(crate) const TOPO_NONE: u32 = u32::MAX;
/// Sentinel meaning the linked node exists in Blitz without an external handle yet.
pub(crate) const TOPO_UNMINTED: u32 = u32::MAX - 1;

pub(crate) const OFF_PARENT: usize = 0;
pub(crate) const OFF_CHILD_COUNT: usize = 1;
pub(crate) const OFF_FIRST_CHILD: usize = 2;
pub(crate) const OFF_LAST_CHILD: usize = 3;
pub(crate) const OFF_PREV_SIBLING: usize = 4;
pub(crate) const OFF_NEXT_SIBLING: usize = 5;
pub(crate) const OFF_FLAGS: usize = 6;
pub(crate) const OFF_CHILD_ELEM_COUNT: usize = 7;

// Low four bits store DOM nodeType (0 = dead/absent slot); upper bits store fast-path flags.
pub(crate) const FLAG_NODE_TYPE_MASK: u32 = 0x0F;
pub(crate) const FLAG_HAS_ID: u32 = 1 << 4;
pub(crate) const FLAG_HAS_ATTRS: u32 = 1 << 5;
pub(crate) const FLAG_HAS_SHADOW: u32 = 1 << 6;
pub(crate) const FLAG_IS_RESOURCE: u32 = 1 << 7;
pub(crate) const FLAG_IS_TEMPLATE: u32 = 1 << 8;
/// At least one direct child lacks an external handle; subtree walks must fall back to wasm.
pub(crate) const FLAG_CHILDREN_UNMINTED: u32 = 1 << 9;

const NODE_TYPE_ELEMENT: u32 = 1;
const NODE_TYPE_TEXT: u32 = 3;
const NODE_TYPE_COMMENT: u32 = 8;
const NODE_TYPE_DOCUMENT: u32 = 9;
const NODE_TYPE_SHADOW_ROOT: u32 = 11;

// Fixed-address header words: [epoch, shadow_root_count, dir_len, data_words].
// epoch == 0 means dirty (needs `ks_topology_view` rebuild); >= 1 means synced.
// shadow_root_count is monotonic so detached shadow trees are never skipped by fast paths.
pub(crate) const HDR_EPOCH: usize = 0;
pub(crate) const HDR_SHADOW_COUNT: usize = 1;
pub(crate) const HDR_DIR_LEN: usize = 2;
pub(crate) const HDR_DATA_WORDS: usize = 3;

const DEAD_SLOT: [u32; TOPO_STRIDE] = [
    TOPO_NONE, 0, TOPO_NONE, TOPO_NONE, TOPO_NONE, TOPO_NONE, 0, 0,
];

fn is_dom_element(node: &Node) -> bool {
    matches!(
        node.data,
        NodeData::Element(_) | NodeData::AnonymousBlock(_)
    )
}

fn has_unprefixed_id(data: &ElementData) -> bool {
    data.attrs
        .iter()
        .any(|a| a.prefix().is_none() && a.name.local == local_name!("id") && !a.value.is_empty())
}

fn node_flags(node: &Node) -> u32 {
    match &node.data {
        NodeData::Document(_) => NODE_TYPE_DOCUMENT,
        NodeData::ShadowRoot(_) => NODE_TYPE_SHADOW_ROOT,
        NodeData::Comment { .. } => NODE_TYPE_COMMENT,
        NodeData::Text(_) => NODE_TYPE_TEXT,
        NodeData::Element(data) | NodeData::AnonymousBlock(data) => {
            let mut flags = NODE_TYPE_ELEMENT;
            if has_unprefixed_id(data) {
                flags |= FLAG_HAS_ID;
            }
            if !data.attrs.is_empty() {
                flags |= FLAG_HAS_ATTRS;
            }
            if node.attached_shadow_root_id().is_some() {
                flags |= FLAG_HAS_SHADOW;
            }
            if *data.namespace() == ns!(html) {
                let local = &*data.name.local;
                if matches!(local, "iframe" | "script" | "link" | "track") {
                    flags |= FLAG_IS_RESOURCE;
                } else if local == "template" {
                    flags |= FLAG_IS_TEMPLATE;
                }
            }
            flags
        }
    }
}

fn is_select_node(node: &Node) -> bool {
    node.data.is_element_with_tag_name(&local_name!("select"))
}

fn subtree_contains_select(doc: &BaseDocument, root: NodeId) -> bool {
    let Some(node) = doc.get_node(root) else {
        return false;
    };
    if is_select_node(node) {
        return true;
    }
    if node.children().is_empty() {
        return false;
    }
    let mut stack: Vec<NodeId> = node.children().iter().collect();
    while let Some(id) = stack.pop() {
        let Some(cur) = doc.get_node(id) else {
            continue;
        };
        if is_select_node(cur) {
            return true;
        }
        for cid in cur.children().iter() {
            stack.push(cid);
        }
    }
    false
}

/// Minimum table size (in words) before incremental drops trigger compaction (64 KiB).
const COMPACT_MIN_WORDS: usize = 8 * TOPO_PAGE_WORDS;

/// Paged mirror of tree links and hot metadata indexed by `(external >> 8, external & 255)`.
/// Built lazily on the first JS view request without minting handles, then updated in place.
pub(crate) struct TopologyTable {
    /// Fixed-address header exposed via `ks_topology_header`; never reallocated.
    header: Box<[u32; 4]>,
    /// Page directory mapping `external >> TOPO_PAGE_SHIFT` to a word offset in `data`.
    dir: Vec<u32>,
    /// Dense concatenated 256-slot pages holding only pages with live entries.
    data: Vec<u32>,
    /// Directory indices currently mapped in `dir`, cleared in O(active_pages) on rebuild.
    active_pages: Vec<u32>,
    /// Last non-zero epoch published in `header[HDR_EPOCH]`.
    next_epoch: u32,
    /// Populated slots currently in `data`; compaction runs when mapped slots exceed 2x live.
    live_slots: u32,
    /// Monotonic hint that a `<select>` exists, so re-inserts dirty flush-time label syncs.
    has_select: bool,
    /// Set before the first build and on bulk mutations until the next `rebuild_from_doc`.
    dirty: bool,
}

impl TopologyTable {
    pub(crate) fn new() -> Self {
        Self {
            header: Box::new([0, 0, 0, 0]),
            dir: Vec::new(),
            data: Vec::new(),
            active_pages: Vec::new(),
            next_epoch: 0,
            live_slots: 0,
            has_select: false,
            dirty: true,
        }
    }

    #[inline]
    pub(crate) fn on_attach_shadow(&mut self) {
        self.header[HDR_SHADOW_COUNT] = self.header[HDR_SHADOW_COUNT].saturating_add(1);
        self.mark_dirty();
    }

    #[inline]
    pub(crate) fn is_dirty(&self) -> bool {
        self.dirty
    }

    #[inline]
    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
        self.header[HDR_EPOCH] = 0;
    }

    #[inline]
    pub(crate) fn header_slice(&self) -> &[u32] {
        &self.header[..]
    }

    #[inline]
    pub(crate) fn dir_slice(&self) -> &[u32] {
        &self.dir
    }

    #[inline]
    pub(crate) fn data_slice(&self) -> &[u32] {
        &self.data
    }

    fn bump_epoch(&mut self) {
        self.next_epoch = self.next_epoch.wrapping_add(1);
        if self.next_epoch == 0 {
            self.next_epoch = 1;
        }
        self.header[HDR_EPOCH] = self.next_epoch;
    }

    #[inline]
    fn slot_base(&self, external: u32) -> Option<usize> {
        let page_idx = (external as usize) >> TOPO_PAGE_SHIFT;
        let page_base = *self.dir.get(page_idx)?;
        if page_base == TOPO_NONE {
            return None;
        }
        let base = page_base as usize + ((external as usize) & TOPO_PAGE_MASK) * TOPO_STRIDE;
        (base + TOPO_STRIDE <= self.data.len()).then_some(base)
    }

    #[inline]
    fn populated_base(&self, external: u32) -> Option<usize> {
        let base = self.slot_base(external)?;
        ((self.data[base + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) != 0).then_some(base)
    }

    /// Ensures the page for `external` is mapped in `dir` and `data`, returning its slot base.
    fn ensure_page(&mut self, external: u32, bump_on_alloc: bool) -> usize {
        let page_idx = (external as usize) >> TOPO_PAGE_SHIFT;
        let mut grew = false;
        if page_idx >= self.dir.len() {
            let need = page_idx + 1;
            let next_len = self.dir.len().saturating_mul(2).max(need).max(8);
            self.dir.resize(next_len, TOPO_NONE);
            self.header[HDR_DIR_LEN] = self.dir.len() as u32;
            grew = true;
        }
        if self.dir[page_idx] == TOPO_NONE {
            let page_base = self.data.len();
            self.data.reserve(TOPO_PAGE_WORDS);
            for _ in 0..TOPO_PAGE_SLOTS {
                self.data.extend_from_slice(&DEAD_SLOT);
            }
            self.dir[page_idx] = page_base as u32;
            self.active_pages.push(page_idx as u32);
            self.header[HDR_DATA_WORDS] = self.data.len() as u32;
            grew = true;
        }
        if grew && bump_on_alloc {
            self.bump_epoch();
        }
        self.dir[page_idx] as usize + ((external as usize) & TOPO_PAGE_MASK) * TOPO_STRIDE
    }

    pub(crate) fn rebuild_from_doc(&mut self, doc: &BaseDocument, handles: &NodeHandleMap) {
        for page_idx in self.active_pages.drain(..) {
            if let Some(slot) = self.dir.get_mut(page_idx as usize) {
                *slot = TOPO_NONE;
            }
        }
        self.data.clear();
        self.live_slots = 0;

        // Walk the connected document tree (plus attached shadow roots) without minting new
        // handles, so untouched innerHTML / textContent nodes never bloat the handle map.
        let mut live_nodes: Vec<(NodeId, u32)> = Vec::new();
        if let Some(root_id) = handles.resolve(0) {
            let mut stack: Vec<NodeId> = vec![root_id];
            while let Some(id) = stack.pop() {
                let Some(node) = doc.get_node(id) else {
                    continue;
                };
                if is_select_node(node) {
                    self.has_select = true;
                }
                if let Some(ext) = handles.existing_external(id) {
                    live_nodes.push((id, ext));
                }
                if let Some(sr) = node.attached_shadow_root_id() {
                    stack.push(sr);
                }
                for cid in node.children().iter().rev() {
                    stack.push(cid);
                }
            }
        }

        // Pass 1: allocate pages only for live minted nodes and stamp their flags.
        for &(id, ext) in &live_nodes {
            let Some(node) = doc.get_node(id) else {
                continue;
            };
            let base = self.ensure_page(ext, false);
            if (self.data[base + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) == 0 {
                self.live_slots = self.live_slots.saturating_add(1);
            }
            self.data[base + OFF_FLAGS] = node_flags(node);
        }

        // Pass 2: link parents and children once every live node's page is mapped.
        for &(id, ext) in &live_nodes {
            let Some(node) = doc.get_node(id) else {
                continue;
            };
            let Some(base) = self.slot_base(ext) else {
                continue;
            };
            if let Some(pid) = node.parent_id() {
                if let Some(p_ext) = handles.existing_external(pid) {
                    self.data[base + OFF_PARENT] = p_ext;
                } else {
                    // Parent is unminted, so write_children_links will not run for it; mark
                    // siblings unminted too so sibling readers fall back to wasm.
                    self.data[base + OFF_PARENT] = TOPO_UNMINTED;
                    self.data[base + OFF_PREV_SIBLING] = TOPO_UNMINTED;
                    self.data[base + OFF_NEXT_SIBLING] = TOPO_UNMINTED;
                }
            }
            self.write_children_links(doc, handles, base, node);
        }

        // Reclaim dead churn pages once capacity far exceeds the live working set.
        let cap_limit = self
            .data
            .len()
            .saturating_mul(4)
            .saturating_add(16 * TOPO_PAGE_WORDS);
        if self.data.capacity() > cap_limit {
            self.data
                .shrink_to(self.data.len().saturating_add(4 * TOPO_PAGE_WORDS));
        }

        self.header[HDR_DIR_LEN] = self.dir.len() as u32;
        self.header[HDR_DATA_WORDS] = self.data.len() as u32;
        self.dirty = false;
        self.bump_epoch();
    }

    fn write_children_links(
        &mut self,
        doc: &BaseDocument,
        handles: &NodeHandleMap,
        parent_base: usize,
        parent_node: &Node,
    ) {
        let children = parent_node.children();
        if children.is_empty() {
            return;
        }
        let mut count: u32 = 0;
        let mut elem_count: u32 = 0;
        let mut first: u32 = TOPO_NONE;
        let mut prev_ext: Option<u32> = None;
        let mut has_prev = false;
        let mut any_unminted = false;
        for cid in children.iter() {
            let Some(c_node) = doc.get_node(cid) else {
                continue;
            };
            count += 1;
            if is_dom_element(c_node) {
                elem_count += 1;
            }
            let c_ext = handles.existing_external(cid);
            if count == 1 {
                first = c_ext.unwrap_or(TOPO_UNMINTED);
            }
            if let Some(ce) = c_ext {
                if let Some(c_base) = self.slot_base(ce) {
                    self.data[c_base + OFF_PREV_SIBLING] = if !has_prev {
                        TOPO_NONE
                    } else {
                        prev_ext.unwrap_or(TOPO_UNMINTED)
                    };
                    self.data[c_base + OFF_NEXT_SIBLING] = TOPO_NONE;
                }
                if let Some(pe) = prev_ext {
                    if let Some(p_base) = self.slot_base(pe) {
                        self.data[p_base + OFF_NEXT_SIBLING] = ce;
                    }
                }
            } else {
                any_unminted = true;
                if let Some(pe) = prev_ext {
                    if let Some(p_base) = self.slot_base(pe) {
                        self.data[p_base + OFF_NEXT_SIBLING] = TOPO_UNMINTED;
                    }
                }
            }
            prev_ext = c_ext;
            has_prev = true;
        }
        let last = if !has_prev {
            TOPO_NONE
        } else {
            prev_ext.unwrap_or(TOPO_UNMINTED)
        };
        self.data[parent_base + OFF_CHILD_COUNT] = count;
        self.data[parent_base + OFF_FIRST_CHILD] = first;
        self.data[parent_base + OFF_LAST_CHILD] = last;
        self.data[parent_base + OFF_CHILD_ELEM_COUNT] = elem_count;
        if any_unminted {
            self.data[parent_base + OFF_FLAGS] |= FLAG_CHILDREN_UNMINTED;
        }
    }

    pub(crate) fn on_create(&mut self, external: u32, node: &Node) {
        if is_select_node(node) {
            self.has_select = true;
        }
        if self.dirty {
            return;
        }
        let base = self.ensure_page(external, true);
        let was_dead = (self.data[base + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) == 0;
        self.data[base..base + TOPO_STRIDE].copy_from_slice(&DEAD_SLOT);
        self.data[base + OFF_FLAGS] = node_flags(node);
        if was_dead {
            self.live_slots = self.live_slots.saturating_add(1);
        }
    }

    pub(crate) fn on_refresh_flags(&mut self, external: u32, node: &Node) {
        if self.dirty {
            return;
        }
        let Some(base) = self.populated_base(external) else {
            return;
        };
        let preserved = self.data[base + OFF_FLAGS] & FLAG_CHILDREN_UNMINTED;
        self.data[base + OFF_FLAGS] = node_flags(node) | preserved;
    }

    fn unlink(&mut self, child: u32) {
        let Some(c) = self.populated_base(child) else {
            self.mark_dirty();
            return;
        };
        // Shadow roots store their host in OFF_PARENT without belonging to host.children.
        if (self.data[c + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) == NODE_TYPE_SHADOW_ROOT {
            self.mark_dirty();
            return;
        }
        let parent = self.data[c + OFF_PARENT];
        if parent == TOPO_NONE {
            return;
        }
        if parent == TOPO_UNMINTED {
            self.mark_dirty();
            return;
        }
        let Some(p) = self.populated_base(parent) else {
            self.mark_dirty();
            return;
        };
        if (self.data[p + OFF_FLAGS] & FLAG_CHILDREN_UNMINTED) != 0 {
            self.mark_dirty();
            return;
        }
        let prev = self.data[c + OFF_PREV_SIBLING];
        let next = self.data[c + OFF_NEXT_SIBLING];
        if prev == TOPO_UNMINTED || next == TOPO_UNMINTED {
            self.mark_dirty();
            return;
        }
        let prev_base = if prev != TOPO_NONE {
            let Some(b) = self.populated_base(prev) else {
                self.mark_dirty();
                return;
            };
            Some(b)
        } else {
            None
        };
        let next_base = if next != TOPO_NONE {
            let Some(b) = self.populated_base(next) else {
                self.mark_dirty();
                return;
            };
            Some(b)
        } else {
            None
        };
        let is_elem = (self.data[c + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) == NODE_TYPE_ELEMENT;

        if let Some(pb) = prev_base {
            self.data[pb + OFF_NEXT_SIBLING] = next;
        } else {
            self.data[p + OFF_FIRST_CHILD] = next;
        }
        if let Some(nb) = next_base {
            self.data[nb + OFF_PREV_SIBLING] = prev;
        } else {
            self.data[p + OFF_LAST_CHILD] = prev;
        }
        self.data[p + OFF_CHILD_COUNT] = self.data[p + OFF_CHILD_COUNT].saturating_sub(1);
        if is_elem {
            self.data[p + OFF_CHILD_ELEM_COUNT] =
                self.data[p + OFF_CHILD_ELEM_COUNT].saturating_sub(1);
        }
        self.data[c + OFF_PARENT] = TOPO_NONE;
        self.data[c + OFF_PREV_SIBLING] = TOPO_NONE;
        self.data[c + OFF_NEXT_SIBLING] = TOPO_NONE;
    }

    fn link_append(&mut self, parent: u32, child: u32) {
        self.unlink(child);
        if self.dirty {
            return;
        }
        let (Some(p), Some(c)) = (self.populated_base(parent), self.populated_base(child)) else {
            self.mark_dirty();
            return;
        };
        if (self.data[p + OFF_FLAGS] & FLAG_CHILDREN_UNMINTED) != 0 {
            self.mark_dirty();
            return;
        }
        let old_last = self.data[p + OFF_LAST_CHILD];
        if old_last == TOPO_UNMINTED {
            self.mark_dirty();
            return;
        }
        let old_last_base = if old_last != TOPO_NONE {
            let Some(b) = self.populated_base(old_last) else {
                self.mark_dirty();
                return;
            };
            Some(b)
        } else {
            None
        };
        let is_elem = (self.data[c + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) == NODE_TYPE_ELEMENT;

        self.data[c + OFF_PARENT] = parent;
        self.data[c + OFF_PREV_SIBLING] = old_last;
        self.data[c + OFF_NEXT_SIBLING] = TOPO_NONE;
        if let Some(lb) = old_last_base {
            self.data[lb + OFF_NEXT_SIBLING] = child;
        } else {
            self.data[p + OFF_FIRST_CHILD] = child;
        }
        self.data[p + OFF_LAST_CHILD] = child;
        self.data[p + OFF_CHILD_COUNT] += 1;
        if is_elem {
            self.data[p + OFF_CHILD_ELEM_COUNT] += 1;
        }
    }

    fn link_insert_before(&mut self, parent: u32, child: u32, anchor: u32) {
        if child == anchor {
            self.mark_dirty();
            return;
        }
        self.unlink(child);
        if self.dirty {
            return;
        }
        let (Some(p), Some(c), Some(a)) = (
            self.populated_base(parent),
            self.populated_base(child),
            self.populated_base(anchor),
        ) else {
            self.mark_dirty();
            return;
        };
        if (self.data[p + OFF_FLAGS] & FLAG_CHILDREN_UNMINTED) != 0
            || (self.data[a + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) == NODE_TYPE_SHADOW_ROOT
            || self.data[a + OFF_PARENT] != parent
        {
            self.mark_dirty();
            return;
        }
        let prev = self.data[a + OFF_PREV_SIBLING];
        if prev == TOPO_UNMINTED {
            self.mark_dirty();
            return;
        }
        let prev_base = if prev != TOPO_NONE {
            let Some(b) = self.populated_base(prev) else {
                self.mark_dirty();
                return;
            };
            Some(b)
        } else {
            None
        };
        let is_elem = (self.data[c + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) == NODE_TYPE_ELEMENT;

        self.data[c + OFF_PARENT] = parent;
        self.data[c + OFF_PREV_SIBLING] = prev;
        self.data[c + OFF_NEXT_SIBLING] = anchor;
        self.data[a + OFF_PREV_SIBLING] = child;
        if let Some(pb) = prev_base {
            self.data[pb + OFF_NEXT_SIBLING] = child;
        } else {
            self.data[p + OFF_FIRST_CHILD] = child;
        }
        self.data[p + OFF_CHILD_COUNT] += 1;
        if is_elem {
            self.data[p + OFF_CHILD_ELEM_COUNT] += 1;
        }
    }

    pub(crate) fn on_append(&mut self, parent: u32, child: u32, expected_parent_children: u32) {
        if self.dirty {
            return;
        }
        if self.populated_base(parent).is_none() || self.populated_base(child).is_none() {
            self.mark_dirty();
            return;
        }
        self.link_append(parent, child);
        if !self.dirty {
            let count = self
                .slot_base(parent)
                .map_or(0, |b| self.data[b + OFF_CHILD_COUNT]);
            if count != expected_parent_children {
                self.mark_dirty();
            }
        }
    }

    pub(crate) fn on_insert_before(
        &mut self,
        parent: u32,
        child: u32,
        anchor: u32,
        expected_parent_children: u32,
    ) {
        if self.dirty {
            return;
        }
        if anchor == 0 {
            self.on_append(parent, child, expected_parent_children);
            return;
        }
        if self.populated_base(parent).is_none()
            || self.populated_base(child).is_none()
            || self.populated_base(anchor).is_none()
        {
            self.mark_dirty();
            return;
        }
        self.link_insert_before(parent, child, anchor);
        if !self.dirty {
            let count = self
                .slot_base(parent)
                .map_or(0, |b| self.data[b + OFF_CHILD_COUNT]);
            if count != expected_parent_children {
                self.mark_dirty();
            }
        }
    }

    pub(crate) fn on_remove(&mut self, child: u32) {
        if self.dirty {
            return;
        }
        if self.populated_base(child).is_none() {
            self.mark_dirty();
            return;
        }
        self.unlink(child);
    }

    pub(crate) fn on_replace(&mut self, new_child: u32, old_child: u32) {
        if self.dirty || new_child == old_child {
            return;
        }
        let (Some(_), Some(old_base)) = (
            self.populated_base(new_child),
            self.populated_base(old_child),
        ) else {
            self.mark_dirty();
            return;
        };
        if (self.data[old_base + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) == NODE_TYPE_SHADOW_ROOT {
            self.mark_dirty();
            return;
        }
        let parent = self.data[old_base + OFF_PARENT];
        if parent == TOPO_NONE || parent == TOPO_UNMINTED || self.populated_base(parent).is_none() {
            self.mark_dirty();
            return;
        }
        self.link_insert_before(parent, new_child, old_child);
        if !self.dirty {
            self.unlink(old_child);
        }
    }

    /// Marks dirty if inserting `child` can trigger flush-time `<select>` label syncs.
    pub(crate) fn note_insert_dirty_if_select(
        &mut self,
        doc: &BaseDocument,
        child: NodeId,
    ) -> bool {
        let has_select_in_child = if self.has_select {
            subtree_contains_select(doc, child)
        } else {
            doc.get_node(child).is_some_and(is_select_node)
        };
        if has_select_in_child {
            self.has_select = true;
            self.mark_dirty();
            return true;
        }
        false
    }

    pub(crate) fn on_drop(&mut self, root_ext: u32, dropped_exts: &[u32]) {
        if self.dirty {
            return;
        }
        if self.populated_base(root_ext).is_none() {
            self.mark_dirty();
            return;
        }
        self.unlink(root_ext);
        if self.dirty {
            return;
        }
        for &ext in dropped_exts {
            let Some(base) = self.slot_base(ext) else {
                continue;
            };
            let flags = self.data[base + OFF_FLAGS];
            if (flags & FLAG_NODE_TYPE_MASK) == NODE_TYPE_SHADOW_ROOT
                || (flags & FLAG_HAS_SHADOW) != 0
            {
                self.mark_dirty();
                return;
            }
            if (flags & FLAG_NODE_TYPE_MASK) != 0 {
                self.live_slots = self.live_slots.saturating_sub(1);
            }
            self.data[base..base + TOPO_STRIDE].copy_from_slice(&DEAD_SLOT);
        }
        let mapped_slots = self.data.len() / TOPO_STRIDE;
        if self.data.len() > COMPACT_MIN_WORDS
            && mapped_slots > (self.live_slots as usize).saturating_mul(2)
        {
            self.mark_dirty();
        }
    }
}

impl DomHandle {
    pub(crate) fn topo_on_attach_shadow(&self) {
        let mut topo = self.topology.borrow_mut();
        topo.on_attach_shadow();
        drop(topo);
    }

    #[inline]
    pub(crate) fn topo_mark_dirty(&self) {
        let mut topo = self.topology.borrow_mut();
        topo.mark_dirty();
        drop(topo);
    }

    pub(crate) fn topo_on_create(&self, external: u32, doc: &BaseDocument, internal: NodeId) {
        let mut topo = self.topology.borrow_mut();
        if let Some(node) = doc.get_node(internal) {
            topo.on_create(external, node);
        } else if !topo.is_dirty() {
            topo.mark_dirty();
        }
        drop(topo);
    }

    pub(crate) fn topo_note_select_subtree(&self, doc: &BaseDocument, root: NodeId) {
        let mut topo = self.topology.borrow_mut();
        if !topo.has_select && subtree_contains_select(doc, root) {
            topo.has_select = true;
        }
        drop(topo);
    }

    pub(crate) fn topo_refresh_flags(
        &self,
        external: u32,
        doc: &BaseDocument,
        internal: NodeId,
        tree_len_before: usize,
    ) {
        let mut topo = self.topology.borrow_mut();
        if topo.is_dirty() {
            drop(topo);
            return;
        }
        if doc.tree().len() != tree_len_before {
            topo.mark_dirty();
            drop(topo);
            return;
        }
        if let Some(node) = doc.get_node(internal) {
            topo.on_refresh_flags(external, node);
        } else {
            topo.mark_dirty();
        }
        drop(topo);
    }

    pub(crate) fn topo_on_append(
        &self,
        parent: u32,
        child: u32,
        doc: &BaseDocument,
        parent_internal: NodeId,
        child_internal: NodeId,
        tree_len_before: usize,
    ) {
        let mut topo = self.topology.borrow_mut();
        if topo.is_dirty() {
            drop(topo);
            return;
        }
        // Flush-time sync_select_label_from_attrs can detach a <select> label text node without
        // changing doc.tree().len(), so mark dirty whenever an inserted subtree contains <select>.
        let has_select_in_child = if topo.has_select {
            subtree_contains_select(doc, child_internal)
        } else {
            doc.get_node(child_internal).is_some_and(is_select_node)
        };
        if doc.tree().len() != tree_len_before || has_select_in_child {
            if has_select_in_child {
                topo.has_select = true;
            }
            topo.mark_dirty();
            drop(topo);
            return;
        }
        let expected = doc
            .get_node(parent_internal)
            .map_or(0, |n| n.children().len()) as u32;
        topo.on_append(parent, child, expected);
        drop(topo);
    }

    pub(crate) fn topo_on_insert_before(
        &self,
        parent: (u32, NodeId),
        child: (u32, NodeId),
        anchor: u32,
        doc: &BaseDocument,
        tree_len_before: usize,
    ) {
        let mut topo = self.topology.borrow_mut();
        if topo.is_dirty() {
            drop(topo);
            return;
        }
        let has_select_in_child = if topo.has_select {
            subtree_contains_select(doc, child.1)
        } else {
            doc.get_node(child.1).is_some_and(is_select_node)
        };
        if doc.tree().len() != tree_len_before || has_select_in_child {
            if has_select_in_child {
                topo.has_select = true;
            }
            topo.mark_dirty();
            drop(topo);
            return;
        }
        let expected = doc.get_node(parent.1).map_or(0, |n| n.children().len()) as u32;
        topo.on_insert_before(parent.0, child.0, anchor, expected);
        drop(topo);
    }

    pub(crate) fn topo_on_remove(&self, child: u32, doc: &BaseDocument, tree_len_before: usize) {
        let mut topo = self.topology.borrow_mut();
        if topo.is_dirty() {
            drop(topo);
            return;
        }
        if doc.tree().len() != tree_len_before {
            topo.mark_dirty();
            drop(topo);
            return;
        }
        topo.on_remove(child);
        drop(topo);
    }

    pub(crate) fn topo_on_replace(
        &self,
        new_child: u32,
        old_child: u32,
        doc: &BaseDocument,
        new_child_internal: NodeId,
        tree_len_before: usize,
    ) {
        let mut topo = self.topology.borrow_mut();
        if topo.is_dirty() {
            drop(topo);
            return;
        }
        let has_select_in_child = if topo.has_select {
            subtree_contains_select(doc, new_child_internal)
        } else {
            doc.get_node(new_child_internal).is_some_and(is_select_node)
        };
        if doc.tree().len() != tree_len_before || has_select_in_child {
            if has_select_in_child {
                topo.has_select = true;
            }
            topo.mark_dirty();
            drop(topo);
            return;
        }
        topo.on_replace(new_child, old_child);
        drop(topo);
    }

    #[cfg(test)]
    pub(crate) fn sync_topology_for_test(&self) -> bool {
        let mut topo = self.topology.borrow_mut();
        if topo.is_dirty() {
            let Ok(doc) = self.doc.try_borrow() else {
                drop(topo);
                return false;
            };
            let handles = self.node_handles.borrow();
            topo.rebuild_from_doc(&doc, &handles);
            drop(handles);
            drop(doc);
        }
        drop(topo);
        true
    }

    #[cfg(test)]
    pub(crate) fn topology_header_for_test(&self) -> [u32; 4] {
        let topo = self.topology.borrow();
        let hdr = *topo.header;
        drop(topo);
        hdr
    }

    #[cfg(test)]
    pub(crate) fn topology_entry_for_test(&self, external: u32) -> Option<[u32; TOPO_STRIDE]> {
        let topo = self.topology.borrow();
        let out = topo.slot_base(external).map(|base| {
            let mut entry = [0u32; TOPO_STRIDE];
            entry.copy_from_slice(&topo.data[base..base + TOPO_STRIDE]);
            entry
        });
        drop(topo);
        out
    }

    #[cfg(test)]
    pub(crate) fn topology_data_words_for_test(&self) -> usize {
        let topo = self.topology.borrow();
        let len = topo.data.len();
        drop(topo);
        len
    }

    #[cfg(test)]
    pub(crate) fn force_rebuild_topology_for_test(&self) -> bool {
        let mut topo = self.topology.borrow_mut();
        topo.mark_dirty();
        let Ok(doc) = self.doc.try_borrow() else {
            drop(topo);
            return false;
        };
        let handles = self.node_handles.borrow();
        topo.rebuild_from_doc(&doc, &handles);
        drop(handles);
        drop(doc);
        drop(topo);
        true
    }
}

// Free exports (not DomHandle methods) so page code cannot reach linear-memory views via domDebug.

/// Zero-copy view of the fixed-address topology header `[epoch, shadowCount, dirLen, words]`.
#[wasm_bindgen]
pub fn ks_topology_header(dom: &DomHandle) -> js_sys::Uint32Array {
    let topo = dom.topology.borrow();
    // SAFETY: `header` is a fixed `Box<[u32; 4]>` owned by `DomHandle` and never moves.
    // JS checks `byteLength !== 0` before every read to refresh after `memory.grow`.
    let view = unsafe { js_sys::Uint32Array::view(topo.header_slice()) };
    drop(topo);
    view
}

/// Zero-copy view of the topology page directory mapping `external >> 8` to `data` word offset.
#[wasm_bindgen]
pub fn ks_topology_dir(dom: &DomHandle) -> js_sys::Uint32Array {
    let topo = dom.topology.borrow();
    // SAFETY: JS validates `header[HDR_EPOCH]` and `byteLength` on every read; any directory
    // growth or rebuild changes `header[HDR_EPOCH]` before returning to JS.
    let view = unsafe { js_sys::Uint32Array::view(topo.dir_slice()) };
    drop(topo);
    view
}

/// Zero-copy view of the paged topology table, rebuilding lazily if dirty.
#[wasm_bindgen]
pub fn ks_topology_view(dom: &DomHandle) -> Option<js_sys::Uint32Array> {
    let mut topo = dom.topology.borrow_mut();
    if topo.is_dirty() {
        let Ok(doc) = dom.doc.try_borrow() else {
            drop(topo);
            return None;
        };
        let handles = dom.node_handles.borrow();
        topo.rebuild_from_doc(&doc, &handles);
        drop(handles);
        drop(doc);
    }
    // SAFETY: JS validates `header[HDR_EPOCH]` and `byteLength` on every read; any table
    // growth or bulk mutation changes `header[HDR_EPOCH]` before returning to JS.
    let view = unsafe { js_sys::Uint32Array::view(topo.data_slice()) };
    drop(topo);
    Some(view)
}
