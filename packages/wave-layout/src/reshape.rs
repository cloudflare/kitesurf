// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reshaping evicted inline text back into lines for the current view.

use rustc_hash::FxHashSet;

use wave_dom::Document;
use wave_text::TextContext;

use crate::band::{reshape_band_for, BandFrame, EvictedWalk, NearSink, ALL_ROWS};
use crate::context::ConstraintSpace;
use crate::evict::{EvictedInlines, ReshapeCandidate, TextView};
use crate::fragment::{Fragment, FragmentPayload};
use crate::geometry::{PhysicalSize, WritingMode};
use crate::round_grid;
use crate::BoxId;
use crate::FragmentId;
use crate::LayoutEngine;

/// Viewports of height and lines past which a horizontal inline root is giant.
const GIANT_MIN_VIEWPORTS: f32 = 4.0;
const GIANT_MIN_LINES: usize = 256;

impl LayoutEngine {
    /// Re-shape evicted inline blocks that intersect the current visible band. Finding them visits
    /// every fragment of the page, so frames of the same view look only once.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn ensure_visible_inline_shaped(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
    ) -> usize {
        self.ensure_visible_inline_shaped_inner(doc, text)
    }

    fn ensure_visible_inline_shaped_inner(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
    ) -> usize {
        let _calcs = self.calcs.enter();
        let view = TextView {
            scroll: self.scroll.clone(),
            keep_extent: self.inline_keep_extent,
            is_eviction_disabled: self.inline_eviction_disabled,
        };
        if self.shaped_view.as_ref() == Some(&view) {
            return 0;
        }
        self.materialize_freed_in_band(doc, text);
        let cached = self.evicted_inlines.take();
        let mut reuse = None;
        let mut total_reshaped = 0usize;
        if let Some(mut cache) = cached {
            let mut candidates = Vec::new();
            let mut cut_columns = FxHashSet::default();
            self.collect_cached_candidates(&mut cache, &mut cut_columns, &mut candidates);
            if candidates.is_empty() {
                self.evicted_inlines = Some(cache);
                self.shaped_view = Some(view);
                return 0;
            }
            self.shaped_view = None;
            let (reshaped, is_valid, pending) =
                self.reshape_candidates(doc, text, candidates, &mut cache);
            if is_valid && !pending {
                self.evicted_inlines = Some(cache);
                self.shaped_view = Some(view);
                return reshaped;
            }
            if reshaped == 0 {
                return 0;
            }
            total_reshaped = reshaped;
            reuse = Some(cache);
        }
        let mut cut_columns = FxHashSet::default();
        let mut candidates = Vec::new();
        let mut cache = self.collect_tree_evicted(reuse, &mut cut_columns, &mut candidates);
        if candidates.is_empty() {
            self.evicted_inlines = Some(cache);
            self.shaped_view = Some(view);
            return total_reshaped;
        }
        self.shaped_view = None;
        let (reshaped, is_valid, pending) =
            self.reshape_candidates(doc, text, candidates, &mut cache);
        if is_valid && !pending {
            self.evicted_inlines = Some(cache);
            self.shaped_view = Some(view);
        }
        total_reshaped + reshaped
    }

    /// Reshape the candidates of one view, updating `cache` when the reshapes only changed their
    /// own subtrees. The bools say whether the cache holds and whether anything near it is left.
    fn reshape_candidates(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        candidates: Vec<ReshapeCandidate>,
        cache: &mut EvictedInlines,
    ) -> (usize, bool, bool) {
        let mut reshaped = 0usize;
        let mut removed: FxHashSet<FragmentId> = FxHashSet::default();
        let mut is_valid = true;
        let mut pending = false;
        let mut old_ids: Vec<FragmentId> = Vec::new();
        let mut partials: Vec<(FragmentId, BandFrame, bool)> = Vec::new();
        let mut stack: Vec<(FragmentId, BandFrame, bool)> = Vec::with_capacity(64);
        for candidate in candidates {
            // Reshaping a paragraph lays out the inline blocks in it again. Reshaping their old
            // fragments too would point their text at fragments that are no longer in the tree.
            if self.fragments.is_detached(candidate.id) {
                removed.insert(candidate.id);
                continue;
            }
            let old_id = self.fragments.text_owner(candidate.id);
            let is_incremental = is_valid && candidate.cacheable && old_id == candidate.id;
            let old_rect = self
                .fragments
                .get(old_id)
                .map(|fragment| fragment.border_rect);
            if is_incremental {
                self.collect_subtree_ids(old_id, &mut old_ids);
            }
            let abs_y = candidate.frame.y - candidate.frame.scroll;
            if !self.reshape_evicted_inline(doc, text, candidate.id, abs_y, candidate.band) {
                pending = true;
                continue;
            }
            reshaped += 1;
            if !is_incremental {
                is_valid = false;
                continue;
            }
            let new_rect = self
                .fragments
                .get(old_id)
                .map(|fragment| fragment.border_rect);
            if new_rect != old_rect {
                is_valid = false;
                continue;
            }
            removed.extend(old_ids.iter().copied());
            self.add_subtree_evicted(
                cache,
                old_id,
                candidate.frame,
                candidate.is_complex,
                &mut stack,
                &mut pending,
            );
            if let Some(fragment) = self.fragments.get(old_id) {
                if self.partial_lines(old_id, fragment).is_some() {
                    partials.push((old_id, candidate.frame, candidate.is_complex));
                }
            }
        }
        if is_valid {
            cache.remove_ids(&removed);
            for (id, frame, is_complex) in partials {
                if self.fragments.get(id).is_none() {
                    continue;
                }
                self.insert_evicted(cache, id, frame, is_complex);
            }
        }
        (reshaped, is_valid, pending)
    }

    /// Fill `ids` with the subtree of `root`, including `root`.
    fn collect_subtree_ids(&self, root: FragmentId, ids: &mut Vec<FragmentId>) {
        ids.clear();
        ids.push(root);
        let mut index = 0;
        while index < ids.len() {
            let id = ids[index];
            index += 1;
            for child in self.fragments.children(id) {
                ids.push(child);
            }
        }
    }

    /// Record the evicted inlines that a reshape left in `old_id`, in the candidate's frame.
    fn add_subtree_evicted(
        &mut self,
        cache: &mut EvictedInlines,
        old_id: FragmentId,
        frame: BandFrame,
        is_complex: bool,
        stack: &mut Vec<(FragmentId, BandFrame, bool)>,
        pending: &mut bool,
    ) {
        let Some(fragment) = self.fragments.get(old_id) else {
            return;
        };
        let is_root = Some(old_id) == self.fragments.root();
        let inside = if is_complex || is_root {
            self.band_frame_inside(old_id, fragment, frame)
        } else {
            frame
        };
        if self.record_evicted_fragment(cache, old_id, fragment, frame, is_complex) {
            *pending = true;
        }
        stack.clear();
        for child in self.fragments.children(old_id) {
            stack.push((child, inside, is_complex));
        }
        stack.reverse();
        if stack.is_empty() {
            return;
        }
        let mut walk = EvictedWalk {
            engine: self,
            cache,
            sink: NearSink::Pending(pending),
        };
        self.visit_frames_with_stack(stack, &mut walk);
    }

    /// Re-shape the evicted text around `id` and nothing else on the page. The outermost evicted
    /// fragment is the one to lay out, since only that gives the inline blocks in it their size.
    pub fn ensure_inline_shaped(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: FragmentId,
    ) -> bool {
        let _calcs = self.calcs.enter();
        self.shaped_view = None;
        self.evicted_inlines = None;
        if self.ensure_columns_shaped(doc, text, id) {
            return true;
        }
        if self.fragments.is_detached(id) {
            return false;
        }
        let mut path = Vec::new();
        let (mut top, mut current) = (0.0f32, Some(id));
        while let Some(step) = current {
            #[cfg(test)]
            crate::lookup_steps::record();
            let Some(fragment) = self.fragments.get(step).copied() else {
                break;
            };
            top += fragment.border_rect.y;
            path.push((step, fragment));
            current = fragment.parent;
        }
        let is_evicted = |(id, fragment): &(FragmentId, Fragment)| {
            matches!(fragment.payload(), FragmentPayload::EvictedInline { .. })
                || (matches!(fragment.payload(), FragmentPayload::LineRange { .. })
                    && self.fragments.partial_lines(*id).is_some())
        };
        let Some(outermost) = path.iter().rposition(is_evicted) else {
            return false;
        };
        let mut outer = self.root_frame();
        for (step, fragment) in path[outermost + 1..].iter().rev() {
            let frame = self.band_frame_at(*step, fragment, outer);
            outer = self.band_frame_inside(*step, fragment, frame);
        }
        let (target, fragment) = path[outermost];
        let frame = self.band_frame_at(target, &fragment, outer);
        let abs_y = frame.y - frame.scroll;
        let extent = (top, top + path[0].1.border_rect.height.max(1.0));
        let disabled = self.inline_eviction_disabled;
        let band = reshape_band_for(frame.band, Some(extent), frame.scroll, disabled);
        self.reshape_evicted_inline(doc, text, target, abs_y, band)
    }

    /// Shape all text in the columns around `id` if they cut evicted text. A cut goes between two
    /// lines, so until there are lines every box after it can be off by the height of one.
    pub fn ensure_columns_shaped(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: FragmentId,
    ) -> bool {
        let _calcs = self.calcs.enter();
        if !self.fragments.has_evicted() {
            return false;
        }
        let Some(columns) = self.outermost_columns(id) else {
            return false;
        };
        let is_first_look = self.fragments.note_checked_columns(columns);
        is_first_look
            && self.cuts_evicted_text(columns)
            && self.reshape_evicted_inline(doc, text, columns, 0.0, ALL_ROWS)
    }

    /// The columns that have to be laid out again for a cut in them to move. There are none inside
    /// evicted text, which has to come first because it gives an inline block its width.
    pub(super) fn outermost_columns(&self, id: FragmentId) -> Option<FragmentId> {
        let mut found = None;
        let mut current = Some(id);
        while let Some(id) = current {
            let fragment = self.fragments.get(id)?;
            match fragment.payload() {
                FragmentPayload::Columns(_) => found = Some(id),
                FragmentPayload::EvictedInline { .. } => found = None,
                _ => {}
            }
            current = fragment.parent;
        }
        found
    }

    fn cuts_evicted_text(&self, columns: FragmentId) -> bool {
        let mut stack = vec![columns];
        while let Some(id) = stack.pop() {
            #[cfg(test)]
            crate::lookup_steps::record();
            let Some(fragment) = self.fragments.get(id) else {
                continue;
            };
            let is_evicted = matches!(fragment.payload(), FragmentPayload::EvictedInline { .. });
            if is_evicted && self.is_cut(fragment) {
                return true;
            }
            stack.extend(self.fragments.children(id));
        }
        false
    }

    /// Whether columns put the box of `fragment` in several places. A box without a node does not
    /// tell, and counts as cut in columns: laying them out again is right for whole boxes too.
    pub(super) fn is_cut(&self, fragment: &Fragment) -> bool {
        if let Some(node) = fragment.node_id {
            return self.fragments.fragments_for_node(node).len() > 1;
        }
        let parent = fragment.parent.and_then(|id| self.fragments.get(id));
        parent.is_some_and(|parent| {
            matches!(parent.payload(), FragmentPayload::Columns(_)) || self.is_cut(parent)
        })
    }

    pub(super) fn unrounded_content_size(&self, id: FragmentId) -> Option<PhysicalSize> {
        let fragment = self.fragments.get(id)?;
        let rect = self
            .round_backup
            .unrounded_rect(&self.fragments, id)
            .unwrap_or(fragment.border_rect);
        let (border, padding) = self.round_backup.unrounded_edges(id).unwrap_or((
            fragment.border(&self.fragments),
            fragment.padding(&self.fragments),
        ));
        let width = rect.width - border.left - border.right - padding.left - padding.right;
        let height = rect.height - border.top - border.bottom - padding.top - padding.bottom;
        Some(PhysicalSize {
            width: width.max(0.0),
            height: height.max(0.0),
        })
    }

    pub(super) fn cumulative_origins(&self, id: FragmentId) -> (f32, f32, f32, f32) {
        let mut chain = Vec::new();
        let mut current = Some(id);
        while let Some(fragment_id) = current {
            let Some(fragment) = self.fragments.get(fragment_id) else {
                break;
            };
            chain.push(fragment_id);
            current = fragment.parent;
        }
        let (mut ux, mut uy, mut rx, mut ry) = (0.0, 0.0, 0.0, 0.0);
        for fragment_id in chain.into_iter().rev() {
            let Some(fragment) = self.fragments.get(fragment_id) else {
                continue;
            };
            let rect = self
                .round_backup
                .unrounded_rect(&self.fragments, fragment_id)
                .unwrap_or(fragment.border_rect);
            ux += rect.x;
            uy += rect.y;
            rx += fragment.border_rect.x;
            ry += fragment.border_rect.y;
        }
        (ux, uy, rx, ry)
    }

    /// Lay the evicted text of `id` out again, in the space it had. Its box stays as its container
    /// left it, which can have stretched it or moved the text in it.
    fn reshape_evicted_inline(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: FragmentId,
        abs_y: f32,
        band: (f32, f32),
    ) -> bool {
        let old_id = self.fragments.text_owner(id);
        let Some(fragment) = self.fragments.get(old_id).copied() else {
            return false;
        };
        self.shaped_view = None;
        self.evicted_inlines = None;
        let backup = &self.round_backup;
        let mut rect = backup
            .unrounded_rect(&self.fragments, old_id)
            .unwrap_or(fragment.border_rect);
        let edges = backup.unrounded_edges(old_id);
        let parent_origin = fragment.parent.map_or((0.0, 0.0, 0.0, 0.0), |parent| {
            self.cumulative_origins(parent)
        });
        // A sticky box keeps its lines in a child, which holds the space they were laid out in.
        let layout_id = match self.fragments.evicted_layout(old_id) {
            Some(_) => old_id,
            None => self.fragments.text_fragment(old_id).unwrap_or(old_id),
        };
        let layout = self.fragments.evicted_layout(layout_id);
        let shift = self.fragments.evicted_shift(layout_id).unwrap_or_default();
        let space = layout.map(|layout| ConstraintSpace::clone(&layout.space));
        let Some(mut space) = space.or_else(|| self.space_of_cut_text(doc, old_id)) else {
            return false;
        };
        let Some(box_id) = self.evicted_text_box(fragment.box_id) else {
            return false;
        };
        let writing_mode = space.writing_mode;
        space.keep_inline_band = (
            band.0.min(abs_y - 1.0),
            band.1.max(abs_y + rect.height + 1.0),
        );
        space.abs_block_y = abs_y;
        self.forget_places_around(old_id);
        let before = self.fragments.mark();
        let bytes_before = self.fragments.text_bytes();
        let (new_id, _) = self.lay_out_alone(doc, text, box_id, &space);
        // A box that is not there gives an empty fragment, which must not replace lines.
        let had_lines = matches!(
            fragment.payload(),
            FragmentPayload::EvictedInline { line_count } if line_count > 0
        );
        if had_lines && self.is_empty_fragment(new_id) {
            self.fragments.drop_stand_ins(&before);
            self.fragments.release();
            return false;
        }
        if box_id != fragment.box_id {
            if let Some(slot) = self.fragments.get_mut(old_id) {
                slot.box_id = box_id;
            }
        }
        // Where columns cut their text depends on its lines, and so does their height.
        // Evicted text has the height of its lines already.
        let is_columns = matches!(fragment.payload(), FragmentPayload::Columns(_));
        if let Some(new) = self.fragments.get(new_id).filter(|_| is_columns) {
            (rect.width, rect.height) = (new.border_rect.width, new.border_rect.height);
        }
        self.fragments.shift_content(new_id, shift);
        self.fragments.replace_fragment_content(old_id, new_id);
        self.fragments.drop_stand_ins(&before);
        self.fragments.release();
        self.trim_giant_inline(old_id, abs_y, band, rect.height, writing_mode);
        self.fragments
            .lined_fragments_since(&before, old_id, &mut self.shaped_text);
        let thawed = self.fragments.text_bytes().saturating_sub(bytes_before);
        self.largest_thaw = self.largest_thaw.max(thawed);
        if is_columns {
            self.far_state = None;
            self.largest_thaw = 0;
        }
        if let Some((border, padding)) = edges {
            self.fragments.set_border(old_id, border);
            self.fragments.set_padding(old_id, padding);
        }
        round_grid::round_subtree(
            &mut self.fragments,
            &self.boxes,
            self.round_grid.unwrap_or(round_grid::LAYOUT_UNIT),
            &mut self.round_backup,
            old_id,
            rect,
            parent_origin,
        );
        self.forget_places_around(old_id);
        self.release_prepared_inlines();
        text.shaper.release_spare();
        true
    }

    /// The box to lay evicted text out with.
    fn evicted_text_box(&self, box_id: BoxId) -> Option<BoxId> {
        self.boxes.get(box_id).map(|_| box_id)
    }

    /// Whether `id` is the fragment of a box that was not there: no payload, lines or children.
    fn is_empty_fragment(&self, id: FragmentId) -> bool {
        let Some(fragment) = self.fragments.get(id) else {
            return true;
        };
        matches!(fragment.payload(), FragmentPayload::None)
            && fragment.first_child.is_none()
            && self.fragments.lines_for(fragment).is_empty()
    }

    /// Keep only the lines near the screen of a giant inline root whose box starts near it, so a
    /// tall paragraph does not hold every line of its text.
    fn trim_giant_inline(
        &mut self,
        id: FragmentId,
        abs_y: f32,
        band: (f32, f32),
        height: f32,
        mode: WritingMode,
    ) {
        if self.inline_eviction_disabled {
            self.fragments.set_partial_lines(id, None);
            return;
        }
        let vh = self.last_viewport.1.max(1.0);
        let is_giant = !mode.is_vertical()
            && height > GIANT_MIN_VIEWPORTS * vh
            && self.fragments.evicted_layout(id).is_some()
            && self.outermost_columns(id).is_none();
        let line_count = if is_giant {
            self.fragments
                .get(id)
                .map_or(0, |fragment| self.fragments.lines_for(fragment).len())
        } else {
            0
        };
        if line_count <= GIANT_MIN_LINES {
            self.fragments.set_partial_lines(id, None);
            return;
        }
        let margin = 0.5 * vh;
        let keep_band = (band.0 - abs_y - margin, band.1 - abs_y + margin);
        match self.fragments.trim_lines_to_band(id, keep_band) {
            Some(partial) => self.fragments.set_partial_lines(id, Some(partial)),
            None => self.fragments.set_partial_lines(id, None),
        }
    }
}
