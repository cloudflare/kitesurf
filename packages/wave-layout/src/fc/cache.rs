//! Cross-pass layout cache keys, reuse checks and subtree flags.

use super::measure_cache::Question;
use super::{given_height, stack_is_low, LayoutCtx};
use crate::box_tree::{BoxKind, BoxNode, StyleId};
use crate::context::{ConstraintSpace, OuterHeights};
use crate::fragment::{
    FragmentPayload, FragmentTree, SubtreeFlags, SUBTREE_EVICTED, SUBTREE_SHAPED, SUBTREE_STICKY,
};
use crate::geometry::IntrinsicSizes;
use crate::round_grid::LAYOUT_UNIT;
use crate::{BoxId, FragmentId, LayoutCacheEntry};

/// Tells the key of what a table measures in a cell apart from the one of the intrinsic sizes of
/// the cell. The two have the same constraints.
const CELL_SIZES: u64 = 0x9e37_79b9_7f4a_7c15;
/// Keys of answers that did not read the room around the box.
const FREE_SIZES: u64 = 0xd1b5_4a32_d192_ed03;
const FREE_CELL_SIZES: u64 = 0x94d0_49bb_1331_11eb;

pub(crate) const CACHE_FLAG_EVICTED: u32 = 1;
pub(crate) const CACHE_FLAG_SHAPED: u32 = 2;
pub(crate) const CACHE_FLAG_UNRESOLVED_OOF: u32 = 4;
pub(crate) const CACHE_FLAG_SOLID: u32 = 8;

impl<'a> LayoutCtx<'a> {
    pub(super) fn cache_hash(
        &self,
        box_id: BoxId,
        style_id: StyleId,
        space: &ConstraintSpace,
    ) -> u64 {
        self.cache_hash_of(box_id, style_id, self.boxes.get(box_id), space)
    }

    /// The cache key of a box whose node the caller already holds.
    pub(super) fn cache_hash_of(
        &self,
        box_id: BoxId,
        style_id: StyleId,
        node: Option<&BoxNode>,
        space: &ConstraintSpace,
    ) -> u64 {
        let style_hash = self.boxes.style_hash(style_id);
        let first_line_hash = self.first_line_hash(box_id);
        let space_hash = space.layout_cache_hash(self.outer_heights_of(node, space));
        combine_cache_hash(combine_cache_hash(space_hash, style_hash), first_line_hash)
    }

    fn first_line_hash(&self, box_id: BoxId) -> u64 {
        if self.first_line_sources.is_empty() {
            return 0;
        }
        self.first_line_sources.get(&box_id).map_or(0, |source| {
            (source.pseudo_box.raw() as u64) ^ (&*source.style as *const _ as usize as u64)
        })
    }

    /// Lines of vertical text are as long as the room below them, and in quirks mode heights go
    /// through any box. Otherwise a block only passes on a height that it has itself.
    fn outer_heights_of(&self, node: Option<&BoxNode>, space: &ConstraintSpace) -> OuterHeights {
        if self.reads_free_height(space) {
            return OuterHeights::All;
        }
        let is_plain_block = node.is_some_and(|node| {
            let style = self.boxes.style_by_id(node.style_id);
            node.kind == BoxKind::Block && !given_height::follows_container(style)
        });
        if is_plain_block && !space.definite_block {
            OuterHeights::None
        } else {
            OuterHeights::Percentages
        }
    }

    /// A key for an answer that did not read the room around the box. Only what the measurement
    /// still depends on goes in: style, writing mode, direction, quirks and cell borders.
    fn room_free_hash(&self, box_id: BoxId, style_id: StyleId, space: &ConstraintSpace) -> u64 {
        let style_hash = self.boxes.style_hash(style_id);
        let first_line_hash = self.first_line_hash(box_id);
        let mut bits = (space.writing_mode as u8 as u64)
            | ((space.direction as u8 as u64) << 8)
            | ((space.quirks_mode as u64) << 16)
            | ((space.ignore_preferred_inline as u64) << 17);
        if let Some(border) = space.border_override {
            bits = combine_cache_hash(bits, 1);
            for (i, value) in border.iter().enumerate() {
                bits = combine_cache_hash(bits, value.to_bits() as u64 ^ i as u64);
            }
        }
        let hash = combine_cache_hash(style_hash, first_line_hash);
        combine_cache_hash(hash, bits)
    }

    /// Look up an intrinsic answer, measure it on a miss, and note what it read. A cell keeps its
    /// sizes apart from the box's own and never applies keyword limits.
    pub(super) fn measure_cached(
        &mut self,
        id: BoxId,
        space: &ConstraintSpace,
        cell: bool,
        measure: fn(&mut Self, BoxId, &ConstraintSpace) -> IntrinsicSizes,
    ) -> IntrinsicSizes {
        if stack_is_low() {
            return IntrinsicSizes::default();
        }
        let Some(style_id) = self.boxes.get(id).map(|node| node.style_id) else {
            return IntrinsicSizes::default();
        };
        let free_salt = if cell { FREE_CELL_SIZES } else { FREE_SIZES };
        let free_hash = self.room_free_hash(id, style_id, space) ^ free_salt;
        if let Some(sizes) = self.cache.measures.get_intrinsic(id, free_hash) {
            return sizes;
        }
        let full_salt = if cell { CELL_SIZES } else { 0 };
        let hash = self.cache_hash(id, style_id, space) ^ full_salt;
        if let Some(sizes) = self.cache.measures.get_intrinsic(id, hash) {
            // Only an answer that read the room is kept under this key.
            self.reads_room = true;
            return sizes;
        }
        #[cfg(test)]
        {
            if !cell {
                self.cache.measures.misses += 1;
            }
        }
        let saved = self.reads_room;
        self.reads_room = false;
        let sizes = measure(self, id, space);
        let read = self.reads_room;
        self.reads_room = saved || read;
        let key = if read { hash } else { free_hash };
        let question = if cell {
            Question::CellSizes(key)
        } else {
            Question::Sizes(key)
        };
        self.note_sizes(id, question, space, sizes);
        sizes
    }

    fn note_sizes(
        &mut self,
        id: BoxId,
        question: Question,
        space: &ConstraintSpace,
        sizes: IntrinsicSizes,
    ) {
        if let Question::Sizes(hash) | Question::CellSizes(hash) = question {
            self.cache.measures.insert_intrinsic(id, hash, sizes);
        }
        self.cache.measures.note(id, question, space);
    }

    /// Note what a text looked like in a layout that is not going to be on the page. What is around
    /// it has read that, and an edit has to come to the same.
    pub(super) fn note_layout(&mut self, id: FragmentId) {
        let (Some(fragment), Some(look)) = (self.fragments.get(id), self.fragments.look_of(id))
        else {
            return;
        };
        let box_id = fragment.box_id;
        let Some(layout) = self.fragments.evicted_layout(id) else {
            self.cache.measures.lose_requests(box_id);
            return;
        };
        self.cache
            .measures
            .note(box_id, Question::Layout(Box::new(look)), &layout.space);
    }

    /// Note the layout in the cache, or drop what it read when it cannot be reused.
    #[inline(never)]
    pub(super) fn finish_child_cache(
        &mut self,
        box_id: BoxId,
        frag_id: FragmentId,
        cache_hash: u64,
        added_uncontained_floats: bool,
        block_solid: bool,
        oof_mark: usize,
    ) {
        if self.cache_enabled
            && !self.suppress_cache
            && !self.fragments.has_subgrid_baselines(frag_id)
        {
            let mut flags = self.flags_of_layout(box_id, frag_id);
            if added_uncontained_floats {
                flags |= SubtreeFlags::CONTAINS_UNCONTAINED_FLOAT;
            }
            if self.oof_candidates.len() > oof_mark {
                flags |= CACHE_FLAG_UNRESOLVED_OOF;
            }
            if block_solid {
                flags |= CACHE_FLAG_SOLID;
            }
            if let Some(first) = self.cache.other_fragment(box_id, cache_hash) {
                self.note_layout(first);
            }
            // The container keeps what it found in a trial. If the box gets another layout later,
            // nothing on the page tells what that was.
            if self.is_trying && !self.is_rerun {
                self.note_layout(frag_id);
            }
            let (width, height) = self.fragments.get(frag_id).map_or((0.0, 0.0), |fragment| {
                (fragment.border_rect.width, fragment.border_rect.height)
            });
            self.cache.insert(
                box_id,
                LayoutCacheEntry {
                    constraint_hash: cache_hash,
                    width,
                    height,
                    flags,
                    prev_frag_id: Some(frag_id),
                },
            );
        } else if self.suppress_cache && !self.is_rerun {
            self.note_layout(frag_id);
        } else if !self.suppress_cache && self.fragments.look_of(frag_id).is_some() {
            // The next layout of this text in the same pass would not know that there was one.
            // Floats beside the text decide about it, which no question covers either.
            self.cache.measures.lose_requests(box_id);
        }
    }

    /// Whether the box is a ruby column or a part of one. The line around a column narrows it and
    /// moves its parts after their layout, so an old fragment is not what a new layout starts from.
    pub(super) fn is_moved_by_ruby(&self, box_id: BoxId) -> bool {
        if !self.boxes.has_ruby() {
            return false;
        }
        let is_column = |id: BoxId| {
            self.boxes
                .get(id)
                .is_some_and(|node| node.kind == BoxKind::Ruby)
        };
        let parent = self.boxes.get(box_id).and_then(|node| node.parent);
        is_column(box_id) || parent.is_some_and(is_column)
    }

    /// Whether nothing in the box needs layout. A box without a node of its own is as clean as
    /// the boxes in it.
    pub(super) fn is_clean(&self, doc: &wave_dom::Document, box_id: BoxId) -> bool {
        match self.boxes.get(box_id).and_then(|node| node.node_id) {
            Some(node) => !doc.is_layout_dirty(node) && !doc.has_dirty_layout_descendants(node),
            None => self
                .boxes
                .children(box_id)
                .all(|child| self.is_clean(doc, child)),
        }
    }

    pub(super) fn try_cache_hit(
        &mut self,
        box_id: BoxId,
        cache_hash: u64,
        space: &ConstraintSpace,
    ) -> Option<FragmentId> {
        let prev = self.prev_fragments?;
        let entry = self.cache.lookup(box_id, cache_hash)?;
        self.try_reuse_cached(prev, entry, space)
    }

    pub(super) fn box_style_changed(&self, node_id: Option<wave_dom::NodeId>) -> bool {
        let (Some(node), Some(doc)) = (node_id, self.doc) else {
            return false;
        };
        // A node that still waits for a restyle keeps its old style here. While a stylesheet loads
        // nothing is restyled, and such a mark on the root would lay out all of the page each time.
        doc.is_layout_dirty(node)
    }

    #[inline(never)]
    fn try_reuse_cached(
        &mut self,
        prev: &FragmentTree,
        entry: LayoutCacheEntry,
        space: &ConstraintSpace,
    ) -> Option<FragmentId> {
        let prev_id = entry.prev_frag_id?;
        let evicted_in_band = entry.flags & CACHE_FLAG_EVICTED != 0
            && space.keeps_inline_block(space.abs_block_y, entry.height)
            && has_evicted_in_band(prev, prev_id, space);
        let shaped_out_of_band = entry.flags & CACHE_FLAG_SHAPED != 0
            && prev.evicted_layout(prev_id).is_some()
            && prev.get(prev_id).is_some_and(|fragment| {
                matches!(fragment.payload(), FragmentPayload::LineRange { .. })
                    && !space.keeps_inline_block(space.abs_block_y, fragment.border_rect.height)
            });
        if evicted_in_band
            || shaped_out_of_band
            || !is_as_laid_out(prev, prev_id, &entry)
            || !self.can_replay(prev, prev_id, entry.flags)
        {
            return None;
        }
        let mark = self.fragments.mark();
        let Some((root, copied)) = self.fragments.copy_subtree_from(prev, prev_id) else {
            self.fragments.release();
            return None;
        };
        if !self.replay(root, entry.flags, &copied) {
            self.fragments.rollback(mark);
            self.fragments.release();
            return None;
        }
        if self.suppress_cache || self.is_trying {
            let box_id = prev.get(prev_id).map(|fragment| fragment.box_id);
            self.cache.note_trial_copy(box_id, entry.constraint_hash);
        }
        // The copy that a probe makes is thrown away, so the entries keep the old fragments. If a
        // trial does not stay either, its copies are forgotten with it.
        if !self.suppress_cache {
            self.copied.extend(copied);
        }
        self.last_block_is_solid = entry.flags & CACHE_FLAG_SOLID != 0;
        self.cache_hits += 1;
        self.fragments.release();
        Some(root)
    }

    /// What to check before the layout of `root` is reused. A float in it only matters if it grew
    /// the exclusions around it, which the caller knows. This also keeps the boxes that wait.
    pub(super) fn subtree_flags(&mut self, root: FragmentId) -> u32 {
        self.keep_pending(root);
        let marks = self.fragments.get(root).map_or(0, |f| f.subtree_marks());
        let bits = [
            (SUBTREE_EVICTED, CACHE_FLAG_EVICTED),
            (SUBTREE_SHAPED, CACHE_FLAG_SHAPED),
            (SUBTREE_STICKY, SubtreeFlags::CONTAINS_STICKY),
        ];
        bits.into_iter()
            .filter(|&(mark, _)| marks & mark != 0)
            .fold(0, |flags, (_, bit)| flags | bit)
    }
}

/// Whether other boxes at most moved the fragment after its layout. A table also stretches, aligns
/// and pins its cells, and columns cut their blocks, so a copy is not what a layout returns.
pub(super) fn is_as_laid_out(
    prev: &FragmentTree,
    id: FragmentId,
    entry: &LayoutCacheEntry,
) -> bool {
    // A read can lay the box out again. The old fragment has lost what it knew by then.
    let Some(fragment) = prev.get(id).filter(|_| !prev.is_detached(id)) else {
        return false;
    };
    let is_in_pieces = fragment
        .node_id
        .is_some_and(|node| prev.fragments_for_node(node).len() > 1);
    let is_close = |a: f32, b: f32| (a - b).abs() < LAYOUT_UNIT.0;
    !is_in_pieces
        && !fragment.is_sliced()
        && !fragment.has_moved_content()
        && is_close(fragment.border_rect.width, entry.width)
        && is_close(fragment.border_rect.height, entry.height)
}

/// Whether text with lines in `root` is now where text loses them. A box that moved out of the
/// band must be laid out again so its lines are dropped, as a fresh layout would.
pub(super) fn has_shaped_out_of_band(
    prev: &FragmentTree,
    root: FragmentId,
    space: &ConstraintSpace,
) -> bool {
    if space.writing_mode.is_vertical() {
        return true;
    }
    let mut stack = vec![(root, space.abs_block_y)];
    while let Some((id, y)) = stack.pop() {
        let Some(fragment) = prev.get(id) else {
            continue;
        };
        let can_lose_lines = prev.evicted_layout(id).is_some();
        if can_lose_lines
            && matches!(fragment.payload(), FragmentPayload::LineRange { .. })
            && !space.keeps_inline_block(y, fragment.border_rect.height)
        {
            return true;
        }
        stack.extend(
            prev.children(id)
                .filter_map(|child| Some((child, y + prev.get(child)?.border_rect.y))),
        );
    }
    false
}

/// Whether text without lines in `root` is now where text keeps them. A tall box or a scroller
/// reaches in there with other text on every layout, and can be reused all the same.
pub(super) fn has_evicted_in_band(
    prev: &FragmentTree,
    root: FragmentId,
    space: &ConstraintSpace,
) -> bool {
    // The position of the box is along its block axis, and the ones below count down the page.
    // They cannot be added up in vertical text.
    if space.writing_mode.is_vertical() {
        return true;
    }
    let mut stack = vec![(root, space.abs_block_y)];
    while let Some((id, y)) = stack.pop() {
        let Some(fragment) = prev.get(id) else {
            continue;
        };
        if matches!(fragment.payload(), FragmentPayload::EvictedInline { .. })
            && space.keeps_inline_block(y, fragment.border_rect.height)
        {
            return true;
        }
        if fragment.is_freed_block() {
            let ink = fragment.ink_overflow(prev);
            let height = ink.height.max(fragment.border_rect.height);
            if space.keeps_inline_block(y + ink.y, height) {
                return true;
            }
        }
        stack.extend(
            prev.children(id)
                .filter_map(|child| Some((child, y + prev.get(child)?.border_rect.y))),
        );
    }
    false
}

pub(super) fn combine_cache_hash(constraint_hash: u64, style_hash: u64) -> u64 {
    let mut hash = constraint_hash ^ style_hash.rotate_left(32);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51afd7ed558ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ceb9fe1a85ec53);
    hash ^ (hash >> 33)
}
