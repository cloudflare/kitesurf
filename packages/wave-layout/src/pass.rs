// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The layout pass: when boxes are rebuilt, restyled or reused and what is kept.

use std::cell::OnceCell;

use rustc_hash::{FxHashMap, FxHashSet};

use wave_dom::{Damage, Document, NodeId};
use wave_text::TextContext;

use crate::box_builder::{build_box_tree_with_skips, form_control_metadata_changed, sync_dirty_styles};
use crate::box_tree::kept_boxes::KeptBoxes;
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::dirty_nodes::DirtyNodes;
use crate::fc::anchor::AnchorMap;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentInit, FragmentTree};
use crate::geometry::{Direction, PhysicalPoint, PhysicalRect, PhysicalSize, WritingMode};
use crate::in_place::InPlaceOutcome;
use crate::query::ScrollState;
use crate::round_grid;
use crate::BoxId;
use crate::FragmentId;
use crate::LayoutEngine;
use crate::PREPARED_CACHE_BOXES;

#[cfg(test)]
use crate::{KEPT_FOR_BUILD, PANIC_IN_PASS};

/// Small pages keep the old fragments for reuse on a width change: laying them out again costs
/// more than their memory, which is not what sets the peak.
const WIDTH_DROP_MIN_FRAGMENTS: usize = 4096;
const WIDTH_DROP_MIN_BOXES: usize = 4096;

fn node_connected_to_document(doc: &Document, node: NodeId) -> bool {
    let root = doc.root();
    let mut current = Some(node);
    while let Some(id) = current {
        if id == root {
            return true;
        }
        let Some(links) = doc.links(id) else {
            return false;
        };
        current = links
            .parent
            .or_else(|| doc.shadow_root_data(id).map(|data| data.host));
    }
    false
}

impl LayoutEngine {
    /// Rebuild boxes if needed and lay out `doc` into the owned [`FragmentTree`].
    pub fn layout_document(&mut self, doc: &Document, text: &mut TextContext) -> &FragmentTree {
        self.layout_pass(doc, text, false)
    }

    /// Incremental layout pass that preserves clean subtrees and clears layout damage.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn layout_document_incremental(
        &mut self,
        doc: &mut Document,
        text: &mut TextContext,
    ) -> &FragmentTree {
        if self.sync_style_skips(doc) {
            doc.resolve_unlocked_styles();
        }
        let _ = self.layout_pass(doc, text, true);
        // A pass can reveal another `auto` element; its subtree needs styles before its boxes
        // restyle in place.
        if self.sync_style_skips(doc) {
            doc.resolve_unlocked_styles();
            let _ = self.layout_pass(doc, text, true);
        }
        doc.clear_all_layout_dirty();
        doc.clear_replaced_texts();
        doc.clear_unstyled_change();
        // Counters and slots only matter to the boxes, which are up to date now. Left in place,
        // they would ask every later resolve for new boxes until something painted.
        let mut damage = doc.take_damage();
        damage.remove(Damage::LAYOUT | Damage::CONSTRUCT_BOX | Damage::COUNTERS | Damage::SLOTS);
        doc.mark_damage(damage);
        &self.fragments
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub(super) fn layout_pass(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        incremental: bool,
    ) -> &FragmentTree {
        let _calcs = self.calcs.enter();
        self.far_state = None;
        self.largest_thaw = 0;
        self.shaped_text.clear();
        const MAX_AUTO_PASSES: usize = 4;
        let mut converged = false;
        for _ in 0..MAX_AUTO_PASSES {
            self.layout_pass_once(doc, text, incremental);
            if !self.refresh_auto_skipped() {
                converged = true;
                break;
            }
        }
        if converged {
            self.record_auto_sizes();
        }
        self.compact_dead_lines();
        &self.fragments
    }

    /// Give back the line storage that column splits and reshapes left behind.
    fn compact_dead_lines(&mut self) {
        if !self.fragments.has_dead_lines() {
            return;
        }
        self.shaped_view = None;
        let freed = self.compact_line_storage();
        if let Some(cache) = self.evicted_inlines.as_mut() {
            cache.remove_ids(&freed);
        }
    }

    /// Compact line storage and return the fragment ids it freed.
    pub(super) fn compact_line_storage(&mut self) -> FxHashSet<FragmentId> {
        let before = self.fragments.text_bytes();
        self.places.take();
        let freed = self.fragments.compact(&mut self.round_backup);
        let boxes = self.fragments.take_freed_boxes();
        self.cache.forget_freed(&freed, &boxes);
        self.scroll.forget(&freed);
        let freed_bytes = before.saturating_sub(self.fragments.text_bytes());
        self.text_left = self.text_left.saturating_sub(freed_bytes);
        freed
    }

    /// Lay out, starting over from cold if the pass unwinds part way. A panic leaves the boxes,
    /// fragments and cache half changed, so none of them can be kept.
    fn layout_pass_once(&mut self, doc: &Document, text: &mut TextContext, incremental: bool) {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.layout_pass_once_inner(doc, text, incremental);
        }));
        if let Err(panic) = done {
            self.has_laid_out = false;
            self.laid_out_with = None;
            self.boxes = BoxTree::new();
            self.fragments.clear();
            self.cache.clear();
            self.scroll = ScrollState::default();
            self.round_backup.release();
            self.first_line_sources.clear();
            self.shaped_view = None;
            self.evicted_inlines = None;
            self.auto_band.clear();
            self.places.take();
            std::panic::resume_unwind(panic);
        }
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn layout_pass_once_inner(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        incremental: bool,
    ) -> &FragmentTree {
        self.boxes.clear_subgrid_names();
        self.shaped_view = None;
        self.evicted_inlines = None;
        self.print_dead_text = 0;
        self.places.take();
        self.fragments.invalidate_child_index();
        let inputs = self.inputs(doc, text);
        let has_same_inputs = self.laid_out_with.as_ref() == Some(&inputs);
        let old_terminal = self.laid_out_with.as_ref().map(|old| old.is_terminal);
        let terminal_changed = old_terminal.is_some_and(|old| old != doc.is_terminal_mode());
        self.laid_out_with = Some(inputs);
        #[cfg(test)]
        PANIC_IN_PASS.with(|flag| {
            if flag.replace(false) {
                panic!("test panic inside a layout pass");
            }
        });
        let viewport = self.page_viewport(doc);
        let viewport_key = (viewport.width, viewport.height);
        let quirks = doc.quirks_mode() == style::context::QuirksMode::Quirks;
        let metadata_changed = form_control_metadata_changed(&self.boxes, doc, Some(&text.fonts));
        let dirty = DirtyNodes::of(doc);
        self.forget_changed_text_records(doc, &dirty);
        let needs_other_boxes = dirty.have_form_control(&self.boxes)
            || dirty.may_move_first_letter()
            || metadata_changed;
        let viewport_size_changed = self.has_laid_out && self.last_viewport != viewport_key;
        let quirks_changed = self.has_laid_out && self.last_quirks != quirks;
        let style_epoch = doc.layout_style_epoch();
        let style_epoch_changed =
            self.has_laid_out && (style_epoch != self.last_style_epoch || terminal_changed);
        let font_generation = text.fonts.generation();
        let font_generation_changed = self.has_laid_out
            && font_generation != self.last_font_generation
            && !text
                .fonts
                .named_families_since(self.last_font_generation)
                .is_some_and(|names| !names.is_empty());
        let auto_changed = self.auto_pending;
        // A scroll that only flips which `auto` boxes skip their contents needs no new boxes:
        // their styles change in place, and layout reuses every cached subtree around them.
        let auto_clean = auto_changed
            && self.has_laid_out
            && !self.auto_boxes_dirty
            && !quirks_changed
            && !style_epoch_changed
            && !font_generation_changed
            && !needs_other_boxes
            && dirty.nodes().is_empty()
            && doc.child_changes().is_none()
            && !doc.damage().contains(Damage::CONSTRUCT_BOX)
            && !doc.damage().contains(Damage::COUNTERS);
        // A box skipped when the boxes were built has no children, so leaving the skip set needs
        // a rebuild, unless its children can be built in place before the restyle.
        let auto_unskips = self.auto_unskips();
        let opens_in_place = auto_clean && auto_unskips && self.boxes.root().is_some() && {
            let nodes: Vec<NodeId> = self
                .auto_skipped_applied
                .difference(&self.auto_skipped)
                .copied()
                .collect();
            nodes.into_iter().all(|node| {
                self.auto_materialized.contains(&node) || self.build_auto_children(doc, text, node)
            })
        };
        let auto_in_place =
            auto_clean && self.boxes.root().is_some() && (!auto_unskips || opens_in_place);
        if auto_clean
            && !auto_unskips
            && self.boxes.root().is_none()
            && self.restyle_auto_islands(doc)
        {
            self.last_style_epoch = style_epoch;
            self.last_font_generation = font_generation;
            return &self.fragments;
        }
        let mut needs_boxes = needs_other_boxes
            || quirks_changed
            || !self.has_laid_out
            || style_epoch_changed
            || self.auto_boxes_dirty
            || (auto_changed && !auto_in_place)
            || self.boxes.root().is_none();
        // New children ask for new boxes too, but it is known where those go. All other damage of
        // that kind can be anywhere.
        let changes = doc.child_changes().filter(|_| !needs_boxes);
        let has_known_changes = changes.is_some();
        if !has_known_changes {
            needs_boxes |= doc.damage().contains(Damage::CONSTRUCT_BOX)
                || doc.damage().contains(Damage::COUNTERS);
        }
        let mut patched = false;
        if !needs_boxes || has_known_changes {
            self.boxes.rename_texts(doc.replaced_texts());
            let can_stay =
                incremental && has_same_inputs && !font_generation_changed && !auto_changed;
            let changes = changes.unwrap_or(&[]);
            if can_stay {
                match self.lay_out_in_place(doc, text, &dirty, changes) {
                    InPlaceOutcome::Done => return &self.fragments,
                    InPlaceOutcome::Patched => patched = true,
                    InPlaceOutcome::Refused => {}
                }
            }
            // A refusal after the attempt patched boxes needs all of them built again.
            let changed = std::mem::take(&mut self.in_place_changed);
            needs_boxes |= changed && !patched;
        }
        if !needs_boxes && has_known_changes && !patched && doc.child_changes_make_boxes() {
            needs_boxes = true;
        }
        let mut added_text = self.added_text();
        let page_scroll = self.capture_scroll_offsets();
        let mut reuse_allowed = self.has_laid_out
            && !quirks_changed
            && !style_epoch_changed
            && !font_generation_changed;
        self.cache.begin_pass();
        // The in-place `auto` restyle finds its boxes through the old fragment tree.
        if !needs_boxes && reuse_allowed {
            needs_boxes = !self.restyle_boxes(doc, &dirty, auto_changed);
        }
        let mut prev_fragments = Box::<FragmentTree>::default();
        std::mem::swap(&mut *prev_fragments, &mut self.fragments);
        let width_changed = viewport_size_changed && self.last_viewport.0 != viewport_key.0;
        if reuse_allowed
            && width_changed
            && prev_fragments.len() >= WIDTH_DROP_MIN_FRAGMENTS
            && self.boxes.len() >= WIDTH_DROP_MIN_BOXES
            && !self.has_grid_shell(&prev_fragments)
        {
            // A width change gives width-dependent boxes new constraints, so the old fragments
            // cannot be copied. Drop the tree, its layouts and its rounding state before the new
            // tree takes their memory.
            prev_fragments.clear();
            self.round_backup.release();
            self.cache.drop_layouts();
            reuse_allowed = false;
        } else {
            self.round_backup.restore(&mut prev_fragments);
        }
        if style_epoch_changed || font_generation_changed {
            self.cache.clear();
        }
        if reuse_allowed && viewport_size_changed && prev_fragments.sticky(0).is_some() {
            // Sticky constraints resolve their insets against the viewport scrollport, and a
            // copied subtree does not re-stick a box that clips inside of it.
            self.forget_layouts_around_sticky_boxes();
        }
        if needs_boxes {
            if !self.details_keep && self.has_laid_out {
                self.details_opened.clear();
            }
            reuse_allowed = self.rebuild_boxes(
                doc,
                text,
                metadata_changed,
                reuse_allowed,
                &mut prev_fragments,
            );
        }
        if reuse_allowed {
            prev_fragments.index_for_copies();
            self.fragments.reserve_like(&prev_fragments);
        } else {
            prev_fragments.clear();
            added_text = 0;
        }
        self.last_style_epoch = style_epoch;
        self.last_font_generation = font_generation;
        self.cache_hits = 0;
        self.cache_misses = 0;
        let uses_anchors = self.boxes.uses_anchors();
        let anchors = uses_anchors.then(|| AnchorMap::build(Some(doc), &self.boxes));
        let Some(root_box) = self.boxes.root() else {
            self.has_laid_out = true;
            self.last_viewport = viewport_key;
            self.last_quirks = quirks;
            return &self.fragments;
        };
        let root_style = self.boxes.style(root_box);
        let mode = root_style.map_or(WritingMode::HorizontalTb, |s| s.writing_mode);
        let dir = root_style.map_or(Direction::Ltr, |s| s.direction);
        let mut space =
            ConstraintSpace::for_viewport(viewport.width, viewport.height, mode, dir, quirks);
        space.keep_inline_band = self.layout_keep_band(viewport.height);
        let extent = if self.inline_eviction_disabled {
            None
        } else {
            self.inline_keep_extent
        };
        space.set_keep_inline_extent(extent);
        let mut exclusions = ExclusionSpace::new();
        let first_line_sources =
            crate::fc::inline::first_line::collect_first_line_sources(doc, &self.boxes);
        let has_measured = !self.cache.prepared.is_empty();
        self.cache
            .measures
            .begin_pass(&self.boxes, doc, has_measured);
        self.cache.prepared.begin_pass();
        let (root_frag, copied, hits, misses) = {
            let boxes = &self.boxes;
            let fragments = &mut self.fragments;
            let cache = &mut self.cache;
            let mut ctx = LayoutCtx::new(Some(doc), boxes, text, fragments, cache);
            ctx.first_line_sources = first_line_sources;
            ctx.cache_enabled = reuse_allowed || incremental;
            ctx.has_cell_rows = self.round_grid.is_some();
            if let Some(anchors) = anchors {
                ctx.anchors = OnceCell::from(anchors);
            }
            if reuse_allowed {
                ctx = ctx.with_prev_fragments(&prev_fragments);
            }
            let frag = ctx.layout_child(root_box, &space, &mut exclusions);
            self.first_line_sources = ctx.first_line_sources;
            (frag, ctx.copied, ctx.cache_hits, ctx.cache_misses)
        };
        self.follow_copies(&prev_fragments, copied);
        self.fragments
            .keep_wide_spans(&prev_fragments, |node| doc.links(node).is_some());
        // Reuse copies out of the old tree, so nothing reads it from here on. Rounding allocates,
        // and so do the caller's next steps: keeping the tree would add its size to their peaks.
        prev_fragments.clear();
        self.cache.prepared.end_pass();
        if !self.has_laid_out {
            self.cache.drop_prepared();
        } else if self.boxes.len() > PREPARED_CACHE_BOXES {
            // The prepared content is bounded by its own byte budget; only the stale
            // measurements still go, as they did when the whole cache was dropped here.
            self.cache.drop_stale_measures();
        }
        text.shaper.release_spare();
        self.fragments.drop_undo_log();
        self.fragments.prune_after_pass();
        self.fragments.set_root(root_frag);
        self.fragments.set_viewport(PhysicalSize {
            width: viewport.width,
            height: viewport.height,
        });
        round_grid::round_tree(
            &mut self.fragments,
            &self.boxes,
            self.round_grid.unwrap_or(round_grid::LAYOUT_UNIT),
            &mut self.round_backup,
        );
        self.text_left = self.fragments.text_bytes().saturating_sub(added_text);
        self.restore_scroll_offsets(doc, page_scroll);
        self.cache_hits = hits;
        self.cache_misses = misses;
        self.has_laid_out = true;
        self.last_viewport = viewport_key;
        self.last_quirks = quirks;
        self.shrink_layout_scratch();
        &self.fragments
    }

    /// True when a tall grid container near the root shapes the page shell, so fixed tracks
    /// keep reusing subtrees across a viewport width change.
    fn has_grid_shell(&self, prev: &FragmentTree) -> bool {
        let Some(root) = prev.root() else {
            return false;
        };
        let Some(root_frag) = prev.get(root) else {
            return false;
        };
        let min_height = root_frag.border_rect.height * 0.25;
        let mut stack = [(root, 0u8); 128];
        let mut len = 1usize;
        let mut visited = 0u32;
        while len > 0 && visited < 128 {
            len -= 1;
            let (id, depth) = stack[len];
            visited += 1;
            let Some(frag) = prev.get(id) else {
                continue;
            };
            if frag.border_rect.height < min_height {
                continue;
            }
            if self
                .boxes
                .get(frag.box_id)
                .is_some_and(|node| node.kind == BoxKind::Grid)
            {
                return true;
            }
            if depth >= 6 {
                continue;
            }
            for child in prev.children(id) {
                if len == stack.len() {
                    break;
                }
                stack[len] = (child, depth + 1);
                len += 1;
            }
        }
        false
    }

    /// Build the boxes again, keeping the cached layouts of the old tree when they still hold.
    #[inline(never)]
    fn rebuild_boxes(
        &mut self,
        doc: &Document,
        text: &TextContext,
        metadata_changed: bool,
        mut reuse_allowed: bool,
        prev_fragments: &mut FragmentTree,
    ) -> bool {
        reuse_allowed &= !metadata_changed;
        if !reuse_allowed {
            // Nothing reads the old boxes and fragments any more, as when a web font arrives.
            // Building the new boxes beside them would make this the peak of the load.
            prev_fragments.clear();
            self.boxes = BoxTree::new();
        }
        #[cfg(test)]
        KEPT_FOR_BUILD.set(self.boxes.len() + prev_fragments.len());
        let keep = reuse_allowed;
        if !keep {
            // Nothing will read the old boxes, fragments or layouts, so drop them before the
            // build instead of keeping them beside the new tree.
            prev_fragments.clear();
            self.boxes = BoxTree::new();
            self.cache.clear();
        }
        let new_boxes = build_box_tree_with_skips(
            doc,
            Some(&text.fonts),
            &self.auto_skipped,
            &self.auto_sizes,
            &self.auto_materialized,
            &self.details_opened,
        );
        self.auto_skipped_applied = self.auto_skipped.clone();
        self.auto_pending = false;
        self.auto_boxes_dirty = false;
        if keep {
            self.keep_layouts(&new_boxes, prev_fragments);
        }
        self.boxes = new_boxes;
        reuse_allowed
    }

    /// Give dirty boxes their new styles. Returns whether that is enough, or false if the change
    /// needs other boxes.
    #[inline(never)]
    fn restyle_boxes(
        &mut self,
        doc: &Document,
        dirty: &DirtyNodes<'_>,
        auto_changed: bool,
    ) -> bool {
        if auto_changed {
            self.restyle_auto_boxes(doc);
        }
        if dirty.are_only_texts() {
            // An element around the text can have an equal style at another address by now, and
            // a new style can get the address of its old one.
            self.boxes.clear_computed_style_cache();
            return true;
        }
        let Some(restyled) = sync_dirty_styles(&mut self.boxes, doc) else {
            return false;
        };
        // The hash of a style leaves some values out, so the key of an old layout can still fit a
        // box that has a new style.
        for id in restyled {
            self.cache.forget_prepared_around(&self.boxes, id);
            self.cache.invalidate_box(id);
        }
        true
    }

    /// A line record of a root that holds a changed text is about the old text.
    fn forget_changed_text_records(&mut self, doc: &Document, dirty: &DirtyNodes<'_>) {
        let replaced: FxHashMap<NodeId, NodeId> =
            doc.replaced_texts().map(|(old, new)| (new, old)).collect();
        for &node in dirty.nodes() {
            if !dirty.is_text(node) {
                continue;
            }
            let node = replaced.get(&node).copied().unwrap_or(node);
            let Some(id) = self.fragments.inline_fragments_for_node(node).next() else {
                continue;
            };
            let Some(box_id) = self.fragments.get(id).map(|fragment| fragment.box_id) else {
                continue;
            };
            self.cache.line_records.forget_around(&self.boxes, box_id);
        }
    }

    /// Carry the cached layouts of unchanged boxes over to their ids in `new_boxes`. A subgrid has
    /// to start over, because its line names change when an item before it moves it.
    #[inline(never)]
    fn keep_layouts(&mut self, new_boxes: &BoxTree, fragments: &mut FragmentTree) {
        let kept = KeptBoxes::between(&self.boxes, new_boxes);
        fragments.renumber_boxes(|id| kept.new_id(id));
        self.cache
            .keep_boxes(|id| kept.new_id(id).filter(|&id| !new_boxes.is_subgrid(id)));
        self.forget_layouts_around_changed_text(new_boxes, &kept);
    }

    /// A counter or quote can change generated text far from the restyled element, where every
    /// node is clean. Drop the cached layouts that contain such text, or it keeps its old value.
    fn forget_layouts_around_changed_text(&mut self, new_boxes: &BoxTree, kept: &KeptBoxes) {
        let mut visited = FxHashSet::default();
        for text in self.boxes.changed_generated_text(new_boxes, kept) {
            let mut current = Some(text);
            while let Some(id) = current.filter(|&id| visited.insert(id)) {
                self.cache.invalidate_box(id);
                current = new_boxes.get(id).and_then(|node| node.parent);
            }
        }
    }

    /// Point the cached layouts at the copies that this pass made of their fragments. A probe may
    /// have dropped its copy, and the id can belong to another box by now.
    fn follow_copies(&mut self, old: &FragmentTree, mut copied: Vec<(FragmentId, FragmentId)>) {
        let box_in = |tree: &FragmentTree, id| tree.get(id).map(|fragment| fragment.box_id);
        #[cfg(test)]
        for _ in &copied {
            crate::fragment_visits::visit();
        }
        copied.retain(|&(from, to)| box_in(old, from) == box_in(&self.fragments, to));
        copied.sort_unstable_by_key(|&(from, to)| (from.index(), to.index()));
        let copy_of = |id: FragmentId| {
            let index = copied.partition_point(|&(from, _)| from.index() <= id.index());
            let (from, to) = copied.get(index.checked_sub(1)?).copied()?;
            (from == id).then_some(to)
        };
        self.cache.finish_pass(copy_of);
        self.fragments.keep_copied_layouts(old, copy_of);
    }

    /// A sticky box moves with the viewport, so nothing around it can be a copy of its last layout.
    #[inline(never)]
    fn forget_layouts_around_sticky_boxes(&mut self) {
        let mut stack: Vec<_> = self.boxes.root().into_iter().collect();
        while let Some(id) = stack.pop() {
            let Some(node) = self.boxes.get(id) else {
                continue;
            };
            let position = self.boxes.style_by_id(node.style_id).position;
            if position == crate::style_extract::PositionKind::Sticky {
                let mut current = Some(id);
                while let Some(ancestor) = current {
                    self.cache.forget_layout(ancestor);
                    current = self.boxes.get(ancestor).and_then(|node| node.parent);
                }
            }
            stack.extend(self.boxes.children(id));
        }
    }

    /// The scroll key of the root.
    pub(super) fn root_scroll_key(&self) -> Option<FragmentId> {
        self.fragments.root()
    }

    /// Keep the offsets by node, because a layout gives the fragments other ids. Only a box that
    /// scrolled has one. The stand-in for a box that is gone has no place, and keeps its offset.
    fn capture_scroll_offsets(&mut self) -> Option<PhysicalPoint> {
        let root = self.root_scroll_key()?;
        let page_scroll = self.scroll.get(root);
        let tree = &self.fragments;
        let placed = self.scroll.offsets().filter_map(|(id, offset)| {
            let fragment = tree.get(id)?;
            let node = fragment.node_id?;
            let is_placed = id == root || fragment.parent.is_some();
            let is_first = tree.fragments_for_node(node).first() == Some(&id);
            (is_placed && is_first).then_some((node, offset))
        });
        for (node, offset) in placed {
            if offset.x != 0.0 || offset.y != 0.0 {
                self.scroll_by_node.insert(node, offset);
            } else {
                self.scroll_by_node.remove(&node);
            }
        }
        Some(page_scroll)
    }

    fn restore_scroll_offsets(&mut self, doc: &Document, page_scroll: Option<PhysicalPoint>) {
        self.scroll = ScrollState::default();
        let mut dropped = Vec::new();
        for (&node, &offset) in &self.scroll_by_node {
            let id = self
                .fragments
                .fragments_for_node(node)
                .first()
                .copied()
                .or_else(|| self.fragments.inline_fragment_for_node(node));
            if let Some(id) = id {
                self.scroll.set(id, offset);
                continue;
            }
            if !node_connected_to_document(doc, node) {
                dropped.push(node);
                continue;
            }
            let id = self.fragments.alloc_fragment(FragmentInit::new(
                BoxId::NO_BOX,
                Some(node),
                PhysicalRect::default(),
            ));
            self.scroll.set(id, offset);
        }
        for node in dropped {
            self.scroll_by_node.remove(&node);
        }
        if let (Some(root), Some(page_scroll)) = (self.root_scroll_key(), page_scroll) {
            self.scroll.set(root, page_scroll);
        }
    }

    fn layout_keep_band(&self, viewport_height: f32) -> (f32, f32) {
        if self.inline_eviction_disabled {
            return (f32::NEG_INFINITY, f32::INFINITY);
        }
        let vh = viewport_height.max(1.0);
        (-2.0 * vh, 3.0 * vh)
    }
}
