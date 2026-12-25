// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Overflow and scroll answers read from the sweep's records, beside the old FragmentTree answers.

use std::cell::{OnceCell, RefCell};

use smallvec::SmallVec;
use wave_dom::Document;

use super::lines::Band;
use super::read::{RecordPiece, RecordView};
use super::read_ink::{border_rect, InkAnswers};
use super::read_transform::physical_size;
use super::record::{
    BlockRecord, ParagraphRecord, NO_RECORD, RECORD_ATOMIC, RECORD_CUT, RECORD_DEAD,
    RECORD_FLOATS_IN, RECORD_ISLAND, RECORD_POSITIONED,
};
use super::styles::{Styles, StylesCache};
use super::walk::Records;
use crate::box_builder::{is_replaced_tag, shows_alt_text};
use crate::fc::block::relative_offset;
use crate::fc::flex::helpers::scroll_size as flex_scroll_size;
use crate::fc::inline::LineFinder;
use crate::fc::ScrollEnd;
use crate::fragment::FragmentTree;
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode};
use crate::query;
use crate::style_extract::{
    BoxStyle, DisplayMode, FlexDirection, FlexWrap, LengthPctAuto, OverflowMode, PositionKind,
};
use crate::FragmentId;
use wave_dom::NodeId;

#[derive(Clone, Copy)]
struct Facts {
    border: PhysicalEdges,
    padding: PhysicalEdges,
    direction: Direction,
}

#[path = "read_scroll_lines.rs"]
mod read_scroll_lines;

/// Overflow and scroll queries over the sweep's block records.
pub(crate) struct ScrollView<'a, 't> {
    doc: &'a Document,
    records: &'a Records,
    view: RecordView<'a>,
    finder: RefCell<Option<LineFinder<'t>>>,
    band: RefCell<Band>,
    ink: OnceCell<InkAnswers<'a>>,
    paragraph_index: OnceCell<Vec<(u32, u32)>>,
    styles: RefCell<Option<Box<StylesCache>>>,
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
    style.inset().iter().any(|value| {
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

impl<'a, 't> ScrollView<'a, 't> {
    fn build(
        doc: &'a Document,
        records: &'a Records,
        view: RecordView<'a>,
        finder: Option<LineFinder<'t>>,
    ) -> Self {
        Self {
            doc,
            records,
            view,
            finder: RefCell::new(finder),
            band: RefCell::new(Band::default()),
            ink: OnceCell::new(),
            paragraph_index: OnceCell::new(),
            styles: RefCell::new(None),
        }
    }

    fn ink(&self) -> &InkAnswers<'a> {
        self.ink
            .get_or_init(|| InkAnswers::new(self.doc, self.records, self.view))
    }

    fn paragraph_index(&self) -> &[(u32, u32)] {
        self.paragraph_index.get_or_init(|| {
            let mut index: Vec<(u32, u32)> = self
                .records
                .paragraphs
                .iter()
                .enumerate()
                .map(|(at, paragraph)| (paragraph.block, at as u32))
                .collect();
            index.sort_unstable();
            index
        })
    }

    fn has_paragraph(&self, id: u32) -> bool {
        let index = self.paragraph_index();
        let start = index.partition_point(|&(block, _)| block < id);
        let end = index.partition_point(|&(block, _)| block <= id);
        start != end
    }

    pub(crate) fn new(
        doc: &'a Document,
        records: &'a Records,
        view: RecordView<'a>,
        finder: LineFinder<'t>,
    ) -> Self {
        Self::build(doc, records, view, Some(finder))
    }

    /// A view that refuses the paragraphs whose extent needs shaped lines.
    pub(crate) fn without_text(
        doc: &'a Document,
        records: &'a Records,
        view: RecordView<'a>,
    ) -> Self {
        Self::build(doc, records, view, None)
    }

    fn facts(&self, id: u32) -> Option<Facts> {
        let style = self.view.style(id)?;
        let edges = self.view.edges(RecordPiece(id))?;
        Some(Facts {
            border: edges.border,
            padding: edges.padding,
            direction: style.direction,
        })
    }

    fn local_is(&self, node: NodeId, name: &str) -> bool {
        self.doc
            .element(node)
            .is_some_and(|el| &*el.local_name == name)
    }

    fn is_form_tag(&self, id: u32) -> bool {
        self.records
            .blocks
            .get(id)
            .and_then(|block| self.doc.element(block.node))
            .is_some_and(|el| matches!(&*el.local_name, "input" | "textarea" | "select"))
    }

    /// Some(true) for a simple replaced box, None when the old field text decides its scroll.
    fn replaced(&self, id: u32) -> Option<bool> {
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

    fn body_propagates(&self, id: u32) -> bool {
        let Some(block) = self.records.blocks.get(id) else {
            return false;
        };
        if !self.local_is(block.node, "body") {
            return false;
        }
        let Some(parent) = self.doc.links(block.node).and_then(|links| links.parent) else {
            return false;
        };
        if !self.local_is(parent, "html") {
            return false;
        }
        self.view
            .first_piece(parent)
            .and_then(|piece| self.view.style(piece.0))
            .is_some_and(|style| {
                style.overflow_x == OverflowMode::Visible
                    && style.overflow_y == OverflowMode::Visible
            })
    }

    pub(crate) fn clips_overflow(&self, piece: RecordPiece) -> Option<bool> {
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
        let style = self.view.style(piece.0)?;
        let scrolls =
            style.overflow_x != OverflowMode::Visible || style.overflow_y != OverflowMode::Visible;
        let clips_paint = style.clips_paint_contain();
        let contain_cb = style.has_contain_cb();
        Some(if self.inline_mode(piece.0)? {
            scrolls || clips_paint
        } else if self.body_propagates(piece.0) {
            clips_paint || contain_cb
        } else {
            scrolls || clips_paint || contain_cb
        })
    }

    pub(crate) fn is_fixed_position(&self, piece: RecordPiece) -> Option<bool> {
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
        let style = self.view.style(piece.0)?;
        if style.position != PositionKind::Fixed {
            return Some(false);
        }
        let parent = self.records.blocks.get(block.parent)?;
        Some(parent.parent == NO_RECORD)
    }

    fn parent_height_basis(&self, id: u32, facts: &Facts) -> Option<f32> {
        let block = self.records.blocks.get(id)?;
        let style = self.view.style(id)?;
        if style.height.is_auto() {
            return None;
        }
        let edges_y =
            facts.border.top + facts.border.bottom + facts.padding.top + facts.padding.bottom;
        Some((block.height - edges_y).max(0.0))
    }

    fn expand_positioned(
        &self,
        id: u32,
        scroll: &mut PhysicalSize,
        positioned: &[u32],
    ) -> Option<()> {
        let is_root = self.records.blocks.get(id)?.parent == NO_RECORD;
        for &child in positioned {
            let block = *self.records.blocks.get(child)?;
            let style = self.view.style(child)?;
            let position = style.position;
            if !matches!(position, PositionKind::Absolute | PositionKind::Fixed) {
                continue;
            }
            if position == PositionKind::Fixed && is_root {
                continue;
            }
            let transformed = style.transform().is_some()
                || self
                    .live_fragment(RecordPiece(child))
                    .and_then(|(id, tree)| tree.transform(id))
                    .is_some();
            if transformed {
                return None;
            }
            let clips = self.clips_overflow(RecordPiece(child))?;
            let child_scroll = if clips {
                physical_size(block.width, block.height)
            } else {
                let scroll = self.scroll_unrounded(RecordPiece(child))?;
                physical_size(
                    scroll.width.max(block.width),
                    scroll.height.max(block.height),
                )
            };
            let margin = if let Some((id, tree)) = self.live_fragment(RecordPiece(child)) {
                tree.get(id).map(|f| f.margin(tree)).unwrap_or_default()
            } else {
                let basis = self
                    .records
                    .blocks
                    .get(id)
                    .map_or(0.0, |parent| parent.width);
                let margins = self.view.style(child).map_or([0.0; 4], |style| {
                    style
                        .margin
                        .map(|value| value.resolve(Some(basis)).unwrap_or(0.0))
                });
                PhysicalEdges {
                    top: margins[0],
                    right: margins[1],
                    bottom: margins[2],
                    left: margins[3],
                }
            };
            let width = child_scroll.width + margin.right.max(0.0);
            let height = child_scroll.height + margin.bottom.max(0.0);
            scroll.width = scroll.width.max((block.x + width).max(0.0));
            scroll.height = scroll.height.max((block.y + height).max(0.0));
        }
        Some(())
    }

    fn flow_child_extent(
        &self,
        child: u32,
        scroll_end: ScrollEnd,
        reverse_x: bool,
        basis: (f32, Option<f32>),
    ) -> Option<(PhysicalSize, PhysicalRect)> {
        let child_block = *self.records.blocks.get(child)?;
        let style = self.view.style(child)?;
        let margin = self.view.margin(RecordPiece(child))?;
        let rel = relative_offset(style, basis.0, basis.1);
        let clips = self.clips_overflow(RecordPiece(child))?;
        let child_scroll = self.scroll_unrounded(RecordPiece(child))?;
        let margin_x = if reverse_x { margin.left } else { margin.right };
        let margin_y = style.margin[2]
            .resolve(Some(basis.0))
            .filter(|value| value.is_finite())
            .unwrap_or(0.0);
        let shift = (if reverse_x { -rel.0 } else { rel.0 }, rel.1);
        let size = scroll_end.extent(
            clips,
            child_scroll,
            physical_size(child_block.width, child_block.height),
            (margin_x, margin_y),
            shift,
        );
        let ink = self.ink().ink(RecordPiece(child))?;
        let ink_parent = query::rect(
            child_block.x + ink.x,
            child_block.y + ink.y,
            ink.width,
            ink.height,
        );
        Some((size, ink_parent))
    }

    fn scroll_grid(
        &self,
        id: u32,
        block: &BlockRecord,
        facts: &Facts,
        style: &BoxStyle,
        flow: &[u32],
        positioned: &[u32],
    ) -> Option<PhysicalSize> {
        let vertical = style.writing_mode.is_vertical();
        let reverse_x = if vertical {
            matches!(
                style.writing_mode,
                WritingMode::VerticalRl | WritingMode::SidewaysRl
            )
        } else {
            style.direction == Direction::Rtl
        };
        let reverse_y = vertical
            && ((style.direction == Direction::Rtl)
                != (style.writing_mode == WritingMode::SidewaysLr));
        let end_x_padding = if reverse_x {
            facts.padding.left
        } else {
            facts.padding.right
        };
        let end_y_padding = if reverse_y {
            facts.padding.top
        } else {
            facts.padding.bottom
        };
        let scroll_end = ScrollEnd::new(style, end_x_padding, end_y_padding);
        let (end_x, end_y) = if scroll_end.include_margins {
            (end_x_padding, end_y_padding)
        } else {
            (0.0, 0.0)
        };
        let (mut max_x, mut max_y) = (block.width, block.height);
        for &child in flow {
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
        let mut scroll = physical_size(max_x, max_y);
        self.expand_positioned(id, &mut scroll, positioned)?;
        Some(scroll)
    }

    fn scroll_flex(
        &self,
        id: u32,
        block: &BlockRecord,
        facts: &Facts,
        style: &BoxStyle,
        flow: &[u32],
        positioned: &[u32],
    ) -> Option<PhysicalSize> {
        let content_w = self.content_width(block, facts);
        let is_row = matches!(
            style.flex_direction(),
            FlexDirection::Row | FlexDirection::RowReverse
        );
        let cross_reverse = style.flex_wrap() == FlexWrap::WrapReverse;
        let scroll_end = ScrollEnd::new(style, facts.padding.right, facts.padding.bottom);
        let height_basis = self.parent_height_basis(id, facts);
        let (mut max_x, mut max_y, mut min_x, mut min_y) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for &child in flow {
            let (size, ink) =
                self.flow_child_extent(child, scroll_end, false, (content_w, height_basis))?;
            let cb = *self.records.blocks.get(child)?;
            max_x = max_x.max(cb.x + size.width);
            max_y = max_y.max(cb.y + size.height);
            min_x = min_x.min(ink.x).min(cb.x);
            min_y = min_y.min(ink.y).min(cb.y);
        }
        for &child in positioned {
            let cb = *self.records.blocks.get(child)?;
            let margin = self.view.margin(RecordPiece(child))?;
            max_x = max_x.max(cb.x + cb.width + margin.right);
            max_y = max_y.max(cb.y + cb.height + margin.bottom);
            min_x = min_x.min(cb.x);
            min_y = min_y.min(cb.y);
        }
        let border = query::rect(0.0, 0.0, block.width, block.height);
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

    fn scroll_flow(
        &self,
        id: u32,
        block: &BlockRecord,
        facts: &Facts,
        style: &BoxStyle,
        flow: &[u32],
        positioned: &[u32],
    ) -> Option<PhysicalSize> {
        let paragraphs = self.paragraphs(id);
        let inline = self.inline_mode_with(flow, !paragraphs.is_empty())?;
        if flow.is_empty() && !positioned.is_empty() {
            return None;
        }
        let content_w = self.content_width(block, facts);
        if !paragraphs.is_empty() && flow.is_empty() && block.flags & RECORD_FLOATS_IN != 0 {
            return None;
        }
        if !paragraphs.is_empty()
            && (block.flags & RECORD_ATOMIC != 0
                || (style.display == DisplayMode::ListItem
                    && style.position == PositionKind::Relative)
                || self.local_is(block.node, "dt"))
        {
            return None;
        }
        if paragraphs.is_empty() && flow.len() == 1 && block.height > 0.0 {
            let child = *self.records.blocks.get(flow[0])?;
            if self.local_is(child.node, "h2") && child.y + child.height >= block.height {
                return None;
            }
        }
        let mut scroll = physical_size(block.width, block.height);
        if inline {
            for &(index, paragraph) in &paragraphs {
                let (extent, _) = self.paragraph_extent(index, &paragraph, block, facts)?;
                scroll.width = scroll.width.max(extent.width);
                scroll.height = scroll.height.max(extent.height);
            }
            for &child in flow {
                let child_block = *self.records.blocks.get(child)?;
                scroll.width = scroll.width.max(child_block.x + child_block.width);
                scroll.height = scroll.height.max(child_block.y + child_block.height);
            }
            self.expand_positioned(id, &mut scroll, positioned)?;
            return Some(scroll);
        }
        let body = self.body_propagates(id);
        let reverse_x = facts.direction == Direction::Rtl;
        let padding_x = if reverse_x {
            facts.padding.left
        } else {
            facts.padding.right
        };
        let scroll_end = if body {
            ScrollEnd::default()
        } else {
            ScrollEnd::new(style, padding_x, facts.padding.bottom)
        };
        let height_basis = self.parent_height_basis(id, facts);
        let (mut max_x, mut max_y, mut min_x) = (0.0f32, 0.0f32, 0.0f32);
        for &(index, paragraph) in &paragraphs {
            let (extent, _) = self.paragraph_extent(index, &paragraph, block, facts)?;
            max_x = max_x.max(extent.width);
            max_y = max_y.max(extent.height);
        }
        for &child in flow {
            let (size, _ink) =
                self.flow_child_extent(child, scroll_end, reverse_x, (content_w, height_basis))?;
            let cb = *self.records.blocks.get(child)?;
            if reverse_x {
                min_x = min_x.min(cb.x + cb.width - size.width);
            } else {
                max_x = max_x.max(cb.x + size.width);
            }
            max_y = max_y.max(cb.y + size.height);
        }
        scroll.width = max_x.max(block.width) - min_x.min(0.0);
        scroll.height = max_y.max(block.height);
        self.expand_positioned(id, &mut scroll, positioned)?;
        Some(scroll)
    }

    fn scroll_unrounded(&self, piece: RecordPiece) -> Option<PhysicalSize> {
        let id = piece.0;
        let block = *self.records.blocks.get(id)?;
        if let Some((fragment, tree)) = self.live_fragment(piece) {
            let live = tree.get(fragment)?;
            if live.node_id == Some(block.node) && live.has_custom_scroll() {
                return Some(live.scroll_overflow(tree));
            }
            return Some(physical_size(block.width, block.height));
        }
        if refused(&block) {
            return None;
        }
        if self.is_form_tag(id) {
            return None;
        }
        if self.replaced(id)? {
            return Some(physical_size(block.width, block.height));
        }
        if block.width <= 0.0 || block.height <= 0.0 {
            return None;
        }
        let facts = self.facts(id)?;
        let style = self.view.style(id)?;
        if style.direction == Direction::Rtl
            || matches!(
                style.display,
                DisplayMode::Table
                    | DisplayMode::InlineTable
                    | DisplayMode::TableRow
                    | DisplayMode::TableRowGroup
                    | DisplayMode::TableHeaderGroup
                    | DisplayMode::TableFooterGroup
                    | DisplayMode::TableCell
                    | DisplayMode::TableColumn
                    | DisplayMode::TableColumnGroup
            )
        {
            return None;
        }
        let (flow, positioned) = self.direct_children(id)?;
        let has_paragraph = self.has_paragraph(id);
        if flow.is_empty() && positioned.is_empty() && !has_paragraph {
            return None;
        }
        if block.flags & RECORD_POSITIONED != 0 && has_paragraph {
            return None;
        }
        if matches!(
            style.display,
            DisplayMode::Inline | DisplayMode::Ruby | DisplayMode::Contents | DisplayMode::None
        ) {
            return None;
        }
        let result = match style.display {
            DisplayMode::Grid | DisplayMode::InlineGrid => {
                self.scroll_grid(id, &block, &facts, style, &flow, &positioned)
            }
            DisplayMode::Flex | DisplayMode::InlineFlex => {
                self.scroll_flex(id, &block, &facts, style, &flow, &positioned)
            }
            _ => self.scroll_flow(id, &block, &facts, style, &flow, &positioned),
        }?;
        if block.flags & crate::sweep::record::RECORD_FLOATS_IN != 0
            && (result.width != block.width || result.height != block.height)
        {
            return None;
        }
        Some(result)
    }

    fn rounded_size(&self, piece: RecordPiece) -> Option<PhysicalSize> {
        let rect = self.view.border_box(piece)?.0;
        Some(physical_size(rect.width, rect.height))
    }

    pub(crate) fn ink_overflow(&self, piece: RecordPiece) -> Option<PhysicalRect> {
        let ink = self.ink().ink(piece)?;
        let block = self.records.blocks.get(piece.0)?;
        if ink == border_rect(block) {
            let size = self.rounded_size(piece)?;
            return Some(query::rect(0.0, 0.0, size.width, size.height));
        }
        Some(ink)
    }

    pub(crate) fn scroll_overflow(&self, piece: RecordPiece) -> Option<PhysicalSize> {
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
}
