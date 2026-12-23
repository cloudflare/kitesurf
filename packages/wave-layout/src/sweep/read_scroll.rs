// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Overflow and scroll answers read from the sweep's records, beside the old FragmentTree answers.

use smallvec::SmallVec;
use wave_dom::Document;

use super::lines::Band;
use super::read::{RecordPiece, RecordView};
use super::record::{
    BlockRecord, ParagraphRecord, NO_RECORD, RECORD_ATOMIC, RECORD_CUT, RECORD_DEAD, RECORD_ISLAND,
    RECORD_POSITIONED,
};
use super::styles::{Role, Styles};
use super::walk::Records;
use crate::box_builder::{is_replaced_tag, shows_alt_text};
use crate::fc::block::relative_offset;
use crate::fc::flex::helpers::scroll_size as flex_scroll_size;
use crate::fc::inline::LineFinder;
use crate::fc::ScrollEnd;
use crate::fragment::FragmentTree;
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::query;
use crate::style_extract::{
    BoxStyle, DisplayMode, FlexDirection, FlexWrap, FloatSide, LengthPct, LengthPctAuto,
    OverflowMode, PositionKind,
};
use crate::FragmentId;
use wave_dom::{NodeId, NodeKind};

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
    transform: Option<[f32; 6]>,
    origin: [f32; 2],
}

/// Overflow and scroll queries over the sweep's block records.
pub(crate) struct ScrollView<'a, 't> {
    doc: &'a Document,
    records: &'a Records,
    view: RecordView<'a>,
    styles: Styles<'a>,
    finder: LineFinder<'t>,
    band: Band,
}

fn refused(block: &BlockRecord) -> bool {
    block.flags & (RECORD_ISLAND | RECORD_CUT | RECORD_DEAD) != 0
}

impl ScrollView<'_, '_> {
    fn live_fragment(&self, piece: RecordPiece) -> Option<(FragmentId, &FragmentTree)> {
        let block = self.records.blocks.get(piece.0)?;
        if block.flags & (RECORD_ISLAND | RECORD_CUT) == 0 {
            return None;
        }
        let tree = self.view.old_fragments()?;
        let id = self.view.old_fragment(piece)?;
        Some((id, tree))
    }

}

fn has_percent_inset(style: &BoxStyle) -> bool {
    style.inset.iter().any(|value| {
        matches!(
            value,
            LengthPctAuto::Percent(_)
                | LengthPctAuto::Calc { .. }
                | LengthPctAuto::MinConstPct { .. }
                | LengthPctAuto::MaxConstPct { .. }
                | LengthPctAuto::CalcExpr(_)
        )
    })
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

impl<'a, 't> ScrollView<'a, 't> {
    pub(super) fn new(
        doc: &'a Document,
        records: &'a Records,
        view: RecordView<'a>,
        finder: LineFinder<'t>,
    ) -> Self {
        Self {
            doc,
            records,
            view,
            styles: Styles::new(doc),
            finder,
            band: Band::default(),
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

    fn is_scroll_container(&mut self, id: u32, block: &BlockRecord, facts: &Facts) -> bool {
        overflow_bfc(facts.overflow_x)
            && overflow_bfc(facts.overflow_y)
            && !self.is_root_box(block)
            && !self.body_propagates(id)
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
        let id = piece.0;
        let block = *self.records.blocks.get(id)?;
        if let Some((fragment, tree)) = self.live_fragment(piece) {
            let live = tree.get(fragment)?;
            if live.node_id == Some(block.node) && live.has_custom_ink() {
                return Some(live.ink_overflow(tree));
            }
            return Some(PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: block.width,
                height: block.height,
            });
        }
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
        let style = self.view.style(id)?.clone();
        if matches!(
            style.display,
            DisplayMode::Inline
                | DisplayMode::Ruby
                | DisplayMode::Contents
                | DisplayMode::None
        ) {
            return None;
        }
        let border = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: block.width,
            height: block.height,
        };
        let inline = self.inline_mode(id)?;
        let boxed = matches!(
            style.display,
            DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid
        );
        if !inline && !boxed && self.is_scroll_container(id, &block, &facts) {
            return Some(border);
        }
        let mut ink = border;
        for (index, paragraph) in self.paragraphs(id) {
            let (_, rect) = self.paragraph_extent(index, &paragraph, &block, &facts)?;
            ink = union_rect(ink, rect);
        }
        let (children, positioned) = self.direct_children(id)?;
        if children.is_empty() && !positioned.is_empty() {
            return None;
        }
        let mut last = None;
        for child in children {
            let child_block = *self.records.blocks.get(child)?;
            let child_ink = self.ink_unrounded(RecordPiece(child))?;
            ink = union_rect(
                ink,
                PhysicalRect {
                    x: child_block.x + child_ink.x,
                    y: child_block.y + child_ink.y,
                    width: child_ink.width,
                    height: child_ink.height,
                },
            );
            last = Some((child, child_block));
        }
        if !inline && !boxed {
            if let Some((child, child_block)) = last {
                let margin = self.view.margin(RecordPiece(child))?;
                let bottom = child_block.y + child_block.height + margin.bottom;
                ink = union_rect(
                    ink,
                    PhysicalRect {
                        x: 0.0,
                        y: bottom,
                        width: block.width,
                        height: 0.0,
                    },
                );
            }
        }
        Some(ink)
    }

    fn paragraph_plain(&mut self, container: NodeId, first: NodeId) -> bool {
        let mut next = Some(first);
        while let Some(node) = next {
            let Some(links) = self.doc.links(node) else {
                break;
            };
            match links.kind {
                NodeKind::Text => {}
                NodeKind::Element => {
                    let Some(el) = self.doc.element(node) else {
                        return false;
                    };
                    let Some(id) = self.styles.of(el) else {
                        return false;
                    };
                    let entry = self.styles.get(id);
                    if !matches!(entry.role, Role::Inline | Role::None) {
                        break;
                    }
                    let style = &entry.style;
                    if style.border.iter().any(|value| *value != 0.0)
                        || style.padding.iter().any(|value| !matches!(value, LengthPct::Px(0.0)))
                        || style.rare.is_some()
                    {
                        return false;
                    }
                }
                _ => {}
            }
            let mut after = self.doc.links(node);
            loop {
                let Some(links) = after else {
                    return true;
                };
                if links.next_sibling.is_some() {
                    next = links.next_sibling;
                    break;
                }
                let Some(parent) = links.parent.filter(|&parent| parent != container) else {
                    return true;
                };
                after = self.doc.links(parent);
            }
        }
        true
    }

    fn has_atomic(&self, index: u32) -> bool {
        self.records
            .atomic_ranges
            .binary_search_by_key(&index, |range| range.paragraph)
            .is_ok()
    }

    fn has_exclusion(&self, index: u32) -> bool {
        self.records
            .exclusion_ranges
            .binary_search_by_key(&index, |range| range.paragraph)
            .is_ok()
    }

    fn paragraph_extent(
        &mut self,
        index: u32,
        paragraph: &ParagraphRecord,
        block: &BlockRecord,
        facts: &Facts,
    ) -> Option<(PhysicalSize, PhysicalRect)> {
        let (_, content_w) = self.content_rect(block, facts);
        let content_y = facts.border.top + facts.padding.top;
        let border = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: block.width,
            height: block.height,
        };
        let excluded = self.has_atomic(index) || self.has_exclusion(index);
        if paragraph.widths[0] <= content_w
            && paragraph.y + paragraph.height <= block.height
            && !excluded
            && self.records.paragraph_overflow(index).is_none()
            && self.paragraph_plain(block.node, paragraph.first)
        {
            return Some((PhysicalSize { width: block.width, height: block.height }, border));
        }
        self.band.shape(
            self.doc,
            &mut self.styles,
            &mut self.finder,
            self.records,
            index,
            index + 1,
        );
        let (scroll, ink) = self.band.extent(index)?;
        let delta = paragraph.y - content_y;
        Some((
            PhysicalSize {
                width: scroll.width,
                height: scroll.height + delta,
            },
            PhysicalRect {
                x: ink.x,
                y: ink.y + delta,
                width: ink.width,
                height: ink.height,
            },
        ))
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
            if self.live_fragment(RecordPiece(child)).is_none() {
                return None;
            }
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

    fn flow_child_extent(
        &mut self,
        child: u32,
        scroll_end: ScrollEnd,
        reverse: (bool, bool),
        basis: (f32, Option<f32>),
    ) -> Option<(PhysicalSize, (f32, f32), PhysicalRect)> {
        let child_block = *self.records.blocks.get(child)?;
        let style = self.view.style(child)?.clone();
        let margin = self.view.margin(RecordPiece(child))?;
        let rel = relative_offset(&style, basis.0, basis.1);
        let clips = self.clips_overflow(RecordPiece(child))?;
        let child_scroll = self.scroll_unrounded(RecordPiece(child))?;
        let margin_x = if reverse.0 { margin.left } else { margin.right };
        let block_margin = |index: usize| {
            style.margin[index]
                .resolve(Some(basis.0))
                .filter(|value| value.is_finite())
                .unwrap_or(0.0)
        };
        let margin_y = if reverse.1 {
            block_margin(0)
        } else {
            block_margin(2)
        };
        let shift = (
            if reverse.0 { -rel.0 } else { rel.0 },
            if reverse.1 { -rel.1 } else { rel.1 },
        );
        let size = scroll_end.extent(
            clips,
            child_scroll,
            PhysicalSize { width: child_block.width, height: child_block.height },
            (margin_x, margin_y),
            shift,
        );
        let ink = self.ink_unrounded(RecordPiece(child))?;
        let ink_parent = PhysicalRect {
            x: child_block.x + ink.x,
            y: child_block.y + ink.y,
            width: ink.width,
            height: ink.height,
        };
        Some((size, rel, ink_parent))
    }

    fn scroll_grid(&mut self, id: u32, block: &BlockRecord, facts: &Facts, style: &BoxStyle) -> Option<PhysicalSize> {
        let (flow, positioned) = self.direct_children(id)?;
        let (content_x, content_w) = self.content_rect(block, facts);
        let _ = content_x;
        let vertical = style.writing_mode.is_vertical();
        let reverse_x = if vertical {
            matches!(style.writing_mode, crate::geometry::WritingMode::VerticalRl | crate::geometry::WritingMode::SidewaysRl)
        } else {
            style.direction == Direction::Rtl
        };
        let reverse_y = vertical && ((style.direction == Direction::Rtl) != (style.writing_mode == crate::geometry::WritingMode::SidewaysLr));
        let end_x_padding = if reverse_x { facts.padding.left } else { facts.padding.right };
        let end_y_padding = if reverse_y { facts.padding.top } else { facts.padding.bottom };
        let scroll_end = ScrollEnd::new(style, end_x_padding, end_y_padding);
        let (end_x, end_y) = if scroll_end.include_margins {
            (end_x_padding, end_y_padding)
        } else {
            (0.0, 0.0)
        };
        let (mut max_x, mut max_y) = (block.width, block.height);
        for child in flow {
            let cb = *self.records.blocks.get(child)?;
            let child_style = self.view.style(child)?;
            if child_style.position == PositionKind::Relative && has_percent_inset(child_style) {
                return None;
            }
            let rel = relative_offset(child_style, 0.0, Some(0.0));
            let margin = self.view.margin(RecordPiece(child))?;
            let right = cb.x + cb.width;
            let bottom = cb.y + cb.height;
            max_x = max_x.max(right.max(right - rel.0 + margin.right + end_x));
            max_y = max_y.max(bottom.max(bottom - rel.1 + margin.bottom + end_y));
        }
        let _ = content_w;
        let mut scroll = PhysicalSize { width: max_x, height: max_y };
        self.expand_positioned(id, &mut scroll, &positioned)?;
        Some(scroll)
    }

    fn scroll_flex(&mut self, id: u32, block: &BlockRecord, facts: &Facts, style: &BoxStyle) -> Option<PhysicalSize> {
        let (flow, positioned) = self.direct_children(id)?;
        let (_content_x, content_w) = self.content_rect(block, facts);
        let is_row = matches!(style.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
        let cross_reverse = style.flex_wrap == FlexWrap::WrapReverse;
        let scroll_end = ScrollEnd::new(style, facts.padding.right, facts.padding.bottom);
        let height_basis = self.parent_height_basis(id, facts);
        let (mut max_x, mut max_y, mut min_x, mut min_y) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for child in flow {
            let (size, _rel, ink) = self.flow_child_extent(
                child,
                scroll_end,
                (false, false),
                (content_w, height_basis),
            )?;
            let cb = *self.records.blocks.get(child)?;
            max_x = max_x.max(cb.x + size.width);
            max_y = max_y.max(cb.y + size.height);
            min_x = min_x.min(ink.x).min(cb.x);
            min_y = min_y.min(ink.y).min(cb.y);
        }
        for child in positioned {
            let cb = *self.records.blocks.get(child)?;
            let margin = self.view.margin(RecordPiece(child))?;
            max_x = max_x.max(cb.x + cb.width + margin.right);
            max_y = max_y.max(cb.y + cb.height + margin.bottom);
            min_x = min_x.min(cb.x);
            min_y = min_y.min(cb.y);
        }
        let border = PhysicalRect { x: 0.0, y: 0.0, width: block.width, height: block.height };
        let padding = [
            facts.padding.top,
            facts.padding.right,
            facts.padding.bottom,
            facts.padding.left,
        ];
        Some(flex_scroll_size(
            border,
            padding,
            style.writing_mode,
            style.direction,
            (is_row, cross_reverse),
            (max_x, max_y, min_x, min_y),
        ))
    }

    fn scroll_flow(&mut self, id: u32, block: &BlockRecord, facts: &Facts, style: &BoxStyle) -> Option<PhysicalSize> {
        let inline = self.inline_mode(id)?;
        let (flow, positioned) = self.direct_children(id)?;
        let paragraphs = self.paragraphs(id);
        if flow.is_empty() && !positioned.is_empty() {
            return None;
        }
        let (content_x, content_w) = self.content_rect(block, facts);
        if !paragraphs.is_empty()
            && (style.display == DisplayMode::ListItem
                && style.position == PositionKind::Relative
                || self
                    .doc
                    .element(block.node)
                    .is_some_and(|el| &*el.local_name == "pre"))
        {
            return None;
        }
        let mut scroll = PhysicalSize { width: block.width, height: block.height };
        if inline {
            for (index, paragraph) in paragraphs {
                let (extent, _) = self.paragraph_extent(index, &paragraph, block, facts)?;
                scroll.width = scroll.width.max(extent.width);
                scroll.height = scroll.height.max(extent.height);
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
        let reverse_x = facts.direction == Direction::Rtl;
        let reverse_y = false;
        let padding_x = if reverse_x { facts.padding.left } else { facts.padding.right };
        let padding_y = if reverse_y { facts.padding.top } else { facts.padding.bottom };
        let scroll_end = if body {
            ScrollEnd::default()
        } else {
            ScrollEnd::new(style, padding_x, padding_y)
        };
        let height_basis = self.parent_height_basis(id, facts);
        let (mut max_x, mut max_y, mut min_x, mut min_y) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let _ = content_x;
        for (index, paragraph) in paragraphs {
            let (extent, _) = self.paragraph_extent(index, &paragraph, block, facts)?;
            max_x = max_x.max(extent.width);
            max_y = max_y.max(extent.height);
        }
        for child in flow {
            let (size, _rel, _ink) = self.flow_child_extent(
                child,
                scroll_end,
                (reverse_x, reverse_y),
                (content_w, height_basis),
            )?;
            let cb = *self.records.blocks.get(child)?;
            if reverse_x {
                min_x = min_x.min(cb.x + cb.width - size.width);
            } else {
                max_x = max_x.max(cb.x + size.width);
            }
            if reverse_y {
                min_y = min_y.min(cb.y + cb.height - size.height);
            } else {
                max_y = max_y.max(cb.y + size.height);
            }
        }
        scroll.width = max_x.max(block.width) - min_x.min(0.0);
        scroll.height = max_y.max(block.height) - min_y.min(0.0);
        self.expand_positioned(id, &mut scroll, &positioned)?;
        Some(scroll)
    }

    fn scroll_unrounded(&mut self, piece: RecordPiece) -> Option<PhysicalSize> {
        let id = piece.0;
        let block = *self.records.blocks.get(id)?;
        if let Some((fragment, tree)) = self.live_fragment(piece) {
            let live = tree.get(fragment)?;
            if live.node_id == Some(block.node) && live.has_custom_scroll() {
                return Some(live.scroll_overflow(tree));
            }
            return Some(PhysicalSize { width: block.width, height: block.height });
        }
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
        if block.width <= 0.0 || block.height <= 0.0 {
            return None;
        }
        let facts = self.facts(id)?;
        let style = self.view.style(id)?.clone();
        if matches!(
            style.display,
            DisplayMode::Inline
                | DisplayMode::Ruby
                | DisplayMode::Contents
                | DisplayMode::None
        ) {
            return None;
        }
        match style.display {
            DisplayMode::Grid | DisplayMode::InlineGrid => {
                self.scroll_grid(id, &block, &facts, &style)
            }
            DisplayMode::Flex | DisplayMode::InlineFlex => {
                self.scroll_flex(id, &block, &facts, &style)
            }
            _ => self.scroll_flow(id, &block, &facts, &style),
        }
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
        if let Some(size) = self.scroll_overflow(RecordPiece(root)) {
            return Some(size);
        }
        let tree = self.view.old_fragments()?;
        let id = self.view.old_fragment(RecordPiece(root))?;
        tree.get(id).map(|fragment| fragment.scroll_overflow(tree))
    }
}
