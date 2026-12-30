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
            let line_items = &mut self.line_items;
            if let Some(lines) = self.lines.get_mut(start, len as usize) {
                for line in lines {
                    line.rect.x += dx;
                    line.rect.y += dy;
                    if let Some(items) = line_items.get_mut(line.item_start, line.item_len as usize)
                    {
                        for item in items {
                            shift_line_item(item, dx, dy);
                        }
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
        let start = self.line_items.push_span(items);
        (start, u32_len(items.len()))
    }
    pub fn line_items(&self, line: &LineBox) -> &[LineItem] {
        self.line_items.get(line.item_start, line.item_len as usize)
    }
    /// Copy the items of `line` to the item table, moved by `(dx, dy)`.
    pub fn copy_line_items_shifted(&mut self, line: &LineBox, dx: f32, dy: f32) -> (u32, u32) {
        let src_len = line.item_len as usize;
        if src_len == 0 {
            return (u32_len(self.line_items.len()), 0);
        }
        let src = self.line_items.get(line.item_start, src_len);
        if src.len() != src_len {
            return (u32_len(self.line_items.len()), 0);
        }
        let mut shifted: Vec<LineItem> = src.to_vec();
        for item in &mut shifted {
            shift_line_item(item, dx, dy);
        }
        let start = self.line_items.push_span(&shifted);
        (start, u32_len(src_len))
    }
    /// Move the lines of a range and their items in place by `(dx, dy)`.
    pub fn shift_line_range(&mut self, start: u32, len: u32, dx: f32, dy: f32) {
        let items = &mut self.line_items;
        let Some(lines) = self.lines.get_mut(start, len as usize) else {
            return;
        };
        for line in lines {
            line.rect.x += dx;
            line.rect.y += dy;
            if let Some(line_items) = items.get_mut(line.item_start, line.item_len as usize) {
                for item in line_items {
                    shift_line_item(item, dx, dy);
                }
            }
        }
    }
    /// Record the extra inline fragments of the lines in a range for `fragment`.
    pub fn register_inline_extras_in_lines(&mut self, start: u32, len: u32, fragment: FragmentId) {
        for offset in 0..len {
            let Some(index) = start.checked_add(offset) else {
                break;
            };
            let Some(line) = self.lines.get(index, 1).first().copied() else {
                continue;
            };
            for item_offset in 0..line.item_len {
                let Some(item_index) = line.item_start.checked_add(item_offset) else {
                    break;
                };
                let node = match self.line_items.get(item_index, 1).first() {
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
    pub fn push_lines<I>(&mut self, lines: I) -> (u32, u32)
    where
        I: IntoIterator<Item = LineBox, IntoIter: ExactSizeIterator>,
    {
        let lines = lines.into_iter();
        self.lines
            .push_span_with(lines.len(), |out| out.extend(lines))
    }
    pub fn lines_for(&self, frag: &Fragment) -> &[LineBox] {
        match frag.payload() {
            FragmentPayload::LineRange { start, len } => self.lines.get(start, len as usize),
            _ => &[],
        }
    }
    /// Counts the changes to the line payloads of the tree, which a reshape bumps.
    pub fn line_epoch(&self) -> u32 {
        self.line_epoch
    }
    pub fn push_glyphs(&mut self, glyphs: &[FragmentGlyph]) -> (u32, u32) {
        let start = self.shaped_glyphs.push_span(glyphs);
        (start, u32_len(glyphs.len()))
    }
    /// See [`SpanArena::join`](super::span_arena::SpanArena::join).
    pub(crate) fn join_glyphs(&mut self, first: (u32, u32), second: (u32, u32)) -> Option<u32> {
        self.shaped_glyphs.join(first, second)
    }
    pub fn push_shaped_glyphs(&mut self, glyphs: &[ShapedGlyph], is_vertical: bool) -> (u32, u32) {
        let start = self
            .shaped_glyphs
            .push_span_with(glyphs.len(), |out| {
                out.extend(glyphs.iter().map(|glyph| FragmentGlyph {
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
            })
            .0;
        (start, u32_len(glyphs.len()))
    }
    pub fn glyphs(&self) -> super::SpanView<'_, FragmentGlyph> {
        self.shaped_glyphs.view()
    }
    pub fn shift_glyph_clusters(&mut self, start: u32, len: u32, offset: u32) {
        for glyph in self
            .shaped_glyphs
            .get_mut(start, len as usize)
            .unwrap_or_default()
        {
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
