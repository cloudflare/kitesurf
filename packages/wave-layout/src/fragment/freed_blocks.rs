// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Blocks far from the screen lose their children until a reader asks for them again.

use wave_dom::{Document, NodeId};

use super::{Fragment, FragmentId, FragmentPayload, FragmentTree, FreedBlock, LayoutCache, SlotKind};
use crate::context::ConstraintSpace;
use crate::fc::text_sizes::InlineSize;
use crate::{BoxId, DenseBits};

impl FreedBlock {
    /// Give the boxes that it names their ids in a new tree. A text whose box is gone is shaped.
    pub(super) fn renumber(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        let sizes = std::mem::take(&mut self.inline_sizes).into_vec();
        let renumbered = sizes.into_iter().filter_map(|size| {
            let box_id = new_id(size.box_id)?;
            Some(InlineSize { box_id, ..size })
        });
        let mut sizes: Vec<InlineSize> = renumbered.collect();
        sizes.sort_unstable_by_key(|size| size.box_id);
        self.inline_sizes = sizes.into_boxed_slice();
        ConstraintSpace::renumber_boxes(&mut self.space, new_id);
    }
}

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

    /// Take the recorded inline sizes and piece rects of a freed block, leaving empty lists.
    pub(crate) fn take_freed_inline_record(
        &mut self,
        id: FragmentId,
    ) -> (Box<[InlineSize]>, Box<[crate::fc::text_sizes::InlinePiece]>) {
        self.freed_blocks.get_mut(&id).map_or_else(
            || (Box::default(), Box::default()),
            |record| {
                (
                    std::mem::take(&mut record.inline_sizes),
                    std::mem::take(&mut record.inline_pieces),
                )
            },
        )
    }

    /// Take the recorded inline sizes of a freed block, leaving an empty list.
    pub(crate) fn take_freed_inline_sizes(&mut self, id: FragmentId) -> Box<[InlineSize]> {
        let (sizes, pieces) = self.take_freed_inline_record(id);
        self.pending_inline_pieces = pieces;
        sizes
    }

    /// Put the recorded inline sizes of a freed block back, so it keeps them when freed again.
    pub(crate) fn put_freed_inline_sizes(&mut self, id: FragmentId, sizes: Box<[InlineSize]>) {
        let pieces = std::mem::take(&mut self.pending_inline_pieces);
        if let Some(record) = self.freed_blocks.get_mut(&id) {
            record.inline_sizes = sizes;
            record.inline_pieces = pieces;
        }
    }

    /// The sizes of an inline root that needs no shaping to be laid out again.
    pub(crate) fn inline_size_of(&self, id: FragmentId) -> Option<InlineSize> {
        let fragment = *self.get(id)?;
        if fragment.is_freed_block() {
            return None;
        }
        if fragment.first_child.is_some() {
            // An outside marker is the only child replay can leave out: its geometry is in the
            // recorded height and baselines. Any other child, such as an atomic inline, is not.
            let marker_only = fragment.has_marker_child()
                && fragment
                    .first_child
                    .and_then(|child| self.get(child))
                    .is_some_and(|child| child.next_sibling.is_none());
            if !marker_only {
                return None;
            }
        }
        let line_count = match fragment.payload() {
            FragmentPayload::EvictedInline { line_count } => line_count,
            FragmentPayload::LineRange { .. } => {
                let parent = fragment.parent.and_then(|parent| self.get(parent))?;
                if !(parent.has_marker_child() && parent.first_child == Some(id)) {
                    return None;
                }
                self.lines_for(&fragment).len() as u32
            }
            _ => return None,
        };
        if fragment.is_sliced()
            || fragment.ink_overflow(self) != fragment.border_local()
            || fragment.scroll_overflow(self) != fragment.border_size()
            || self.partial_lines.contains_key(&id)
            || self.evicted_lines.contains_key(&id)
        {
            return None;
        }
        let border = fragment.border(self);
        let padding = fragment.padding(self);
        let width =
            fragment.border_rect.width - border.left - border.right - padding.left - padding.right;
        Some(InlineSize {
            box_id: fragment.box_id,
            line_count,
            text_count: fragment.evicted_text_count(),
            content_width: width,
            height: fragment.border_rect.height,
            first_baseline: fragment.first_baseline().unwrap_or(f32::NAN),
            last_baseline: fragment.last_baseline().unwrap_or(f32::NAN),
            border_width: fragment.border_rect.width,
            piece_start: 0,
            piece_len: 0,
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
        self.marks_above(id);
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
        let (inline_sizes, inline_pieces) = crate::fc::text_sizes::collect(self, freed);
        let record = FreedBlock {
            space: self.spaces.share_without_place(space),
            offset: space.fragmentainer_offset,
            top_strut: space.top_strut,
            border_size: block_fragment.border_size(),
            first_baseline: block_fragment.first_baseline(),
            last_baseline: block_fragment.last_baseline(),
            child_count: freed.len(),
            inline_sizes,
            inline_pieces,
        };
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
            self.unregister_node(node_id, id);
            if last_box != Some(box_id) {
                cache.drop_box_answers(box_id);
                cache.forget_current(box_id);
                last_box = Some(box_id);
            }
            self.free_fragment(id);
        }
        for &node in &nodes {
            self.remove_freed_entries_of(node, has_letters, has_extra, has_parts);
        }
        // With no DOM walk, no node names a split inline, so every list is pruned.
        if has_parts && nodes.is_empty() {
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
        self.marks_above(block);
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

    fn remove_freed_entries_of(
        &mut self,
        node: NodeId,
        has_letters: bool,
        has_extra: bool,
        has_parts: bool,
    ) {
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
        if has_parts {
            let empty = if let Some(list) = self.split_parts.get_mut(&node) {
                list.retain(|id| !dead(id));
                list.is_empty()
            } else {
                false
            };
            if empty {
                self.split_parts.remove(&node);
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
mod tests;
