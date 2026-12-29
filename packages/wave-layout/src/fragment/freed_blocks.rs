// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Blocks far from the screen lose their children until a reader asks for them again.

use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use wave_dom::{Document, NodeId};

use super::{Fragment, FragmentId, FragmentTree, FreedBlock, LayoutCache, SlotKind};
use crate::context::ConstraintSpace;
use crate::DenseBits;

impl FragmentTree {
    pub(crate) fn has_freed_blocks(&self) -> bool {
        !self.freed_blocks.is_empty()
    }

    #[inline]
    pub fn is_freed_block(&self, id: FragmentId) -> bool {
        self.get(id).is_some_and(Fragment::is_freed_block)
    }

    pub(crate) fn freed_block(&self, id: FragmentId) -> Option<&FreedBlock> {
        self.freed_blocks.get(&id)
    }

    pub(crate) fn remove_freed_block(&mut self, id: FragmentId) {
        if let Some(record) = self.freed_blocks.remove(&id) {
            self.thawed_blocks.insert(id, record);
        }
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_freed_block(false);
        }
    }

    /// Take the children out of a block that a read laid out. The next compaction frees them.
    pub(crate) fn free_block_again(&mut self, id: FragmentId) {
        let Some(record) = self.thawed_blocks.remove(&id) else {
            return;
        };
        self.detach_child_subtree(self.get(id).and_then(|fragment| fragment.first_child));
        if let Some(fragment) = self.get_mut(id) {
            fragment.first_child = None;
            fragment.set_freed_block(true);
            self.freed_blocks.insert(id, record);
        }
        self.invalidate_child_index();
    }

    /// Unlink and free every descendant in `freed`, keeping `block` and its own answers.
    pub(crate) fn free_block_children(
        &mut self,
        doc: Option<&Document>,
        block: FragmentId,
        freed: &[FragmentId],
        space: &ConstraintSpace,
        cache: &mut LayoutCache,
    ) {
        let Some(block_fragment) = self.get(block).copied() else {
            return;
        };
        let mut ids: FxHashSet<FragmentId> = freed.iter().copied().collect();
        let mut nodes = Vec::new();
        if let (Some(doc), Some(node)) = (doc, block_fragment.node_id) {
            self.collect_stand_ins(doc, node, &mut ids, &mut nodes);
        }
        let record = FreedBlock {
            space: self.spaces.share_without_place(space),
            offset: space.fragmentainer_offset,
            top_strut: space.top_strut,
            border_size: block_fragment.border_size(),
            first_baseline: block_fragment.first_baseline(),
            last_baseline: block_fragment.last_baseline(),
            child_count: ids.len(),
        };
        let freed_ids: Vec<FragmentId> = ids.iter().copied().collect();
        let mut freed_boxes = FxHashSet::default();
        for &id in &freed_ids {
            let Some(fragment) = self.get(id).copied() else {
                continue;
            };
            freed_boxes.insert(fragment.box_id);
            self.unregister_node(fragment.node_id, id);
            if let Some(node) = fragment.node_id {
                self.remove_inline_entries_of(node, id);
            }
            self.transforms.remove(&id);
            if !self.split_blocks.is_empty() {
                self.split_blocks.remove(&id);
            }
            self.evicted_layouts.remove(id);
            self.evicted_shifts.remove(&id);
            self.partial_lines.remove(&id);
            self.evicted_lines.remove(&id);
            self.flows.remove(id);
            if !self.pending_oofs.is_empty() {
                self.pending_oofs.remove(&id);
            }
            if !self.left_floats.is_empty() {
                self.left_floats.remove(&id);
            }
            self.drop_extras(id);
            self.freed_blocks.remove(&id);
            cache.forget_current(fragment.box_id);
            self.fragments.free(id.index());
        }
        for box_id in freed_boxes {
            cache.drop_box_answers(box_id);
        }
        for node in nodes {
            self.remove_freed_entries_of(node, &ids);
        }
        if let Some(fragment) = self.get_mut(block) {
            fragment.first_child = None;
            fragment.set_freed_block(true);
        }
        self.freed_blocks.insert(block, record);
        self.freed_dirty = true;
        self.invalidate_child_index();
        self.line_epoch = self.line_epoch.wrapping_add(1);
    }

    fn collect_stand_ins(
        &self,
        doc: &Document,
        node: NodeId,
        ids: &mut FxHashSet<FragmentId>,
        nodes: &mut Vec<NodeId>,
    ) {
        let mut stack = vec![node];
        while let Some(id) = stack.pop() {
            nodes.push(id);
            for &frag in self.fragments_for_node(id) {
                let orphan = self
                    .get(frag)
                    .is_some_and(|f| f.parent.is_some_and(|p| ids.contains(&p)));
                if orphan && !ids.contains(&frag) {
                    ids.insert(frag);
                }
            }
            wave_dom::flat_tree::for_each_flat_child(doc, id, |child| stack.push(child));
        }
    }

    fn remove_inline_entries_of(&mut self, node: NodeId, id: FragmentId) {
        if self.node_fragments.get(SlotKind::Inline, &node) == Some(&id) {
            self.node_fragments.remove(SlotKind::Inline, &node);
        }
        if self.letter_fragments.get(&node) == Some(&id) {
            self.letter_fragments.remove(&node);
        }
        self.inline_extra_seen.remove(&(node, id));
        remove_id_from(&mut self.inline_node_extra, node, id);
        remove_id_from(&mut self.split_parts, node, id);
    }

    fn remove_freed_entries_of(&mut self, node: NodeId, freed: &FxHashSet<FragmentId>) {
        if self
            .node_fragments
            .get(SlotKind::Inline, &node)
            .is_some_and(|id| freed.contains(id))
        {
            self.node_fragments.remove(SlotKind::Inline, &node);
        }
        if self
            .letter_fragments
            .get(&node)
            .is_some_and(|id| freed.contains(id))
        {
            self.letter_fragments.remove(&node);
        }
        let seen = &mut self.inline_extra_seen;
        let extra = &mut self.inline_node_extra;
        if let Some(list) = extra.get_mut(&node) {
            list.retain(|id| {
                if freed.contains(id) {
                    seen.remove(&(node, *id));
                    return false;
                }
                true
            });
            if list.is_empty() {
                extra.remove(&node);
            }
        }
        if let Some(list) = self.split_parts.get_mut(&node) {
            list.retain(|id| !freed.contains(id));
            if list.is_empty() {
                self.split_parts.remove(&node);
            }
        }
    }
}

fn remove_id_from<const N: usize>(
    map: &mut rustc_hash::FxHashMap<NodeId, SmallVec<[FragmentId; N]>>,
    node: NodeId,
    id: FragmentId,
) {
    let Some(list) = map.get_mut(&node) else {
        return;
    };
    list.retain(|candidate| *candidate != id);
    if list.is_empty() {
        map.remove(&node);
    }
}

impl FragmentTree {
    /// Remove lookups of freed fragments once the pass that freed them is done. Ids in the arena
    /// may have been handed out again, so live ids stay and the last one of each wins.
    pub(crate) fn prune_after_pass(&mut self) {
        if !self.freed_dirty {
            return;
        }
        self.freed_dirty = false;
        let arena = &self.fragments;
        let is_live = |id: &FragmentId| arena.get(id.index()).is_some();
        self.node_fragments
            .retain(SlotKind::Inline, |id| is_live(id));
        self.letter_fragments.retain(|_, id| is_live(id));
        self.inline_node_extra.retain(|_, ids| {
            ids.retain(|id| is_live(id));
            !ids.is_empty()
        });
        self.split_parts.retain(|_, ids| {
            ids.retain(|id| is_live(id));
            !ids.is_empty()
        });
        self.inline_extra_seen.retain(|&(_, id)| is_live(&id));
        let mut seen = DenseBits::default();
        let mut order = Vec::with_capacity(self.alloc_order.len());
        for &id in self.alloc_order.iter().rev() {
            if arena.get(id.index()).is_some() && seen.insert(id.index()) {
                order.push(id);
            }
        }
        order.reverse();
        self.alloc_order = order;
    }
}
