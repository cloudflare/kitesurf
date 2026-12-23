// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Overflow and scroll answers read from the sweep's records, beside the old FragmentTree answers.

use smallvec::SmallVec;
use wave_dom::Document;

use super::read::{RecordPiece, RecordView};
use super::record::{
    BlockRecord, ParagraphRecord, NO_RECORD, RECORD_ATOMIC, RECORD_CUT, RECORD_DEAD, RECORD_ISLAND,
    RECORD_POSITIONED,
};
use crate::fragment::FragmentTree;
use crate::FragmentId;
use super::styles::Styles;
use super::walk::Records;
use crate::box_builder::{is_replaced_tag, shows_alt_text};
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::query;
use crate::style_extract::{FloatSide, LengthPctAuto, OverflowMode, PositionKind};

#[derive(Clone, Copy)]
struct Facts {
    border: PhysicalEdges,
    padding: PhysicalEdges,
    overflow_x: OverflowMode,
    overflow_y: OverflowMode,
    clips_paint: bool,
    contain_cb: bool,
    direction: Direction,
    position: PositionKind,
    float: FloatSide,
    margin: [LengthPctAuto; 4],
    inset: [LengthPctAuto; 4],
    transform: Option<[f32; 6]>,
    origin: [f32; 2],
}

/// Overflow and scroll queries over the sweep's block records.
pub(crate) struct ScrollView<'a> {
    doc: &'a Document,
    records: &'a Records,
    view: RecordView<'a>,
    styles: Styles<'a>,
}

fn refused(block: &BlockRecord) -> bool {
    block.flags & (RECORD_ISLAND | RECORD_CUT | RECORD_DEAD) != 0
}

impl ScrollView<'_> {
    fn live_fragment(&self, piece: RecordPiece) -> Option<(FragmentId, &FragmentTree)> {
        let block = self.records.blocks.get(piece.0)?;
        if block.flags & (RECORD_ISLAND | RECORD_CUT) == 0 {
            return None;
        }
        let tree = self.view.old_fragments()?;
        let id = self.view.old_fragment(piece)?;
        Some((id, tree))
    }

    fn paragraph_ink(
        &self,
        content_x: f32,
        content_w: f32,
        index: u32,
        paragraph: &ParagraphRecord,
    ) -> PhysicalRect {
        match self.records.paragraph_overflow(index) {
            Some(overflow) => PhysicalRect {
                x: content_x + overflow.ink.x,
                y: paragraph.y + overflow.ink.y,
                width: overflow.ink.width,
                height: overflow.ink.height,
            },
            None => PhysicalRect {
                x: content_x,
                y: paragraph.y,
                width: content_w,
                height: paragraph.height,
            },
        }
    }

    fn paragraph_scroll(&self, content_w: f32, index: u32, paragraph: &ParagraphRecord) -> (f32, f32) {
        match self.records.paragraph_overflow(index) {
            Some(overflow) => (
                overflow.scroll.x + overflow.scroll.width,
                overflow.scroll.y + overflow.scroll.height,
            ),
            None => (content_w, paragraph.height),
        }
    }
}

fn overflow_bfc(mode: OverflowMode) -> bool {
    matches!(
        mode,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    )
}

fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = (
        (a.x + a.width).max(b.x + b.width),
        (a.y + a.height).max(b.y + b.height),
    );
    PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    }
}

fn shift_of(facts: &Facts, inline: f32, block: Option<f32>) -> (f32, f32) {
    if facts.position != PositionKind::Relative {
        return (0.0, 0.0);
    }
    let [top, right, bottom, left] = facts.inset;
    let (left, right) = (left.resolve(Some(inline)), right.resolve(Some(inline)));
    let (top, bottom) = (top.resolve(block), bottom.resolve(block));
    let x = match facts.direction {
        Direction::Ltr => left.or(right.map(|value| -value)),
        Direction::Rtl => right.map(|value| -value).or(left),
    }
    .unwrap_or(0.0);
    let y = top.or(bottom.map(|value| -value)).unwrap_or(0.0);
    (x, y)
}

impl<'a> ScrollView<'a> {
    pub(super) fn new(doc: &'a Document, records: &'a Records, view: RecordView<'a>) -> Self {
        Self {
            doc,
            records,
            view,
            styles: Styles::new(doc),
        }
    }

    fn facts(&mut self, id: u32) -> Option<Facts> {
        let block = self.records.blocks.get(id)?;
        let el = self.doc.element(block.node)?;
        let style_id = self.styles.of(el)?;
        let style = &self.styles.get(style_id).style;
        let edges = self.view.edges(RecordPiece(id))?;
        Some(Facts {
            border: edges.border,
            padding: edges.padding,
            overflow_x: style.overflow_x,
            overflow_y: style.overflow_y,
            clips_paint: style.clips_paint_contain(),
            contain_cb: style.has_contain_cb(),
            direction: style.direction,
            position: style.position,
            float: style.float,
            margin: style.margin,
            inset: style.inset,
            transform: style.transform(),
            origin: style.transform_origin_pct(),
        })
    }

    fn is_form_tag(&self, id: u32) -> bool {
        self.records
            .blocks
            .get(id)
            .and_then(|block| self.doc.element(block.node))
            .is_some_and(|el| matches!(&*el.local_name, "input" | "textarea" | "select"))
    }

    /// Some(true) for a simple replaced box, None when the old field text decides its scroll.
    fn replaced(&mut self, id: u32) -> Option<bool> {
        let block = self.records.blocks.get(id)?;
        let el = self.doc.element(block.node)?;
        if !is_replaced_tag(el) || shows_alt_text(self.doc, block.node, el) {
            return Some(false);
        }
        if matches!(&*el.local_name, "input" | "textarea" | "select") {
            return None;
        }
        Some(true)
    }

    fn direct_children(&self, id: u32) -> Option<(SmallVec<[u32; 8]>, SmallVec<[u32; 4]>)> {
        let block = self.records.blocks.get(id)?;
        let end = block.end;
        let mut flow = SmallVec::new();
        let mut positioned = SmallVec::new();
        let mut next = id.saturating_add(1);
        while next < end {
            let child = self.records.blocks.get(next)?;
            if child.flags & RECORD_DEAD != 0 {
                next = child.end;
                continue;
            }
            if child.flags & RECORD_POSITIONED != 0 {
                positioned.push(next);
            } else {
                flow.push(next);
            }
            next = child.end.max(next + 1);
        }
        Some((flow, positioned))
    }

    fn paragraphs(&self, id: u32) -> SmallVec<[(u32, ParagraphRecord); 4]> {
        self.records
            .paragraphs
            .iter()
            .enumerate()
            .filter(|(_, paragraph)| paragraph.block == id)
            .map(|(index, paragraph)| (index as u32, *paragraph))
            .collect()
    }

    /// Whether the old engine lays this block's contents out as lines directly on its box.
    fn inline_mode(&mut self, id: u32) -> Option<bool> {
        let (children, _) = self.direct_children(id)?;
        let has_paragraph = self.records.paragraphs.iter().any(|p| p.block == id);
        let (mut has_block, mut has_atomic, mut has_float) = (false, false, false);
        for child in children {
            let flags = self.records.blocks.get(child)?.flags;
            if flags & RECORD_ATOMIC != 0 {
                has_atomic = true;
                continue;
            }
            let facts = self.facts(child)?;
            if facts.float != FloatSide::None {
                has_float = true;
            } else {
                has_block = true;
            }
        }
        if has_block {
            return Some(false);
        }
        if has_float && (has_paragraph || has_atomic) {
            return None;
        }
        Some(has_paragraph || has_atomic)
    }

    fn is_root_box(&self, block: &BlockRecord) -> bool {
        block.parent == NO_RECORD
            || self
                .doc
                .element(block.node)
                .is_some_and(|el| &*el.local_name == "html")
    }

    fn body_propagates(&mut self, id: u32) -> bool {
        let Some(block) = self.records.blocks.get(id).copied() else {
            return false;
        };
        let Some(el) = self.doc.element(block.node) else {
            return false;
        };
        if &*el.local_name != "body" {
            return false;
        }
        let Some(parent) = self.doc.links(block.node).and_then(|links| links.parent) else {
            return false;
        };
        let Some(parent_el) = self.doc.element(parent) else {
            return false;
        };
        if &*parent_el.local_name != "html" {
            return false;
        }
        let Some(style_id) = self.styles.of(parent_el) else {
            return false;
        };
        let parent_style = &self.styles.get(style_id).style;
        parent_style.overflow_x == OverflowMode::Visible
            && parent_style.overflow_y == OverflowMode::Visible
    }

    fn is_scroll_container(&mut self, id: u32, block: &BlockRecord, facts: &Facts) -> bool {
        overflow_bfc(facts.overflow_x)
            && overflow_bfc(facts.overflow_y)
            && !self.is_root_box(block)
            && !self.body_propagates(id)
    }

    pub(crate) fn clips_overflow(&mut self, piece: RecordPiece) -> Option<bool> {
        if let Some((id, tree)) = self.live_fragment(piece) {
            return tree.get(id).map(|fragment| fragment.clips_overflow());
        }
        let block = *self.records.blocks.get(piece.0)?;
        if refused(&block) {
            return None;
        }
        if self.is_form_tag(piece.0) {
            return None;
        }
        if self.replaced(piece.0)? {
            return Some(false);
        }
        let facts = self.facts(piece.0)?;
        let clips = if self.inline_mode(piece.0)? {
            facts.overflow_x != OverflowMode::Visible
                || facts.overflow_y != OverflowMode::Visible
                || facts.clips_paint
        } else if self.body_propagates(piece.0) {
            facts.clips_paint || facts.contain_cb
        } else {
            facts.overflow_x != OverflowMode::Visible
                || facts.overflow_y != OverflowMode::Visible
                || facts.clips_paint
                || facts.contain_cb
        };
        Some(clips)
    }

    pub(crate) fn is_fixed_position(&mut self, piece: RecordPiece) -> Option<bool> {
        if let Some((id, tree)) = self.live_fragment(piece) {
            return tree.get(id).map(|fragment| fragment.is_fixed_position());
        }
        let block = *self.records.blocks.get(piece.0)?;
        if refused(&block) {
            return None;
        }
        if block.flags & RECORD_POSITIONED == 0 {
            return Some(false);
        }
        let facts = self.facts(piece.0)?;
        if facts.position != PositionKind::Fixed {
            return Some(false);
        }
        let parent = self.records.blocks.get(block.parent)?;
        Some(parent.parent == NO_RECORD)
    }

    fn content_rect(&self, block: &BlockRecord, facts: &Facts) -> (f32, f32) {
        let x = facts.border.left + facts.padding.left;
        let width = (block.width
            - facts.border.left
            - facts.border.right
            - facts.padding.left
            - facts.padding.right)
            .max(0.0);
        (x, width)
    }

    fn ink_unrounded(&mut self, piece: RecordPiece) -> Option<PhysicalRect> {
        if let Some((fragment, tree)) = self.live_fragment(piece) {
            return tree.get(fragment).map(|f| f.ink_overflow(tree));
        }
        let id = piece.0;
        let block = *self.records.blocks.get(id)?;
        if refused(&block) {
            return None;
        }
        if self.is_form_tag(id) {
            return None;
        }
        if self.replaced(id)? {
            return Some(PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: block.width,
                height: block.height,
            });
        }
        let facts = self.facts(id)?;
        if self.is_scroll_container(id, &block, &facts) {
            return Some(PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: block.width,
                height: block.height,
            });
        }
        let border_local = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: block.width,
            height: block.height,
        };
        let mut ink = border_local;
        let (content_x, content_w) = self.content_rect(&block, &facts);
        let paragraphs = self.paragraphs(id);
        for (index, paragraph) in paragraphs {
            let rect = self.paragraph_ink(content_x, content_w, index, &paragraph);
            ink = union_rect(ink, rect);
        }
        let (children, _) = self.direct_children(id)?;
        for child in children {
            let child_block = *self.records.blocks.get(child)?;
            let child_ink = self.ink_unrounded(RecordPiece(child))?;
            let rect = PhysicalRect {
                x: child_block.x + child_ink.x,
                y: child_block.y + child_ink.y,
                width: child_ink.width,
                height: child_ink.height,
            };
            ink = union_rect(ink, rect);
        }
        Some(ink)
    }

    fn parent_content(&self, id: u32, facts: &Facts) -> f32 {
        let block = self.records.blocks.get(id);
        block.map_or(0.0, |block| {
            (block.width
                - facts.border.left
                - facts.border.right
                - facts.padding.left
                - facts.padding.right)
                .max(0.0)
        })
    }

    fn parent_height_basis(&mut self, id: u32, facts: &Facts) -> Option<f32> {
        let block = self.records.blocks.get(id)?;
        let el = self.doc.element(block.node)?;
        let style_id = self.styles.of(el)?;
        let style = &self.styles.get(style_id).style;
        if style.height.is_auto() {
            return None;
        }
        let edges_y =
            facts.border.top + facts.border.bottom + facts.padding.top + facts.padding.bottom;
        Some((block.height - edges_y).max(0.0))
    }

    fn expand_positioned(
        &mut self,
        id: u32,
        scroll: &mut PhysicalSize,
        positioned: &[u32],
    ) -> Option<()> {
        let is_root = self.records.blocks.get(id)?.parent == NO_RECORD;
        for &child in positioned {
            let block = *self.records.blocks.get(child)?;
            let facts = self.facts(child)?;
            let viewport_fixed = facts.position == PositionKind::Fixed && is_root;
            if viewport_fixed {
                continue;
            }
            let clips = self.clips_overflow(RecordPiece(child))?;
            let child_scroll = if clips {
                PhysicalSize {
                    width: block.width,
                    height: block.height,
                }
            } else {
                let scroll = self.scroll_unrounded(RecordPiece(child))?;
                PhysicalSize {
                    width: scroll.width.max(block.width),
                    height: scroll.height.max(block.height),
                }
            };
            let margin = self.view.margin(RecordPiece(child)).unwrap_or_default();
            let (right, bottom) = if let Some(transform) = facts.transform {
                let (ox, oy) = (
                    block.width * facts.origin[0],
                    block.height * facts.origin[1],
                );
                let local = PhysicalRect {
                    x: -ox,
                    y: -oy,
                    width: child_scroll.width + margin.right.max(0.0),
                    height: child_scroll.height + margin.bottom.max(0.0),
                };
                let bbox = query::transform_local_rect(transform, local);
                (
                    (block.x + ox + bbox.x + bbox.width).max(0.0),
                    (block.y + oy + bbox.y + bbox.height).max(0.0),
                )
            } else {
                (
                    (block.x + child_scroll.width + margin.right.max(0.0)).max(0.0),
                    (block.y + child_scroll.height + margin.bottom.max(0.0)).max(0.0),
                )
            };
            if right > scroll.width || bottom > scroll.height {
                scroll.width = scroll.width.max(right);
                scroll.height = scroll.height.max(bottom);
            }
        }
        Some(())
    }

    fn scroll_unrounded(&mut self, piece: RecordPiece) -> Option<PhysicalSize> {
        if let Some((fragment, tree)) = self.live_fragment(piece) {
            return tree.get(fragment).map(|f| f.scroll_overflow(tree));
        }
        let id = piece.0;
        let block = *self.records.blocks.get(id)?;
        if refused(&block) {
            return None;
        }
        if self.is_form_tag(id) {
            return None;
        }
        if self.replaced(id)? {
            return Some(PhysicalSize {
                width: block.width,
                height: block.height,
            });
        }
        let facts = self.facts(id)?;
        let inline = self.inline_mode(id)?;
        let (flow, positioned) = self.direct_children(id)?;
        let paragraphs = self.paragraphs(id);
        let (content_x, content_w) = self.content_rect(&block, &facts);
        let mut scroll = PhysicalSize {
            width: block.width,
            height: block.height,
        };
        if inline {
            for (index, paragraph) in paragraphs {
                let (right, bottom) = self.paragraph_scroll(content_w, index, &paragraph);
                scroll.width = scroll.width.max(content_x + right);
                scroll.height = scroll.height.max(paragraph.y + bottom);
            }
            for child in flow {
                let child_block = *self.records.blocks.get(child)?;
                scroll.width = scroll.width.max(child_block.x + child_block.width);
                scroll.height = scroll.height.max(child_block.y + child_block.height);
            }
            self.expand_positioned(id, &mut scroll, &positioned)?;
            return Some(scroll);
        }
        let body = self.body_propagates(id);
        let include_margins = !body
            && (overflow_bfc(facts.overflow_x)
                || overflow_bfc(facts.overflow_y)
                || facts.contain_cb);
        let reverse_x = facts.direction == Direction::Rtl;
        let reverse_y = false;
        let padding_x = if reverse_x {
            facts.padding.left
        } else {
            facts.padding.right
        };
        let padding_y = if reverse_y {
            facts.padding.top
        } else {
            facts.padding.bottom
        };
        let (pad_x, pad_y) = if include_margins {
            (padding_x, padding_y)
        } else {
            (0.0, 0.0)
        };
        let (mut max_x, mut max_y, mut min_x, mut min_y) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let margin = |value: f32| {
            if include_margins {
                value
            } else {
                value.min(0.0)
            }
        };
        let content_inline = self.parent_content(id, &facts);
        let height_basis = self.parent_height_basis(id, &facts);
        for (index, paragraph) in paragraphs {
            let (right, bottom) = self.paragraph_scroll(content_w, index, &paragraph);
            let width = right.max(content_w + pad_x);
            let height = bottom.max(paragraph.height + pad_y);
            let x = content_x;
            let y = paragraph.y;
            if reverse_x {
                min_x = min_x.min(x + content_w - width);
            } else {
                max_x = max_x.max(x + width);
            }
            if reverse_y {
                min_y = min_y.min(y + paragraph.height - height);
            } else {
                max_y = max_y.max(y + height);
            }
        }
        for child in flow {
            let child_block = *self.records.blocks.get(child)?;
            if child_block.flags & RECORD_ATOMIC != 0 {
                if reverse_x {
                    min_x = min_x.min(child_block.x + child_block.width);
                } else {
                    max_x = max_x.max(child_block.x + child_block.width);
                }
                if reverse_y {
                    min_y = min_y.min(child_block.y + child_block.height);
                } else {
                    max_y = max_y.max(child_block.y + child_block.height);
                }
                continue;
            }
            let child_facts = self.facts(child)?;
            let clips = self.clips_overflow(RecordPiece(child))?;
            let mut size = PhysicalSize {
                width: child_block.width,
                height: child_block.height,
            };
            if !clips {
                let child_scroll = self.scroll_unrounded(RecordPiece(child))?;
                size.width = size.width.max(child_scroll.width);
                size.height = size.height.max(child_scroll.height);
            }
            let margin_x = child_facts.margin[if reverse_x { 3 } else { 1 }]
                .resolve(Some(content_inline))
                .unwrap_or(0.0);
            let margin_y = child_facts.margin[if reverse_y { 0 } else { 2 }]
                .resolve(Some(content_inline))
                .unwrap_or(0.0);
            let (shift_x, shift_y) = shift_of(&child_facts, content_inline, height_basis);
            size.width = size
                .width
                .max(child_block.width + margin(margin_x) + pad_x - shift_x);
            size.height = size
                .height
                .max(child_block.height + margin(margin_y) + pad_y - shift_y);
            if reverse_x {
                min_x = min_x.min(child_block.x + child_block.width - size.width);
            } else {
                max_x = max_x.max(child_block.x + size.width);
            }
            if reverse_y {
                min_y = min_y.min(child_block.y + child_block.height - size.height);
            } else {
                max_y = max_y.max(child_block.y + size.height);
            }
        }
        scroll.width = max_x.max(block.width) - min_x.min(0.0);
        scroll.height = max_y.max(block.height) - min_y.min(0.0);
        self.expand_positioned(id, &mut scroll, &positioned)?;
        Some(scroll)
    }

    fn rounded_size(&self, piece: RecordPiece) -> Option<PhysicalSize> {
        let rect = self.view.border_box(piece)?.0;
        Some(PhysicalSize {
            width: rect.width,
            height: rect.height,
        })
    }

    pub(crate) fn ink_overflow(&mut self, piece: RecordPiece) -> Option<PhysicalRect> {
        if let Some((id, tree)) = self.live_fragment(piece) {
            return tree.get(id).map(|fragment| fragment.ink_overflow(tree));
        }
        let ink = self.ink_unrounded(piece)?;
        let block = self.records.blocks.get(piece.0)?;
        let border_local = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: block.width,
            height: block.height,
        };
        if ink == border_local {
            let size = self.rounded_size(piece)?;
            return Some(PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: size.width,
                height: size.height,
            });
        }
        Some(ink)
    }

    pub(crate) fn scroll_overflow(&mut self, piece: RecordPiece) -> Option<PhysicalSize> {
        if let Some((id, tree)) = self.live_fragment(piece) {
            return tree.get(id).map(|fragment| fragment.scroll_overflow(tree));
        }
        let scroll = self.scroll_unrounded(piece)?;
        let block = self.records.blocks.get(piece.0)?;
        if scroll.width == block.width && scroll.height == block.height {
            return self.rounded_size(piece);
        }
        Some(scroll)
    }

    pub(crate) fn page_scroll_size(&mut self) -> Option<PhysicalSize> {
        let (root, _) = self
            .records
            .blocks
            .live()
            .find(|(_, block)| block.parent == NO_RECORD)?;
        if let Some(tree) = self.view.old_fragments() {
            if let Some(id) = self.view.old_fragment(RecordPiece(root)) {
                if let Some(fragment) = tree.get(id) {
                    return Some(fragment.scroll_overflow(tree));
                }
            }
        }
        self.scroll_unrounded(RecordPiece(root))
    }
}
