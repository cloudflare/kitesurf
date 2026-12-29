// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Storage and shifting of lines, glyphs and the records their payloads index.

use wave_text::shape::ShapedGlyph;

use super::{
    ColumnInfo, DetailedGridInfo, Fragment, FragmentGlyph, FragmentPayload, FragmentTree, LineBox,
    LineItem, StickyConstraint, FLAG_CONTENT_MOVED,
};
use crate::FragmentId;

/// Grow a vector of lines, items or glyphs in quarter steps of its length, so that a long page
/// does not hold twice the room of the text it has.
fn grow_text<T>(buf: &mut Vec<T>, extra: usize) {
    let need = buf.len() + extra;
    if need <= buf.capacity() {
        return;
    }
    let step = (buf.len() / 4).max(1024);
    buf.reserve_exact((buf.capacity() + step).max(need) - buf.len());
}

impl FragmentTree {
    pub fn shift_lines_and_items(
        &mut self,
        frag_id: FragmentId,
        delta: f32,
        mode: crate::geometry::WritingMode,
    ) {
        if delta.abs() < 1e-6 {
            return;
        }
        let (dx, dy) =
            match mode {
                crate::geometry::WritingMode::HorizontalTb => (0.0, delta),
                crate::geometry::WritingMode::VerticalRl
                | crate::geometry::WritingMode::SidewaysRl => (-delta, 0.0),
                crate::geometry::WritingMode::VerticalLr
                | crate::geometry::WritingMode::SidewaysLr => (delta, 0.0),
            };
        let Some(fragment) = self.get_mut(frag_id) else {
            return;
        };
        fragment.set_flag(FLAG_CONTENT_MOVED, true);
        if self.evicted_layouts.contains_key(frag_id) {
            let (x, y) = self.evicted_shift(frag_id).unwrap_or_default();
            self.set_evicted_shift(frag_id, (x + dx, y + dy));
        }
        self.shift_content(frag_id, (dx, dy));
    }

    /// Move the lines and the children of `id` within it. The text child of a sticky box is as
    /// large as the box, so only the lines in it move.
    pub(crate) fn shift_content(&mut self, id: FragmentId, (dx, dy): (f32, f32)) {
        let text = self.text_fragment(id);
        let payload = text.and_then(|text| self.get(text)).map(Fragment::payload);
        if let Some(FragmentPayload::LineRange { start, len }) = payload {
            let start = start as usize;
            let end = start.saturating_add(len as usize).min(self.lines.len());
            for line_index in start..end {
                if let Some(line) = self.lines.get_mut(line_index) {
                    line.rect.x += dx;
                    line.rect.y += dy;
                    let item_start = line.item_start as usize;
                    let item_end = item_start
                        .saturating_add(line.item_len as usize)
                        .min(self.line_items.len());
                    let items = self.line_items.get_mut(item_start..item_end);
                    for item in items.into_iter().flatten() {
                        shift_line_item(item, dx, dy);
                    }
                }
            }
        }
        let mut child = self.get(id).and_then(|f| f.first_child);
        while let Some(child_id) = child {
            let next = self.get(child_id).and_then(|f| f.next_sibling);
            let moved = self.get_mut(child_id).filter(|_| text != Some(child_id));
            if let Some(child_frag) = moved {
                child_frag.border_rect.x += dx;
                child_frag.border_rect.y += dy;
            }
            child = next;
        }
    }

    pub fn push_line_items(&mut self, items: &[LineItem]) -> (u32, u32) {
        let start_index = self.line_items.len();
        let start = u32_len(start_index);
        grow_text(&mut self.line_items, items.len());
        self.line_items.extend_from_slice(items);
        (start, u32_len(self.line_items.len() - start_index))
    }
    pub fn line_items(&self, line: &LineBox) -> &[LineItem] {
        let start = line.item_start as usize;
        let Some(end) = start.checked_add(line.item_len as usize) else {
            return &[];
        };
        self.line_items.get(start..end).unwrap_or(&[])
    }
    /// Copy the items of `line` to the item table, moved by `(dx, dy)`.
    pub fn copy_line_items_shifted(&mut self, line: &LineBox, dx: f32, dy: f32) -> (u32, u32) {
        let src_start = line.item_start as usize;
        let src_len = line.item_len as usize;
        let start = self.line_items.len();
        if src_start
            .checked_add(src_len)
            .is_some_and(|end| end <= self.line_items.len())
        {
            grow_text(&mut self.line_items, src_len);
            self.line_items
                .extend_from_within(src_start..src_start + src_len);
            for item in &mut self.line_items[start..] {
                shift_line_item(item, dx, dy);
            }
        }
        (u32_len(start), u32_len(self.line_items.len() - start))
    }
    /// Move the lines of a range and their items in place by `(dx, dy)`.
    pub fn shift_line_range(&mut self, start: u32, len: u32, dx: f32, dy: f32) {
        let start = start as usize;
        let Some(end) = start.checked_add(len as usize) else {
            return;
        };
        let Some(lines) = self.lines.get_mut(start..end) else {
            return;
        };
        let items = &mut self.line_items;
        for line in lines {
            line.rect.x += dx;
            line.rect.y += dy;
            let item_start = line.item_start as usize;
            let Some(item_end) = item_start.checked_add(line.item_len as usize) else {
                continue;
            };
            let Some(items) = items.get_mut(item_start..item_end) else {
                continue;
            };
            for item in items {
                shift_line_item(item, dx, dy);
            }
        }
    }
    /// Record the extra inline fragments of the lines in a range for `fragment`.
    pub fn register_inline_extras_in_lines(&mut self, start: u32, len: u32, fragment: FragmentId) {
        let start = start as usize;
        let Some(end) = start.checked_add(len as usize) else {
            return;
        };
        for index in start..end {
            let Some(line) = self.lines.get(index).copied() else {
                continue;
            };
            let item_start = line.item_start as usize;
            let Some(item_end) = item_start.checked_add(line.item_len as usize) else {
                continue;
            };
            for item_index in item_start..item_end {
                let node = match self.line_items.get(item_index) {
                    Some(LineItem::TextRun {
                        node_id: Some(node),
                        ..
                    })
                    | Some(LineItem::InlineBoxDecoration {
                        node_id: Some(node),
                        ..
                    }) => *node,
                    _ => continue,
                };
                self.register_inline_node_extra(node, fragment);
            }
        }
    }
    pub fn push_lines(&mut self, lines: impl IntoIterator<Item = LineBox>) -> (u32, u32) {
        let start_index = self.lines.len();
        let start = u32_len(start_index);
        let mut lines = lines.into_iter();
        grow_text(&mut self.lines, lines.size_hint().0);
        self.lines.extend(&mut lines);
        (start, u32_len(self.lines.len() - start_index))
    }
    pub fn lines_for(&self, frag: &Fragment) -> &[LineBox] {
        match frag.payload() {
            FragmentPayload::LineRange { start, len } => {
                let start = start as usize;
                let Some(end) = start.checked_add(len as usize) else {
                    return &[];
                };
                self.lines.get(start..end).unwrap_or(&[])
            }
            _ => &[],
        }
    }
    pub fn push_glyphs(&mut self, glyphs: &[FragmentGlyph]) -> (u32, u32) {
        let start_index = self.shaped_glyphs.len();
        let start = u32_len(start_index);
        grow_text(&mut self.shaped_glyphs, glyphs.len());
        self.shaped_glyphs.extend_from_slice(glyphs);
        (start, u32_len(self.shaped_glyphs.len() - start_index))
    }
    pub fn push_shaped_glyphs(&mut self, glyphs: &[ShapedGlyph], is_vertical: bool) -> (u32, u32) {
        let start_index = self.shaped_glyphs.len();
        let start = u32_len(start_index);
        grow_text(&mut self.shaped_glyphs, glyphs.len());
        self.shaped_glyphs
            .extend(glyphs.iter().map(|glyph| FragmentGlyph {
                glyph_id: glyph.glyph_id,
                cluster: glyph.cluster,
                advance: if is_vertical {
                    glyph.y_advance
                } else {
                    glyph.x_advance
                },
                x_offset: glyph.x_offset,
                y_offset: glyph.y_offset,
            }));
        (start, u32_len(self.shaped_glyphs.len() - start_index))
    }
    pub fn glyphs(&self) -> &[FragmentGlyph] {
        &self.shaped_glyphs
    }
    pub fn shift_glyph_clusters(&mut self, start: u32, len: u32, offset: u32) {
        let start = start as usize;
        let end = start.saturating_add(len as usize);
        for glyph in self.shaped_glyphs.get_mut(start..end).unwrap_or_default() {
            glyph.cluster = glyph.cluster.saturating_add(offset);
        }
    }
    pub fn push_sticky(&mut self, s: StickyConstraint) -> u32 {
        let Ok(index) = u32::try_from(self.sticky_constraints.len()) else {
            return u32::MAX;
        };
        self.sticky_constraints.push(s);
        index
    }
    pub fn sticky(&self, idx: u32) -> Option<&StickyConstraint> {
        self.sticky_constraints.get(idx as usize)
    }
    pub(crate) fn set_sticky(&mut self, idx: u32, constraint: StickyConstraint) {
        if let Some(slot) = self.sticky_constraints.get_mut(idx as usize) {
            *slot = constraint;
        }
    }
    pub fn push_grid_info(&mut self, info: DetailedGridInfo) -> u32 {
        let Ok(index) = u32::try_from(self.grid_infos.len()) else {
            return u32::MAX;
        };
        self.grid_infos.push(info);
        index
    }
    pub fn grid_info(&self, idx: u32) -> Option<&DetailedGridInfo> {
        self.grid_infos.get(idx as usize)
    }
    pub fn push_column_info(&mut self, info: ColumnInfo) -> u32 {
        let Ok(index) = u32::try_from(self.column_infos.len()) else {
            return u32::MAX;
        };
        self.column_infos.push(info);
        index
    }
    pub fn column_info(&self, idx: u32) -> Option<&ColumnInfo> {
        self.column_infos.get(idx as usize)
    }
}

pub(super) fn u32_len(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

pub(crate) fn shift_line_item(item: &mut LineItem, dx: f32, dy: f32) {
    match item {
        LineItem::TextRun { x, y, .. } => {
            *x += dx;
            *y += dy;
        }
        LineItem::InlineBoxDecoration { rect, .. } => {
            rect.x += dx;
            rect.y += dy;
        }
        LineItem::AtomicBox { x, y, .. } => {
            *x += dx;
            *y += dy;
        }
    }
}
