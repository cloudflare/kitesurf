// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Blocks far from the screen lose their children until a reader asks for them again.

use wave_dom::{Document, NodeId};

use super::{Fragment, FragmentId, FragmentPayload, FragmentTree, FreedBlock, LayoutCache, SlotKind};
use crate::context::ConstraintSpace;
use crate::fc::text_sizes::InlineSize;
use crate::{BoxId, DenseBits};

impl FragmentTree {
    pub(crate) fn has_freed_blocks(&self) -> bool {
        !self.freed_blocks.is_empty()
    }

    pub(crate) fn take_freed_scratch(&mut self) -> Vec<FragmentId> {
        std::mem::take(&mut self.freed_scratch)
    }

    pub(crate) fn put_freed_scratch(&mut self, mut freed: Vec<FragmentId>) {
        freed.clear();
        self.freed_scratch = freed;
    }

    #[inline]
    pub fn is_freed_block(&self, id: FragmentId) -> bool {
        self.get(id).is_some_and(Fragment::is_freed_block)
    }

    pub(crate) fn freed_block(&self, id: FragmentId) -> Option<&FreedBlock> {
        self.freed_blocks.get(&id)
    }

    /// Take the recorded inline sizes of a freed block, leaving an empty list.
    pub(crate) fn take_freed_inline_sizes(&mut self, id: FragmentId) -> Box<[InlineSize]> {
        self.freed_blocks
            .get_mut(&id)
            .map_or_else(Box::default, |record| {
                std::mem::take(&mut record.inline_sizes)
            })
    }

    /// Put the recorded inline sizes of a freed block back, so it keeps them when freed again.
    pub(crate) fn put_freed_inline_sizes(&mut self, id: FragmentId, sizes: Box<[InlineSize]>) {
        if let Some(record) = self.freed_blocks.get_mut(&id) {
            record.inline_sizes = sizes;
        }
    }

    /// The sizes of an inline root that needs no shaping to be laid out again.
    pub(crate) fn inline_size_of(&self, id: FragmentId) -> Option<InlineSize> {
        let fragment = *self.get(id)?;
        if fragment.is_freed_block() || fragment.node_id.is_none() || fragment.first_child.is_some()
        {
            return None;
        }
        let FragmentPayload::EvictedInline { line_count } = fragment.payload() else {
            return None;
        };
        if fragment.is_sliced()
            || fragment.ink_overflow(self) != fragment.border_local()
            || fragment.scroll_overflow(self) != fragment.border_size()
            || self.partial_lines.contains_key(&id)
            || self.evicted_lines.contains_key(&id)
        {
            return None;
        }
        Some(InlineSize {
            box_id: fragment.box_id,
            line_count,
            height: fragment.border_rect.height,
            first_baseline: fragment.first_baseline().unwrap_or(f32::NAN),
            last_baseline: fragment.last_baseline().unwrap_or(f32::NAN),
        })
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
        freed: &mut Vec<FragmentId>,
        space: &ConstraintSpace,
        cache: &mut LayoutCache,
    ) {
        let Some(block_fragment) = self.get(block).copied() else {
            return;
        };
        let mut marks = std::mem::take(&mut self.stand_in_marks);
        let mut nodes = std::mem::take(&mut self.walk_scratch);
        nodes.clear();
        if let (Some(doc), Some(node)) = (doc, block_fragment.node_id) {
            for &id in freed.iter() {
                marks.insert(id.index());
            }
            self.collect_stand_ins(doc, node, freed, &mut marks, &mut nodes);
            for &id in freed.iter() {
                marks.remove(id.index());
            }
        }
        self.stand_in_marks = marks;
        let inline_sizes = crate::fc::text_sizes::collect(self, freed);
        let record = FreedBlock {
            space: self.spaces.share_without_place(space),
            offset: space.fragmentainer_offset,
            top_strut: space.top_strut,
            border_size: block_fragment.border_size(),
            first_baseline: block_fragment.first_baseline(),
            last_baseline: block_fragment.last_baseline(),
            child_count: freed.len(),
            inline_sizes,
        };
        let has_transforms = !self.transforms.is_empty();
        let has_split_blocks = !self.split_blocks.is_empty();
        let has_oofs = !self.pending_oofs.is_empty();
        let has_floats = !self.left_floats.is_empty();
        let has_gaps = !self.inline_bottom_gaps.is_empty();
        let has_margins = !self.collapsed_margins.is_empty();
        let has_extras = !self.extras.is_empty();
        let has_letters = !self.letter_fragments.is_empty();
        let has_extra = !self.inline_node_extra.is_empty();
        let has_parts = !self.split_parts.is_empty();
        let mut last_box: Option<BoxId> = None;
        for &id in freed.iter() {
            let Some(fragment) = self.get(id) else {
                continue;
            };
            let node_id = fragment.node_id;
            let box_id = fragment.box_id;
            let payload = fragment.payload();
            let is_freed_block = fragment.is_freed_block();
            self.unregister_node(node_id, id);
            if matches!(
                payload,
                FragmentPayload::LineRange { .. }
                    | FragmentPayload::EvictedInline { .. }
                    | FragmentPayload::Sticky(_)
                    | FragmentPayload::Columns(_)
            ) {
                self.evicted_layouts.remove(id);
                if !self.evicted_shifts.is_empty() {
                    self.evicted_shifts.remove(&id);
                }
                if !self.partial_lines.is_empty() {
                    self.partial_lines.remove(&id);
                }
                if !self.evicted_lines.is_empty() {
                    self.evicted_lines.remove(&id);
                }
            }
            if matches!(payload, FragmentPayload::None) {
                self.flows.remove(id);
            }
            if is_freed_block {
                self.freed_blocks.remove(&id);
            }
            if has_transforms {
                self.transforms.remove(&id);
            }
            if has_split_blocks {
                self.split_blocks.remove(&id);
            }
            if has_oofs {
                self.pending_oofs.remove(&id);
            }
            if has_floats {
                self.left_floats.remove(&id);
            }
            if has_gaps || has_margins || has_extras {
                self.drop_extras(id);
            }
            if last_box != Some(box_id) {
                cache.drop_box_answers(box_id);
                cache.forget_current(box_id);
                last_box = Some(box_id);
            }
            self.fragments.free(id.index());
        }
        for &node in &nodes {
            self.remove_freed_entries_of(node, has_letters, has_extra);
        }
        if has_parts {
            let fragments = &self.fragments;
            self.split_parts.retain(|_, list| {
                list.retain(|id| fragments.get(id.index()).is_some());
                !list.is_empty()
            });
        }
        self.walk_scratch = nodes;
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
        freed: &mut Vec<FragmentId>,
        marks: &mut DenseBits,
        nodes: &mut Vec<NodeId>,
    ) {
        nodes.clear();
        nodes.push(node);
        let mut at = 0usize;
        while at < nodes.len() {
            let id = nodes[at];
            at += 1;
            #[cfg(test)]
            crate::fragment::FREE_VISITS.with(|count| count.set(count.get() + 1));
            let mut is_freed = false;
            for &frag in self.fragments_for_node(id) {
                let Some(fragment) = self.get(frag) else {
                    continue;
                };
                if fragment.is_freed_block() {
                    is_freed = true;
                }
                let orphan = fragment
                    .parent
                    .is_some_and(|parent| marks.contains(parent.index()));
                if orphan && marks.insert(frag.index()) {
                    freed.push(frag);
                }
            }
            if is_freed && id != node {
                continue;
            }
            wave_dom::flat_tree::for_each_flat_child(doc, id, |child| nodes.push(child));
        }
    }

    fn remove_freed_entries_of(&mut self, node: NodeId, has_letters: bool, has_extra: bool) {
        let fragments = &self.fragments;
        let dead = |id: &FragmentId| fragments.get(id.index()).is_none();
        let inline_dead = self
            .node_fragments
            .get(SlotKind::Inline, &node)
            .is_some_and(|id| dead(id));
        if inline_dead {
            self.node_fragments.remove(SlotKind::Inline, &node);
        }
        if has_letters && self.letter_fragments.get(&node).is_some_and(|id| dead(id)) {
            self.letter_fragments.remove(&node);
        }
        if has_extra {
            let seen = &mut self.inline_extra_seen;
            let extra = &mut self.inline_node_extra;
            if let Some(list) = extra.get_mut(&node) {
                list.retain(|id| {
                    if dead(id) {
                        seen.remove(&(node, *id));
                        return false;
                    }
                    true
                });
                if list.is_empty() {
                    extra.remove(&node);
                }
            }
        }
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
        let len = self.alloc_order.len();
        let mut keep = len;
        for at in (0..len).rev() {
            let id = self.alloc_order[at];
            if arena.get(id.index()).is_some() && seen.insert(id.index()) {
                keep -= 1;
                self.alloc_order[keep] = id;
            }
        }
        self.alloc_order.drain(..keep);
        self.alloc_order.shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fragment::FragmentInit;
    #[test]
    fn in_place_prune_matches_rebuild() {
        let mut tree = FragmentTree::new();
        let box_id = BoxId::from_index(0).expect("box id");
        for _ in 0..24 {
            tree.alloc_fragment(FragmentInit::new(box_id, None, Default::default()));
        }
        tree.fragments.free(0);
        for round in 0u32..8 {
            let fid = |n: u32| FragmentId::from_index(n % 30).expect("id");
            let order: Vec<_> = (0u32..200).map(|i| fid((i * 7919 + round) >> 8)).collect();
            let (mut seen, mut old) = (DenseBits::default(), Vec::new());
            for &id in order.iter().rev() {
                if tree.fragments.get(id.index()).is_some() && seen.insert(id.index()) {
                    old.push(id);
                }
            }
            old.reverse();
            tree.alloc_order = order;
            tree.freed_dirty = true;
            tree.prune_after_pass();
            assert_eq!(tree.alloc_order, old, "round {round}");
        }
    }
}
