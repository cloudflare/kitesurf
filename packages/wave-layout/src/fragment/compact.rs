// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Taking the lines from text again, and winning back the space of what no fragment needs any more.
//! Fragments keep their ids, so everything that refers to one stays right.

use std::mem::size_of_val;

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use wave_dom::NodeId;

use super::{
    follow, Fragment, FragmentGlyph, FragmentInit, FragmentPayload, FragmentTree, LineBox,
    LineItem, PartialLines, NO_RARE,
};
use crate::geometry::PhysicalRect;
use crate::round_grid::RoundBackup;
use crate::{BoxId, FragmentId};

type Replaced = FxHashMap<FragmentId, Option<FragmentId>>;

fn inline_piece(item: &LineItem) -> Option<(NodeId, PhysicalRect)> {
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
        let live: usize = self
            .alloc_order
            .iter()
            .filter(|id| !self.replaced.contains_key(id))
            .filter_map(|&id| self.get(id))
            .filter_map(|fragment| match fragment.payload() {
                FragmentPayload::LineRange { len, .. } => Some(len as usize),
                _ => None,
            })
            .sum();
        self.lines.len() > live.saturating_mul(2).saturating_add(1024)
    }

    /// The size of all lines, their items and glyphs. Those that no fragment has any more count, as
    /// they take the same space until `compact` runs.
    pub fn text_bytes(&self) -> usize {
        size_of_val(self.lines.as_slice())
            + size_of_val(self.line_items.as_slice())
            + size_of_val(self.shaped_glyphs.as_slice())
    }

    /// Take the lines from the text of `id`, which leaves what a layout makes of text far from the
    /// screen: a box for each line of an inline element, and a count. Returns the new payload.
    pub(crate) fn evict_text(&mut self, id: FragmentId) -> FragmentPayload {
        let Some(text) = self.get(id).copied() else {
            return FragmentPayload::None;
        };
        let lines = self.lines_for(&text);
        let partial = self
            .evicted_layouts
            .get(&id)
            .and_then(|layout| layout.partial);
        let line_count = partial.map_or_else(
            || u32::try_from(lines.len()).unwrap_or(u32::MAX),
            |partial| partial.line_count,
        );
        let payload = FragmentPayload::EvictedInline { line_count };
        let ends = lines.iter().map(|line| line.rect.y + line.rect.height);
        let lines_end = ends.fold(0.0, f32::max);
        let items = lines.iter().flat_map(|line| self.line_items(line));
        let pieces: Vec<_> = items.filter_map(inline_piece).collect();
        // A table cell places its content by this when only the rest of its row changes. It asks
        // before it moves the lines.
        if let Some(layout) = self.evicted_layouts.get_mut(&id) {
            if layout.partial.is_none() {
                layout.lines_end = lines_end - layout.shift.1;
            }
            layout.partial = None;
        }
        for (node, rect) in pieces {
            self.add_stand_in(id, text.box_id, node, rect);
        }
        if let Some(text) = self.get_mut(id) {
            text.set_payload(payload);
        }
        self.has_evicted = true;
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
        let lines = self.lines.get(range_start..range_end)?.to_vec();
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
        let base_item = u32::try_from(self.line_items.len()).ok()?;
        let base_glyph = u32::try_from(self.shaped_glyphs.len()).ok()?;
        let mut out_lines: Vec<LineBox> = Vec::with_capacity(kept);
        let mut out_items: Vec<LineItem> = Vec::new();
        let mut out_glyphs: Vec<FragmentGlyph> = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let bottom = line.rect.y + line.rect.height;
            let reaches = bottom >= band.0 && line.rect.y <= band.1;
            if index != 0 && index != max_index && !reaches {
                continue;
            }
            let before_items = out_items.len();
            let item_start = base_item.checked_add(u32::try_from(before_items).ok()?)?;
            for item in self.line_items(line) {
                let mut item = item.clone();
                if let LineItem::TextRun {
                    glyph_start,
                    glyph_len,
                    ..
                } = &mut item
                {
                    let glyphs_start = *glyph_start as usize;
                    let glyphs_end = glyphs_start.saturating_add(*glyph_len as usize);
                    let glyphs = self
                        .shaped_glyphs
                        .get(glyphs_start..glyphs_end)
                        .unwrap_or(&[]);
                    *glyph_start = base_glyph.checked_add(u32::try_from(out_glyphs.len()).ok()?)?;
                    *glyph_len = u32::try_from(glyphs.len()).ok()?;
                    out_glyphs.extend_from_slice(glyphs);
                }
                out_items.push(item);
            }
            let mut copied = *line;
            copied.item_start = item_start;
            copied.item_len = u32::try_from(out_items.len().checked_sub(before_items)?).ok()?;
            out_lines.push(copied);
        }
        let new_start = u32::try_from(self.lines.len()).ok()?;
        let new_len = u32::try_from(out_lines.len()).ok()?;
        self.lines.extend_from_slice(&out_lines);
        self.line_items.extend_from_slice(&out_items);
        self.shaped_glyphs.extend_from_slice(&out_glyphs);
        if let Some(fragment) = self.get_mut(id) {
            fragment.set_payload(FragmentPayload::LineRange {
                start: new_start,
                len: new_len,
            });
        }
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
        for (&id, flow) in &old.flows {
            #[cfg(test)]
            crate::fragment_visits::visit();
            if let Some(copy) = copy_of(id) {
                self.flows.insert(copy, flow.clone());
            }
        }
        for (&id, layout) in &old.evicted_layouts {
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
            }
        }
    }

    /// Free the fragments that reshaping took out of the tree, and move the rest of the lines and
    /// cold fields together. Returns the freed ids. No `FragmentMark` stays valid.
    pub(crate) fn compact(&mut self, backup: &mut RoundBackup) -> FxHashSet<FragmentId> {
        let replaced = std::mem::take(&mut self.replaced);
        self.settle_lookups(&replaced);
        for &id in replaced.keys() {
            self.free_replaced(id);
            backup.forget(id);
        }
        self.alloc_order.retain(|id| !replaced.contains_key(id));
        self.drop_undo_log();
        self.move_rare_together();
        self.move_lines_together(backup);
        replaced.into_keys().collect()
    }

    fn settle_lookups(&mut self, replaced: &Replaced) {
        let settle = |id: &mut FragmentId| {
            let current = follow(replaced, *id);
            *id = current.unwrap_or(*id);
            current.is_some()
        };
        self.inline_node_fragment.retain(|_, id| settle(id));
        self.letter_fragments.retain(|_, id| settle(id));
        self.inline_node_extra.retain(|_, ids| {
            ids.retain(settle);
            !ids.is_empty()
        });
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
    }

    /// The maps must not keep anything for the id, because another fragment gets it next.
    /// Reshaping already took the fragment out of the others.
    fn free_replaced(&mut self, id: FragmentId) {
        self.collapsed_margins.remove(&id);
        self.subgrid_baselines.remove(&id);
        self.ruby_extents.remove(&id);
        self.inline_bottom_gaps.remove(&id);
        self.pending_oofs.remove(&id);
        self.left_floats.remove(&id);
        self.checked_columns.remove(&id);
        self.flows.remove(&id);
        self.fragments.free(id.index());
    }

    /// All fragments of the page have their cold fields in one list, so these move within it. A
    /// second list would add its size at the time when the least memory is left.
    fn move_rare_together(&mut self) {
        let ids = self.alloc_order.iter();
        let used = ids.filter_map(|&id| Some((self.get(id)?.rare_idx, id)));
        let mut used: Vec<_> = used.filter(|&(slot, _)| slot != NO_RARE).collect();
        used.sort_unstable_by_key(|&(slot, _)| slot);
        // Fragments with the same data share a record, and have to share it afterwards too. Whoever
        // owned a recent record can be gone, so new fragments start with records of their own.
        let (mut len, mut last) = (0, None);
        for &(old, id) in &used {
            if last.replace(old) != Some(old) {
                self.rare[len] = self.rare[old as usize];
                len += 1;
            }
            if let Some(fragment) = self.get_mut(id) {
                fragment.rare_idx = len as u32 - 1;
            }
        }
        self.rare.truncate(len);
        self.recent_rare.clear();
    }

    /// Few lines are left when this runs, so a copy of them is small, and the old lists give back
    /// what they grew to.
    fn move_lines_together(&mut self, backup: &mut RoundBackup) {
        let mut moved = Self::new();
        for index in 0..self.alloc_order.len() {
            let id = self.alloc_order[index];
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

    fn copy_lines_to(&self, payload: FragmentPayload, to: &mut Self) -> FragmentPayload {
        let FragmentPayload::LineRange { start, len } = payload else {
            return payload;
        };
        let range = start as usize..(start as usize).saturating_add(len as usize);
        let lines = self.lines.get(range).unwrap_or(&[]).iter();
        let lines = lines.map(|line| self.copy_items_to(line, to));
        let lines: SmallVec<[LineBox; 4]> = lines.collect();
        let (start, len) = to.push_lines(lines);
        FragmentPayload::LineRange { start, len }
    }

    fn copy_items_to(&self, line: &LineBox, to: &mut Self) -> LineBox {
        let items = self.line_items(line).iter();
        let items = items.map(|item| self.copy_glyphs_to(item, to));
        let items: SmallVec<[LineItem; 4]> = items.collect();
        let (item_start, item_len) = to.push_line_items(&items);
        LineBox {
            item_start,
            item_len,
            ..*line
        }
    }

    fn copy_glyphs_to(&self, item: &LineItem, to: &mut Self) -> LineItem {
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
