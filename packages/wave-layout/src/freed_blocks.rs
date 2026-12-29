// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Laying out the freed blocks that hold a node or meet the kept band.

use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use crate::band::{BandFrame, FrameWalk};
use crate::bits::DenseBits;
use crate::context::ConstraintSpace;
use crate::fragment::Fragment;
use crate::round_grid;
use crate::FragmentId;
use crate::LayoutEngine;

impl LayoutEngine {
    /// The outermost freed block that holds `node`, if any.
    pub(super) fn freed_ancestor(&self, doc: &Document, node: NodeId) -> Option<FragmentId> {
        let mut found = None;
        let mut current = Some(node);
        while let Some(id) = current {
            let block = self
                .fragments
                .fragments_for_node(id)
                .iter()
                .copied()
                .find(|&frag| self.fragments.is_freed_block(frag));
            if block.is_some() {
                found = block;
            }
            current = wave_dom::flat_tree::flat_parent(doc, id);
        }
        found
    }

    /// Whether a changed child list is inside a freed block, which in-place layout cannot lay out
    /// around. A dirty text in a freed block is laid out with its block.
    pub(super) fn edits_touch_freed(
        &self,
        doc: &Document,
        changes: &[wave_dom::child_changes::ChildChange],
    ) -> bool {
        changes
            .iter()
            .any(|change| self.freed_ancestor(doc, change.parent).is_some())
    }

    /// Lay out the freed blocks that hold `node`, outermost first. A block above a freed one has
    /// its own answers, so those below `node` only count if it has no box.
    pub fn ensure_block_materialized(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        node: NodeId,
    ) -> bool {
        if !self.fragments.has_freed_blocks() {
            return false;
        }
        let mut live = false;
        for &id in self.fragments.fragments_for_node(node) {
            let Some(fragment) = self.fragments.get(id) else {
                live = false;
                break;
            };
            if fragment.is_freed_block() {
                live = false;
                break;
            }
            live = true;
        }
        if live {
            return false;
        }
        let mut blocks = Vec::new();
        let mut current = Some(node);
        while let Some(id) = current {
            self.push_freed_blocks_at(id, &mut blocks);
            current = wave_dom::flat_tree::flat_parent(doc, id);
        }
        blocks.reverse();
        let has_box = !self.fragments.fragments_for_node(node).is_empty();
        let mut stack: Vec<NodeId> = (!has_box).then_some(node).into_iter().collect();
        while let Some(id) = stack.pop() {
            self.push_freed_blocks_at(id, &mut blocks);
            wave_dom::flat_tree::for_each_flat_child(doc, id, |child| stack.push(child));
        }
        let mut changed = false;
        for block in blocks {
            if self.fragments.is_freed_block(block) {
                changed |= self.materialize_freed_block(doc, text, block);
            }
        }
        changed
    }

    fn push_freed_blocks_at(&self, node: NodeId, out: &mut Vec<FragmentId>) {
        for &id in self.fragments.fragments_for_node(node) {
            if self.fragments.is_freed_block(id) {
                out.push(id);
            }
        }
    }

    pub fn has_freed_blocks(&self) -> bool {
        self.fragments.has_freed_blocks()
    }

    /// Lay out every freed block on the page, for reads that walk the whole fragment tree.
    pub fn ensure_all_blocks_materialized(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
    ) -> bool {
        if !self.fragments.has_freed_blocks() {
            return false;
        }
        let blocks: Vec<FragmentId> = self.fragments.freed_blocks.keys().copied().collect();
        let mut changed = false;
        for block in blocks {
            // Readers shape the text that they need, so that of the page never has to be here.
            self.evict_far_text();
            if self.fragments.is_freed_block(block) {
                changed |= self.materialize_freed_block(doc, text, block);
                self.fragments.thawed_blocks.clear();
            }
        }
        changed
    }

    /// Lay out every freed block whose box meets the band that this view keeps.
    pub(super) fn materialize_freed_in_band(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
    ) -> bool {
        if self.fragments.freed_blocks.is_empty() {
            return false;
        }
        // Few boxes hold a freed block, so the walk goes only to those.
        let mut on_path = DenseBits::default();
        for &id in self.fragments.freed_blocks.keys() {
            on_path.insert(id.index());
            self.mark_ancestors(id, &mut on_path);
        }
        struct NearFreed<'a> {
            engine: &'a LayoutEngine,
            on_path: DenseBits,
            near: Vec<FragmentId>,
        }
        impl FrameWalk for NearFreed<'_> {
            fn visit(
                &mut self,
                id: FragmentId,
                fragment: &Fragment,
                frame: BandFrame,
                _: bool,
            ) -> bool {
                if !fragment.is_freed_block() {
                    return true;
                }
                let ink = fragment.ink_overflow(&self.engine.fragments);
                let height = ink.height.max(fragment.border_rect.height);
                let engine = self.engine;
                if engine.is_near_at(frame.y + ink.y, height, frame.scroll, frame.band) {
                    self.near.push(id);
                }
                true
            }

            fn descend(&mut self, id: FragmentId) -> bool {
                self.on_path.contains(id.index())
            }
        }
        let mut walk = NearFreed {
            engine: self,
            on_path,
            near: Vec::new(),
        };
        self.visit_frames_where(&mut walk);
        let mut changed = false;
        for id in walk.near {
            changed |= self.materialize_freed_block(doc, text, id);
        }
        changed
    }

    /// Lay out the children of a freed block in the space it had, and move them into its fragment.
    fn materialize_freed_block(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        block: FragmentId,
    ) -> bool {
        let mut sizes = self.fragments.take_freed_inline_sizes(block);
        let Some(record) = self.fragments.freed_block(block).cloned() else {
            return false;
        };
        let Some(old) = self.fragments.get(block).copied() else {
            return false;
        };
        let box_id = old.box_id;
        let abs_y = self.cumulative_origins(block).1;
        let backup = &self.round_backup;
        let rect = backup
            .unrounded_rect(&self.fragments, block)
            .unwrap_or(old.border_rect);
        let edges = backup.unrounded_edges(block);
        let parent_origin = old.parent.map_or((0.0, 0.0, 0.0, 0.0), |parent| {
            self.cumulative_origins(parent)
        });
        let mut space = ConstraintSpace {
            top_strut: record.top_strut,
            abs_block_y: abs_y,
            ..ConstraintSpace::clone(&record.space)
        };
        space.set_fragmentainer_offset(record.offset);
        // The margin above the block counts again for its children, so they can start below it.
        let reach = rect.height + record.top_strut.sum().abs() + 1.0;
        let band = space.keep_inline_band;
        space.keep_inline_band = (band.0.min(abs_y - reach), band.1.max(abs_y + reach));
        let before = self.fragments.mark();
        let text_before = self.fragments.text_bytes();
        let (new_id, is_complete) = self.lay_out_with_sizes(doc, text, box_id, &space, &mut sizes);
        if !is_complete || self.fragments.get(new_id).is_none() {
            self.fragments.rollback(before);
            self.fragments.put_freed_inline_sizes(block, sizes);
            return false;
        }
        debug_assert_eq!(
            self.fragments.get(new_id).map(Fragment::border_size),
            Some(record.border_size)
        );
        debug_assert_eq!(
            self.fragments
                .get(new_id)
                .and_then(Fragment::first_baseline),
            record.first_baseline
        );
        debug_assert_eq!(
            self.fragments.get(new_id).and_then(Fragment::last_baseline),
            record.last_baseline
        );
        let thawed = self.fragments.text_bytes().saturating_sub(text_before);
        self.largest_thaw = self.largest_thaw.max(thawed);
        self.fragments.put_freed_inline_sizes(block, sizes);
        self.fragments.remove_freed_block(block);
        self.fragments.replace_fragment_content(block, new_id);
        self.fragments
            .lined_fragments_since(&before, block, &mut self.shaped_text);
        if let Some((border, padding)) = edges {
            self.fragments.set_border(block, border);
            self.fragments.set_padding(block, padding);
        }
        round_grid::round_subtree(
            &mut self.fragments,
            &self.boxes,
            self.round_grid.unwrap_or(round_grid::LAYOUT_UNIT),
            &mut self.round_backup,
            block,
            rect,
            parent_origin,
        );
        self.cache.forget_layout(box_id);
        self.places.take();
        true
    }
}
