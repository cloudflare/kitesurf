// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Taking the lines from text again, and winning back the space of what no fragment needs any more.
//! Fragments keep their ids, so everything that refers to one stays right.

use std::mem::{size_of, size_of_val};

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use wave_dom::NodeId;

use super::{
    follow, needs_stand_in, u32_len, Fragment, FragmentGlyph, FragmentInit, FragmentMark,
    FragmentPayload, FragmentTree, LineBox, LineItem, SlotKind, PartialLines, NO_RARE,
};
use crate::geometry::PhysicalRect;
use crate::round_grid::RoundBackup;
use crate::{BoxId, DenseBits, FragmentId};

type Replaced = FxHashMap<FragmentId, Option<FragmentId>>;

/// The line, item and glyph vectors of a compacted tree, sized once so they never grow in steps.
struct MovedLines {
    lines: Vec<LineBox>,
    line_items: Vec<LineItem>,
    shaped_glyphs: Vec<FragmentGlyph>,
}

impl MovedLines {
    fn with_capacity(counts: [usize; 3]) -> Self {
        Self {
            lines: Vec::with_capacity(counts[0]),
            line_items: Vec::with_capacity(counts[1]),
            shaped_glyphs: Vec::with_capacity(counts[2]),
        }
    }

    fn push_glyphs(&mut self, glyphs: &[FragmentGlyph]) -> (u32, u32) {
        let start = self.shaped_glyphs.len();
        self.shaped_glyphs.extend_from_slice(glyphs);
        (u32_len(start), u32_len(self.shaped_glyphs.len() - start))
    }
}

fn inline_piece(item: &LineItem) -> Option<(NodeId, PhysicalRect)> {
    if !needs_stand_in(item) {
        return None;
    }
    match item {
        LineItem::InlineBoxDecoration {
            node_id: Some(node),
            rect,
            ..
        } => Some((*node, *rect)),
        _ => None,
    }
}

impl FragmentTree {
    /// Whether line storage holds many more lines than fragments still point at. Column splits
    /// copy the rest of a block into a new range and leave the old one behind.
    pub(crate) fn has_dead_lines(&self) -> bool {
        let key = (
            self.lines.len(),
            self.alloc_order.len(),
            self.replaced.len(),
            self.line_epoch,
        );
        if self.dead_lines_key.get() == key {
            return self.dead_lines.get();
        }
        let has_dead = self.scan_dead_lines();
        self.dead_lines_key.set(key);
        self.dead_lines.set(has_dead);
        has_dead
    }

    /// Count the lines that the fragments still in the tree point at.
    fn scan_dead_lines(&self) -> bool {
        let total = self.lines.len();
        let limit = |live: usize| live.saturating_mul(2).saturating_add(1024);
        let has_replaced = !self.replaced.is_empty();
        let mut live = 0usize;
        for &id in &self.alloc_order {
            if has_replaced && self.replaced.contains_key(&id) {
                continue;
            }
            let Some(fragment) = self.get(id) else {
                continue;
            };
            if let FragmentPayload::LineRange { len, .. } = fragment.payload() {
                live += len as usize;
                if total <= limit(live) {
                    return false;
                }
            }
        }
        total > limit(live)
    }

    /// The size of all lines, their items and glyphs. Those that no fragment has any more count, as
    /// they take the same space until `compact` runs.
    pub fn text_bytes(&self) -> usize {
        size_of_val(self.lines.as_slice())
            + size_of_val(self.line_items.as_slice())
            + size_of_val(self.shaped_glyphs.as_slice())
    }

    /// Give back the room the line vectors grew for. A drop compacts and shrinks on its own.
    pub fn shrink_text(&mut self) {
        self.lines.shrink_to_fit();
        self.line_items.shrink_to_fit();
        self.shaped_glyphs.shrink_to_fit();
    }

    /// The bytes the lines, their items and glyphs hold, and the room their vectors take.
    pub fn text_capacity(&self) -> (usize, usize) {
        let cap = self.lines.capacity() * size_of::<LineBox>()
            + self.line_items.capacity() * size_of::<LineItem>()
            + self.shaped_glyphs.capacity() * size_of::<FragmentGlyph>();
        (self.text_bytes(), cap)
    }

    /// Take the lines from the text of `id`, which leaves what a layout makes of text far from the
    /// screen: a box for each line of an inline element, and a count. Returns the new payload.
    pub(crate) fn evict_text(&mut self, id: FragmentId) -> FragmentPayload {
        let Some(text) = self.get(id).copied() else {
            return FragmentPayload::None;
        };
        let lines = self.lines_for(&text);
        let partial = self.partial_lines.get(&id).copied();
        let line_count = partial.map_or_else(
            || u32::try_from(lines.len()).unwrap_or(u32::MAX),
            |partial| partial.line_count,
        );
        let payload = FragmentPayload::EvictedInline { line_count };
        let ends = lines.iter().map(|line| line.rect.y + line.rect.height);
        let lines_end = ends.fold(0.0, f32::max);
        let items = lines.iter().flat_map(|line| self.line_items(line));
        let pieces: SmallVec<[(NodeId, PhysicalRect); 4]> =
            items.filter_map(inline_piece).collect();
        if partial.is_none() && self.in_columns(id) {
            let layout = self.evicted_layouts.get(id);
            let vertical = layout.is_some_and(|layout| layout.space.writing_mode.is_vertical());
            let shift = self.evicted_shift(id).unwrap_or_default();
            let rows: Box<[(f32, f32)]> = lines
                .iter()
                .map(|line| {
                    let (at, size) = if vertical {
                        (line.rect.x, line.rect.width)
                    } else {
                        (line.rect.y, line.rect.height)
                    };
                    let start = at - if vertical { shift.0 } else { shift.1 };
                    (start, start + size)
                })
                .collect();
            if !rows.is_empty() {
                self.evicted_lines.insert(id, rows);
            }
        }
        // A table cell places its content by this when only the rest of its row changes. It asks
        // before it moves the lines.
        if partial.is_none() {
            let shift_y = self.evicted_shift(id).map_or(0.0, |shift| shift.1);
            if let Some(layout) = self.evicted_layouts.get_mut(id) {
                layout.lines_end = lines_end - shift_y;
            }
        }
        self.partial_lines.remove(&id);
        for (node, rect) in pieces {
            self.add_stand_in(id, text.box_id, node, rect);
        }
        if let Some(text) = self.get_mut(id) {
            text.set_payload(payload);
        }
        self.has_evicted = true;
        self.line_epoch = self.line_epoch.wrapping_add(1);
        payload
    }

    fn add_stand_in(&mut self, text: FragmentId, box_id: BoxId, node: NodeId, rect: PhysicalRect) {
        let piece = self.alloc_fragment(FragmentInit::new(box_id, Some(node), rect));
        if let Some(piece) = self.get_mut(piece) {
            piece.parent = Some(text);
        }
    }

    /// Keep the lines of `id` that reach `band` and the first and last ones, so its first line
    /// and its end stay. Returns the kept band and all lines, or None when every line stays.
    pub(crate) fn trim_lines_to_band(
        &mut self,
        id: FragmentId,
        band: (f32, f32),
    ) -> Option<PartialLines> {
        let fragment = *self.get(id)?;
        let FragmentPayload::LineRange { start, len } = fragment.payload() else {
            return None;
        };
        let range_start = start as usize;
        let range_end = range_start.checked_add(len as usize)?;
        let lines = self.lines.get(range_start..range_end)?;
        if lines.is_empty() {
            return None;
        }
        let total = u32::try_from(lines.len()).ok()?;
        let (mut max_index, mut max_bottom, mut kept) = (0usize, f32::NEG_INFINITY, 0usize);
        for (index, line) in lines.iter().enumerate() {
            let bottom = line.rect.y + line.rect.height;
            if bottom > max_bottom {
                (max_index, max_bottom) = (index, bottom);
            }
            if index == 0 || (bottom >= band.0 && line.rect.y <= band.1) {
                kept += 1;
            }
        }
        let max_in_band = max_bottom >= band.0 && lines[max_index].rect.y <= band.1;
        if max_index != 0 && !max_in_band {
            kept += 1;
        }
        if kept == lines.len() {
            return None;
        }
        let lines = self.lines.get_mut(range_start..range_end)?;
        let mut write = 0usize;
        for read in 0..lines.len() {
            let line = lines[read];
            let bottom = line.rect.y + line.rect.height;
            let reaches = bottom >= band.0 && line.rect.y <= band.1;
            if read != 0 && read != max_index && !reaches {
                continue;
            }
            if write != read {
                lines[write] = line;
            }
            write += 1;
        }
        let new_len = u32::try_from(write).ok()?;
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_payload(FragmentPayload::LineRange {
                start,
                len: new_len,
            });
        }
        self.line_epoch = self.line_epoch.wrapping_add(1);
        Some(PartialLines {
            keep_top: band.0,
            keep_bottom: band.1,
            line_count: total,
        })
    }

    /// Take over the space of text that was copied with its lines. If a container moved only one of
    /// the two, how far is not known here, and the copy keeps its lines until the next layout.
    pub(crate) fn keep_copied_layouts(
        &mut self,
        old: &Self,
        copy_of: impl Fn(FragmentId) -> Option<FragmentId>,
    ) {
        for (id, flow) in old.flows.iter() {
            #[cfg(test)]
            crate::fragment_visits::visit();
            if let Some(copy) = copy_of(id) {
                self.flows.insert(copy, flow.clone());
            }
        }
        for (id, layout) in old.evicted_layouts.iter() {
            #[cfg(test)]
            crate::fragment_visits::visit();
            let (Some(from), Some(copy)) = (old.get(id), copy_of(id)) else {
                continue;
            };
            let is_same_text = self.get(copy).is_some_and(|to| {
                matches!(to.payload(), FragmentPayload::LineRange { .. })
                    && to.has_moved_content() == from.has_moved_content()
            });
            if is_same_text {
                self.evicted_layouts.insert(copy, layout.clone());
                self.set_evicted_shift(copy, old.evicted_shift(id).unwrap_or_default());
                if let Some(&partial) = old.partial_lines.get(&id) {
                    self.partial_lines.insert(copy, partial);
                }
                if let Some(lines) = old.evicted_lines.get(&id) {
                    self.evicted_lines.insert(copy, lines.clone());
                }
            }
        }
    }

    /// Free the fragments that reshaping took out of the tree, and move the rest of the lines and
    /// cold fields together. Returns the freed ids. No `FragmentMark` stays valid.
    pub(crate) fn compact(&mut self, backup: &mut RoundBackup) -> FxHashSet<FragmentId> {
        let mut move_lines = self.line_epoch != self.lines_epoch || self.has_dead_lines();
        let mut moved_rare = self.rare_changed.is_some();
        let replaced = std::mem::take(&mut self.replaced);
        let mut gone = DenseBits::default();
        for &id in replaced.keys() {
            gone.insert(id.index());
        }
        self.line_epoch = self.line_epoch.wrapping_add(1);
        self.drop_undo_log();
        self.freed_boxes.clear();
        // One pass over the allocation order drops the gone ids and collects the line-bearing ones.
        let mut line_ids = Vec::new();
        let mut order = std::mem::take(&mut self.alloc_order);
        order.retain(|&id| {
            if gone.contains(id.index()) {
                return false;
            }
            let has_lines = self
                .get(id)
                .is_some_and(|f| matches!(f.payload(), FragmentPayload::LineRange { .. }));
            if has_lines {
                line_ids.push(id);
            }
            true
        });
        self.alloc_order = order;
        let freed = if replaced.is_empty() {
            FxHashSet::default()
        } else {
            // Moving the lines and the cold fields changes no child link or ink box, so the child
            // index stays right once the slots of the freed fragments are cleared.
            self.note_paint_stale(replaced.keys().copied());
            let mut index = self.child_index.take();
            if let Some(index) = index.as_mut() {
                index.forget(replaced.keys().copied());
            }
            self.settle_lookups(&replaced, &gone);
            for &id in replaced.keys() {
                if let Some(fragment) = self.get(id) {
                    move_lines |= matches!(fragment.payload(), FragmentPayload::LineRange { .. });
                    moved_rare |= fragment.rare_idx != NO_RARE;
                }
                self.free_replaced(id);
                backup.forget(id);
            }
            if moved_rare {
                self.move_rare_together();
            }
            if let Some(index) = index {
                self.child_index = std::cell::OnceCell::from(index);
            }
            replaced.into_keys().collect()
        };
        if move_lines {
            self.move_lines_together(&line_ids, backup);
        } else {
            self.shrink_text();
        }
        self.lines_epoch = self.line_epoch;
        // Shrinking the whole tree rehashes every map, so only do it when many fragments went.
        if freed.len() * 4 >= self.alloc_order.len().max(1) {
            self.shrink_to_fit();
        }
        freed
    }

    /// The boxes of the fragments that the last compact freed, for the layout cache.
    pub(crate) fn take_freed_boxes(&mut self) -> Vec<BoxId> {
        std::mem::take(&mut self.freed_boxes)
    }

    /// Append to `out` the fragments with lines that `mark` did not cover, and `root` if it has any.
    pub(crate) fn lined_fragments_since(
        &self,
        mark: &FragmentMark,
        root: FragmentId,
        out: &mut Vec<FragmentId>,
    ) {
        let start = mark.alloc_order.min(self.alloc_order.len());
        let has_lines = |id: FragmentId| {
            !self.replaced.contains_key(&id)
                && self
                    .get(id)
                    .is_some_and(|f| matches!(f.payload(), FragmentPayload::LineRange { .. }))
        };
        let new = self.alloc_order[start..]
            .iter()
            .copied()
            .filter(|&id| has_lines(id));
        out.extend(new);
        if has_lines(root) && !self.is_detached(root) {
            out.push(root);
        }
    }

    fn settle_lookups(&mut self, replaced: &Replaced, gone: &DenseBits) {
        let settle = |id: &mut FragmentId| {
            if !gone.contains(id.index()) {
                return true;
            }
            let current = follow(replaced, *id);
            *id = current.unwrap_or(*id);
            current.is_some()
        };
        self.node_fragments
            .retain(SlotKind::Inline, |id| settle(id));
        self.letter_fragments.retain(|_, id| settle(id));
        let mut extra_changed = false;
        self.inline_node_extra.retain(|_, ids| {
            ids.retain(|id| {
                let before = *id;
                let kept = settle(id);
                extra_changed |= !kept || *id != before;
                kept
            });
            !ids.is_empty()
        });
        if extra_changed {
            self.inline_extra_seen.clear();
            for (&node, ids) in &self.inline_node_extra {
                for &id in ids {
                    self.inline_extra_seen.insert((node, id));
                }
            }
        }
        self.split_parts.retain(|_, ids| {
            ids.retain(settle);
            !ids.is_empty()
        });
        // A list that lost a fragment goes, and then its box is laid out again. Without an origin a
        // box would count from the one that is being laid out.
        self.pending_oofs.retain(|_, pending| {
            let mut origins = pending.iter_mut().filter_map(|left| left.origin.as_mut());
            origins.all(settle)
        });
        let around = |id: Option<FragmentId>| id.and_then(|id| follow(replaced, id));
        for sticky in &mut self.sticky_constraints {
            sticky.containing_block_fragment = around(sticky.containing_block_fragment);
            sticky.scroll_container_fragment = around(sticky.scroll_container_fragment);
        }
        for record in self.extras.values_mut() {
            // Without its anchor a box stays put, as another fragment can get the id next.
            let link = record.anchor_link.take();
            record.anchor_link = link.and_then(|(id, axes)| Some((around(Some(id))?, axes)));
        }
    }

    /// The maps must not keep anything for the id, because another fragment gets it next.
    /// Reshaping already took the fragment out of the others.
    fn free_replaced(&mut self, id: FragmentId) {
        if let Some(fragment) = self.get(id) {
            self.freed_boxes.push(fragment.box_id);
        }
        self.drop_extras(id);
        self.pending_oofs.remove(&id);
        self.left_floats.remove(&id);
        self.flows.remove(id);
        self.evicted_shifts.remove(&id);
        self.freed_blocks.remove(&id);
        self.thawed_blocks.remove(&id);
        self.fragments.free(id.index());
    }

    /// All fragments of the page have their cold fields in one list, so these move within it. A
    /// second list would add its size at the time when the least memory is left.
    fn move_rare_together(&mut self) {
        let old_len = self.rare.len();
        if old_len == 0 {
            return;
        }
        let mut remap = vec![u32::MAX; old_len];
        let mut order: Vec<u32> = Vec::new();
        for index in 0..self.alloc_order.len() {
            let id = self.alloc_order[index];
            let Some(old) = self.get(id).map(|fragment| fragment.rare_idx) else {
                continue;
            };
            if old == NO_RARE {
                continue;
            }
            let slot = remap[old as usize];
            let new = if slot == u32::MAX {
                let new = u32_len(order.len());
                remap[old as usize] = new;
                order.push(old);
                new
            } else {
                slot
            };
            if let Some(fragment) = self.get_mut(id) {
                fragment.rare_idx = new;
            }
        }
        // Fragments with the same data share a record, and have to share it afterwards too. Whoever
        // owned a recent record can be gone, so new fragments start with records of their own.
        let mut rare = Vec::with_capacity(order.len());
        for old in order {
            rare.push(self.rare[old as usize]);
        }
        self.rare = rare;
        self.rare_index.clear();
        self.rare_index.shrink_to_fit();
        self.rare_changed = None;
    }

    /// Few lines are left when this runs, so a copy of them is small, and the old lists give back
    /// what they grew to.
    fn move_lines_together(&mut self, line_ids: &[FragmentId], backup: &mut RoundBackup) {
        let mut counts = [0usize; 3];
        for &id in line_ids {
            let Some(old) = self.get(id).map(Fragment::payload) else {
                continue;
            };
            self.count_lines(old, &mut counts);
            if let Some(unrounded) = backup.payload(id) {
                if unrounded != old {
                    self.count_lines(unrounded, &mut counts);
                }
            }
        }
        if counts[0] == self.lines.len()
            && counts[1] == self.line_items.len()
            && counts[2] == self.shaped_glyphs.len()
        {
            self.shrink_text();
            return;
        }
        let mut moved = MovedLines::with_capacity(counts);
        for &id in line_ids {
            let Some(old) = self.get(id).map(Fragment::payload) else {
                continue;
            };
            let new = self.copy_lines_to(old, &mut moved);
            if let Some(fragment) = self.get_mut(id) {
                fragment.set_payload(new);
            }
            // Rounding to a grid of cells can have moved the lines. It then keeps both, and the
            // next pass starts from the old ones.
            if let Some(unrounded) = backup.payload(id) {
                let is_shared = unrounded == old;
                let kept = (!is_shared).then(|| self.copy_lines_to(unrounded, &mut moved));
                backup.set_payload(id, kept.unwrap_or(new));
            }
        }
        self.lines = moved.lines;
        self.line_items = moved.line_items;
        self.shaped_glyphs = moved.shaped_glyphs;
    }

    fn count_lines(&self, payload: FragmentPayload, counts: &mut [usize; 3]) {
        let FragmentPayload::LineRange { start, len } = payload else {
            return;
        };
        let range = start as usize..(start as usize).saturating_add(len as usize);
        let Some(lines) = self.lines.get(range) else {
            return;
        };
        counts[0] += lines.len();
        for line in lines {
            let items = self.line_items(line);
            counts[1] += items.len();
            for item in items {
                if let LineItem::TextRun { glyph_len, .. } = item {
                    counts[2] += *glyph_len as usize;
                }
            }
        }
    }

    fn copy_lines_to(&self, payload: FragmentPayload, to: &mut MovedLines) -> FragmentPayload {
        let FragmentPayload::LineRange { start, len } = payload else {
            return payload;
        };
        let range = start as usize..(start as usize).saturating_add(len as usize);
        let lines = self.lines.get(range).unwrap_or(&[]);
        let new_start = to.lines.len();
        for line in lines {
            let item_start = to.line_items.len();
            for item in self.line_items(line) {
                let copied = self.copy_glyphs_to(item, to);
                to.line_items.push(copied);
            }
            let item_len = to.line_items.len() - item_start;
            to.lines.push(LineBox {
                item_start: u32_len(item_start),
                item_len: u32_len(item_len),
                ..*line
            });
        }
        let new_len = to.lines.len() - new_start;
        FragmentPayload::LineRange {
            start: u32_len(new_start),
            len: u32_len(new_len),
        }
    }

    fn copy_glyphs_to(&self, item: &LineItem, to: &mut MovedLines) -> LineItem {
        let mut item = item.clone();
        if let LineItem::TextRun {
            glyph_start,
            glyph_len,
            ..
        } = &mut item
        {
            let start = *glyph_start as usize;
            let range = start..start.saturating_add(*glyph_len as usize);
            let glyphs = self.shaped_glyphs.get(range).unwrap_or(&[]);
            (*glyph_start, *glyph_len) = to.push_glyphs(glyphs);
        }
        item
    }

    #[cfg(test)]
    pub(crate) fn table_sizes(&self) -> [usize; 8] {
        [
            self.fragments.len(),
            self.alloc_order.len(),
            self.replaced.len(),
            self.inline_log.len(),
            self.rare.len(),
            self.lines.len(),
            self.line_items.len(),
            self.shaped_glyphs.len(),
        ]
    }
}
