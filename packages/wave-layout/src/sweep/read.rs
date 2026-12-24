// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Geometry answers read from the sweep's records, beside the old FragmentTree answers.

use std::mem::size_of;

use smallvec::SmallVec;
use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId};

use super::flow::resolve_in;
use super::record::{
    BlockRecord, Chunks, Origin, NO_RECORD, RECORD_AFTER, RECORD_ANONYMOUS, RECORD_ATOMIC,
    RECORD_BEFORE, RECORD_DEAD, RECORD_FLOATED, RECORD_POSITIONED,
};
use super::styles::Styles;
use super::walk::Records;
use crate::box_tree::{is_inline_level_box, BoxKind, PseudoSource};
use crate::fc::block::resolve_edges;
use crate::fragment::{inset_rect, FragmentTree};
use crate::FragmentId;
use crate::geometry::{Direction, PhysicalEdges, PhysicalPoint, PhysicalRect, WritingMode};
use crate::style_extract::{extract_box_style, BoxStyle, DisplayMode, FloatSide, PositionKind};
use crate::view::{Edges, Rounded};

const EMPTY: u32 = u32::MAX;

/// An opaque block record id.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RecordPiece(pub(crate) u32);

/// Exact and rounded absolute origins of a record, carried down a walk.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Placement {
    pub(crate) exact: (f32, f32),
    pub(crate) rounded: (f32, f32),
}

/// The live children of a record, in document order.
pub(crate) struct RecordChildren<'a> {
    blocks: &'a Chunks<BlockRecord>,
    end: u32,
    next: u32,
    /// Out-of-flow boxes are skipped by the flow readers and kept for paint.
    skip_positioned: bool,
}

impl Iterator for RecordChildren<'_> {
    type Item = RecordPiece;

    fn next(&mut self) -> Option<RecordPiece> {
        while self.next < self.end {
            let index = self.next;
            let block = self.blocks.get(index)?;
            self.next = block.end.max(index + 1);
            let skipped = RECORD_DEAD
                | if self.skip_positioned {
                    RECORD_POSITIONED
                } else {
                    0
                };
            if block.flags & skipped != 0 {
                continue;
            }
            return Some(RecordPiece(index));
        }
        None
    }
}

impl Placement {
    fn of(origin: Origin) -> Self {
        Self {
            exact: origin.exact,
            rounded: origin.rounded,
        }
    }

    fn into_origin(self) -> Origin {
        Origin {
            exact: self.exact,
            rounded: self.rounded,
        }
    }
}

/// Node to record, in an open-addressed table keyed by the record's node.
pub(crate) struct NodeIndex {
    slots: Vec<u32>,
    len: u32,
}

impl NodeIndex {
    fn hash(node: NodeId) -> usize {
        let mut value = node.raw().wrapping_mul(0x9E37_79B9);
        value ^= value >> 16;
        value as usize
    }

    pub(super) fn build(records: &Records) -> Self {
        let count = records.blocks.len() as usize;
        let capacity = if count == 0 {
            0
        } else {
            (count * 4 / 3 + 1).next_power_of_two()
        };
        let mut index = Self {
            slots: vec![EMPTY; capacity],
            len: 0,
        };
        for (id, block) in records.blocks.live() {
            if block.flags & RECORD_ANONYMOUS != 0 {
                continue;
            }
            index.insert(records, id, block.node);
        }
        index
    }

    fn insert(&mut self, records: &Records, id: u32, node: NodeId) {
        if self.slots.is_empty() {
            return;
        }
        let mask = self.slots.len() - 1;
        let mut slot = Self::hash(node) & mask;
        loop {
            let current = self.slots[slot];
            if current == EMPTY {
                self.slots[slot] = id;
                self.len += 1;
                return;
            }
            if records
                .blocks
                .get(current)
                .is_some_and(|block| block.node == node)
            {
                return;
            }
            slot = (slot + 1) & mask;
        }
    }

    pub(super) fn get(&self, records: &Records, node: NodeId) -> Option<u32> {
        if self.slots.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut slot = Self::hash(node) & mask;
        loop {
            let id = self.slots[slot];
            if id == EMPTY {
                return None;
            }
            if records
                .blocks
                .get(id)
                .is_some_and(|block| block.node == node)
            {
                return Some(id);
            }
            slot = (slot + 1) & mask;
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.slots.len() * size_of::<u32>()
    }

    pub(crate) fn slots(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn len(&self) -> u32 {
        self.len
    }
}

impl<'a> crate::view::RecordRead<'a> {
    /// Build the style table and node index that read the records of `layout`.
    pub(crate) fn of(layout: &'a super::RecordLayout, doc: &'a Document) -> Self {
        let records = &layout.records;
        Self {
            records,
            styles: ReadStyles::new(Styles::new(doc), doc, records),
            index: NodeIndex::build(records),
        }
    }
}

/// A style id that points into `ReadStyles::extra` rather than the sweep's table.
const EXTRA: u32 = 1 << 31;

/// The sweep's style table with one style per block record.
pub(crate) struct ReadStyles<'a> {
    styles: Styles<'a>,
    ids: Vec<u32>,
    extra: Vec<BoxStyle>,
}

impl<'a> ReadStyles<'a> {
    pub(super) fn new(mut styles: Styles<'a>, doc: &Document, records: &Records) -> Self {
        let mut ids = vec![u32::MAX; records.blocks.len() as usize];
        for (id, block) in records.blocks.live() {
            if let Some(el) = doc.element(block.node) {
                if let Some(style) = styles.of(el) {
                    ids[id as usize] = style;
                }
            }
        }
        let mut read = Self {
            styles,
            ids,
            extra: Vec::new(),
        };
        let mut progress = true;
        while progress {
            progress = false;
            for (id, block) in records.blocks.live() {
                if read.ids[id as usize] != u32::MAX {
                    continue;
                }
                let style = read.missing_style(doc, block);
                if let Some(style) = style {
                    read.ids[id as usize] = read.push_extra(style);
                    progress = true;
                }
            }
        }
        read
    }

    fn push_extra(&mut self, style: BoxStyle) -> u32 {
        let id = EXTRA | self.extra.len() as u32;
        self.extra.push(style);
        id
    }

    fn missing_style(&self, doc: &Document, block: &BlockRecord) -> Option<BoxStyle> {
        if block.flags & (RECORD_BEFORE | RECORD_AFTER) != 0 {
            let pseudo = if block.flags & RECORD_BEFORE != 0 {
                PseudoElement::Before
            } else {
                PseudoElement::After
            };
            let computed = doc.probe_pseudo_style(block.node, pseudo)?;
            return Some(extract_box_style(&computed));
        }
        if block.flags & RECORD_ANONYMOUS != 0 {
            let parent = self.style(block.parent)?;
            return Some(BoxStyle::inherited_for_anonymous(
                parent,
                DisplayMode::Block,
            ));
        }
        if doc.element(block.node).is_none() && doc.text(block.node).is_some() {
            let parent = self.style(block.parent)?;
            return Some(text_style(parent));
        }
        None
    }

    pub(crate) fn doc(&self) -> &'a Document {
        self.styles.doc()
    }

    pub(super) fn style(&self, record: u32) -> Option<&BoxStyle> {
        let id = *self.ids.get(record as usize)?;
        if id == u32::MAX {
            return None;
        }
        if id & EXTRA != 0 {
            return self.extra.get((id & !EXTRA) as usize);
        }
        Some(&self.styles.get(id).style)
    }

    pub(super) fn style_index(&self, record: u32) -> Option<usize> {
        let id = *self.ids.get(record as usize)?;
        if id == u32::MAX {
            return None;
        }
        Some(if id & EXTRA != 0 {
            self.styles.len() + (id & !EXTRA) as usize
        } else {
            id as usize
        })
    }

    pub(super) fn style_count(&self) -> usize {
        self.styles.len() + self.extra.len()
    }

    pub(super) fn style_at(&self, index: usize) -> Option<&BoxStyle> {
        if index < self.styles.len() {
            Some(&self.styles.get(index as u32).style)
        } else {
            self.extra.get(index - self.styles.len())
        }
    }
}

fn text_style(base: &BoxStyle) -> BoxStyle {
    if base.display == DisplayMode::Inline
        && base.position == PositionKind::Static
        && base.float == FloatSide::None
    {
        return base.clone();
    }
    super::generated::inline_text_style(base)
}

/// Geometry over the sweep's block records.
#[derive(Clone, Copy)]
pub(crate) struct RecordView<'a> {
    pub(super) doc: &'a Document,
    styles: &'a ReadStyles<'a>,
    pub(super) records: &'a Records,
    pub(super) index: &'a NodeIndex,
    fragments: Option<&'a FragmentTree>,
}

impl<'a> RecordView<'a> {
    pub(crate) fn new(
        doc: &'a Document,
        styles: &'a ReadStyles<'a>,
        records: &'a Records,
        index: &'a NodeIndex,
        fragments: Option<&'a FragmentTree>,
    ) -> Self {
        Self {
            doc,
            styles,
            records,
            index,
            fragments,
        }
    }

    pub(crate) fn old_fragments(&self) -> Option<&'a FragmentTree> {
        self.fragments
    }

    pub(crate) fn old_fragment(&self, piece: RecordPiece) -> Option<FragmentId> {
        let node = self.block(piece)?.node;
        let fragments = self.fragments?;
        fragments
            .fragments_for_node(node)
            .first()
            .copied()
            .or_else(|| fragments.inline_fragment_for_node(node))
    }

    pub(super) fn block(&self, piece: RecordPiece) -> Option<&'a BlockRecord> {
        self.records.blocks.get(piece.0)
    }

    pub(crate) fn style(&self, record: u32) -> Option<&'a BoxStyle> {
        self.styles.style(record)
    }

    /// The box style of a record piece, from the style table.
    pub(crate) fn box_style(&self, piece: RecordPiece) -> Option<&'a BoxStyle> {
        self.style(piece.0)
    }

    /// The DOM node whose computed style the record uses; anonymous and pseudo boxes have none.
    pub(crate) fn style_node(&self, piece: RecordPiece) -> Option<NodeId> {
        let block = self.block(piece)?;
        let generated = block.flags & (RECORD_ANONYMOUS | RECORD_BEFORE | RECORD_AFTER);
        (generated == 0).then_some(block.node)
    }

    pub(super) fn style_index(&self, record: u32) -> Option<usize> {
        self.styles.style_index(record)
    }

    pub(super) fn style_count(&self) -> usize {
        self.styles.style_count()
    }

    pub(super) fn style_at(&self, index: usize) -> Option<&BoxStyle> {
        self.styles.style_at(index)
    }

    pub(crate) fn first_piece(&self, node: NodeId) -> Option<RecordPiece> {
        self.index.get(self.records, node).map(RecordPiece)
    }

    pub(crate) fn node(&self, piece: RecordPiece) -> Option<NodeId> {
        self.block(piece).map(|block| block.node)
    }

    pub(crate) fn parent(&self, piece: RecordPiece) -> Option<RecordPiece> {
        let block = self.block(piece)?;
        (block.parent != NO_RECORD).then_some(RecordPiece(block.parent))
    }

    pub(crate) fn children(&self, piece: RecordPiece) -> RecordChildren<'a> {
        self.children_with(piece, true)
    }

    /// The live children of a record in document order, out-of-flow boxes included.
    pub(crate) fn all_children(&self, piece: RecordPiece) -> RecordChildren<'a> {
        self.children_with(piece, false)
    }

    fn children_with(&self, piece: RecordPiece, skip_positioned: bool) -> RecordChildren<'a> {
        let blocks: &'a Chunks<BlockRecord> = &self.records.blocks;
        let end = blocks.get(piece.0).map_or(0, |block| block.end);
        RecordChildren {
            blocks,
            end,
            next: piece.0.saturating_add(1),
            skip_positioned,
        }
    }

    pub(crate) fn root(&self) -> Option<RecordPiece> {
        self.roots().next()
    }

    pub(crate) fn next_sibling(&self, piece: RecordPiece) -> Option<RecordPiece> {
        self.next_sibling_with(piece, true)
    }

    /// The next live sibling in document order, out-of-flow boxes included.
    pub(crate) fn next_paint_sibling(&self, piece: RecordPiece) -> Option<RecordPiece> {
        self.next_sibling_with(piece, false)
    }

    fn next_sibling_with(&self, piece: RecordPiece, skip_positioned: bool) -> Option<RecordPiece> {
        let parent = self.parent(piece)?;
        let mut after = false;
        for child in self.children_with(parent, skip_positioned) {
            if after {
                return Some(child);
            }
            after = child.0 == piece.0;
        }
        None
    }

    pub(crate) fn len(&self) -> u32 {
        self.records.blocks.len()
    }

    /// Whether the box is out of flow, relatively offset or sticky.
    pub(crate) fn is_positioned(&self, piece: RecordPiece) -> Option<bool> {
        Some(self.style(piece.0)?.position != PositionKind::Static)
    }

    /// Whether the box is a float, which an out-of-flow box never is.
    pub(crate) fn is_float(&self, piece: RecordPiece) -> Option<bool> {
        let style = self.style(piece.0)?;
        let out_of_flow = matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
        Some(matches!(style.float, FloatSide::Left | FloatSide::Right) && !out_of_flow)
    }

    fn is_flex_or_grid_item(&self, piece: RecordPiece) -> bool {
        self.parent(piece)
            .and_then(|parent| self.style(parent.0))
            .is_some_and(|style| {
                matches!(
                    style.display,
                    DisplayMode::Flex
                        | DisplayMode::InlineFlex
                        | DisplayMode::Grid
                        | DisplayMode::InlineGrid
                )
            })
    }

    pub(crate) fn is_stacking_context(&self, piece: RecordPiece) -> Option<bool> {
        let style = self.style(piece.0)?;
        Some(style.creates_stacking_context(self.is_flex_or_grid_item(piece)))
    }

    /// Text and inline-level displays share a line with their siblings.
    pub(crate) fn is_inline_level(&self, piece: RecordPiece) -> Option<bool> {
        let style = self.style(piece.0)?;
        let inline = BoxKind::from_display(style.display)
            .is_some_and(|kind| is_inline_level_box(kind, style.display));
        Some(self.doc.text(self.block(piece)?.node).is_some() || inline)
    }

    pub(crate) fn skips_contents(&self, piece: RecordPiece) -> Option<bool> {
        Some(self.style(piece.0)?.skips_contents())
    }

    /// Whether the box is a table, table row or table cell, as the old fragments flag it.
    pub(crate) fn is_table_part(&self, piece: RecordPiece) -> Option<bool> {
        let style = self.style(piece.0)?;
        Some(matches!(
            style.display,
            DisplayMode::TableCell | DisplayMode::Table | DisplayMode::TableRow
        ))
    }

    pub(crate) fn visibility_hidden(&self, piece: RecordPiece) -> Option<bool> {
        Some(self.style(piece.0)?.visibility_hidden())
    }

    /// The z-index of a positioned box or a flex or grid item; other boxes paint at zero.
    pub(crate) fn z_index(&self, piece: RecordPiece) -> Option<i32> {
        let style = self.style(piece.0)?;
        let applies = style.position != PositionKind::Static || self.is_flex_or_grid_item(piece);
        applies.then(|| style.z_index()).flatten()
    }

    /// The pseudo-element whose generated box this record holds, from the record's flags.
    pub(crate) fn pseudo_source(&self, piece: RecordPiece) -> Option<PseudoSource> {
        let block = self.block(piece)?;
        let pseudo = match block.flags & (RECORD_BEFORE | RECORD_AFTER) {
            RECORD_BEFORE => PseudoElement::Before,
            RECORD_AFTER => PseudoElement::After,
            _ => return None,
        };
        Some(PseudoSource {
            origin: block.node,
            pseudo,
            parent: None,
        })
    }

    /// Whether the piece or an anonymous block of its node holds a paragraph's lines.
    pub(crate) fn has_lines(&self, piece: RecordPiece) -> Option<bool> {
        let block = self.block(piece)?;
        let end = block.end.max(piece.0 + 1);
        let paragraphs = &self.records.paragraphs;
        for index in 0..paragraphs.len() {
            let Some(paragraph) = paragraphs.get(index) else {
                continue;
            };
            let inside = paragraph.block > piece.0 && paragraph.block < end;
            let anonymous = inside
                && self
                    .records
                    .blocks
                    .get(paragraph.block)
                    .is_some_and(|other| other.node == block.node);
            if paragraph.block == piece.0 || anonymous {
                return Some(true);
            }
        }
        Some(false)
    }

    pub(crate) fn is_live(&self, piece: RecordPiece) -> bool {
        self.records
            .blocks
            .get(piece.0)
            .is_some_and(|block| block.flags & RECORD_DEAD == 0)
    }

    fn chain(&self, piece: RecordPiece) -> Option<SmallVec<[u32; 16]>> {
        let mut chain = SmallVec::new();
        let mut current = piece.0;
        loop {
            let block = self.records.blocks.get(current)?;
            chain.push(current);
            if block.parent == NO_RECORD {
                return Some(chain);
            }
            current = block.parent;
        }
    }

    /// Top captions sit above a row, group or cell, which stores its offset from the table top.
    fn caption_offset(&self, child: u32, parent: u32) -> f32 {
        let section = self.style(child).is_some_and(|style| {
            matches!(
                style.display,
                DisplayMode::TableRow
                    | DisplayMode::TableRowGroup
                    | DisplayMode::TableHeaderGroup
                    | DisplayMode::TableFooterGroup
                    | DisplayMode::TableCell
            )
        });
        if section {
            self.records.captions.get(parent).copied().unwrap_or(0.0)
        } else {
            0.0
        }
    }

    fn moved_origin(&self, block: BlockRecord, id: u32, parent_id: u32, parent: Origin) -> Origin {
        let offset = self.caption_offset(id, parent_id);
        if offset == 0.0 {
            return block.rounded(parent).1;
        }
        let mut moved = block;
        moved.y += offset;
        moved.rounded(parent).1
    }

    fn rounded_with_origin(&self, piece: RecordPiece) -> Option<(PhysicalRect, Origin)> {
        let chain = self.chain(piece)?;
        let mut parent = Origin::default();
        let mut result = None;
        let mut parent_id = NO_RECORD;
        for &id in chain.iter().rev() {
            let block = *self.records.blocks.get(id)?;
            let (rect, _) = block.rounded(parent);
            let origin = self.moved_origin(block, id, parent_id, parent);
            if id == piece.0 {
                result = Some((rect, origin));
            }
            parent = origin;
            parent_id = id;
        }
        result
    }

    pub(crate) fn origin(&self, piece: RecordPiece) -> Option<Placement> {
        let (_, origin) = self.rounded_with_origin(piece)?;
        Some(Placement::of(origin))
    }

    pub(crate) fn border_box(&self, piece: RecordPiece) -> Option<Rounded> {
        Some(Rounded(self.rounded_with_origin(piece)?.0))
    }

    /// Visit a piece and its live descendants, carrying the exact absolute position down.
    pub(crate) fn walk(
        &self,
        start: RecordPiece,
        parent: Placement,
        mut visit: impl FnMut(RecordPiece, PhysicalRect, Placement) -> bool,
    ) {
        let Some(first) = self.records.blocks.get(start.0) else {
            return;
        };
        let end_limit = first.end.max(start.0 + 1);
        let mut index = start.0;
        let mut origin = parent.into_origin();
        let mut stack: Vec<(u32, Origin)> = Vec::new();
        while index < end_limit {
            let Some(block) = self.records.blocks.get(index) else {
                break;
            };
            if block.flags & RECORD_DEAD != 0 {
                index = block.end;
            } else {
                let (rect, _) = block.rounded(origin);
                let child_origin = self.moved_origin(*block, index, block.parent, origin);
                let descend = visit(RecordPiece(index), rect, Placement::of(child_origin));
                if descend && block.end > index + 1 {
                    stack.push((block.end, origin));
                    origin = child_origin;
                    index += 1;
                } else {
                    index = block.end;
                }
            }
            while let Some(&(end, saved)) = stack.last() {
                if index < end {
                    break;
                }
                stack.pop();
                origin = saved;
            }
        }
    }

    fn roots(&self) -> impl Iterator<Item = RecordPiece> + 'a {
        self.records
            .blocks
            .live()
            .filter(|(_, block)| block.parent == NO_RECORD)
            .map(|(id, _)| RecordPiece(id))
    }

    fn containing_width(&self, id: u32) -> f32 {
        let viewport = self.doc.viewport().width;
        let Some(chain) = self.chain(RecordPiece(id)) else {
            return viewport;
        };
        let mut basis = viewport;
        for &id in chain.iter().rev().skip(1) {
            let Some(parent) = self.records.blocks.get(id) else {
                break;
            };
            let Some(style) = self.style(id) else {
                break;
            };
            let edges = resolve_edges(style, basis, WritingMode::HorizontalTb, Direction::Ltr);
            let edges_x = edges.padding[3] + edges.padding[1] + edges.border[3] + edges.border[1];
            basis = parent.width - edges_x;
        }
        basis
    }

    pub(crate) fn edges(&self, piece: RecordPiece) -> Option<Edges> {
        let style = self.style(piece.0)?;
        let basis = self.containing_width(piece.0);
        let resolved = resolve_edges(style, basis, WritingMode::HorizontalTb, Direction::Ltr);
        let physical = |edges: [f32; 4]| PhysicalEdges {
            top: edges[0],
            right: edges[1],
            bottom: edges[2],
            left: edges[3],
        };
        let border = self
            .records
            .borders
            .get(piece.0)
            .copied()
            .unwrap_or_else(|| physical(resolved.border));
        Some(Edges {
            border,
            padding: physical(resolved.padding),
        })
    }

    fn specified_margins(&self, style: &BoxStyle, basis: f32) -> PhysicalEdges {
        let values = style
            .margin
            .map(|value| value.resolve(Some(basis)).unwrap_or(0.0));
        PhysicalEdges {
            top: values[0],
            right: values[1],
            bottom: values[2],
            left: values[3],
        }
    }

    pub(crate) fn margin(&self, piece: RecordPiece) -> Option<PhysicalEdges> {
        let block = self.block(piece)?;
        if let Some(&margins) = self.records.margins.get(piece.0) {
            return Some(margins);
        }
        let style = self.style(piece.0)?;
        let basis = self.containing_width(piece.0);
        if block.flags & (RECORD_ATOMIC | RECORD_FLOATED) != 0 {
            return Some(self.specified_margins(style, basis));
        }
        if let Some(parent) = self.parent(piece) {
            if let Some(parent_style) = self.style(parent.0) {
                let items = matches!(
                    parent_style.display,
                    DisplayMode::Flex
                        | DisplayMode::InlineFlex
                        | DisplayMode::Grid
                        | DisplayMode::InlineGrid
                );
                if items {
                    return Some(self.specified_margins(style, basis));
                }
                let table = matches!(
                    parent_style.display,
                    DisplayMode::Table | DisplayMode::InlineTable
                );
                let table_part = matches!(
                    parent_style.display,
                    DisplayMode::TableRowGroup
                        | DisplayMode::TableHeaderGroup
                        | DisplayMode::TableFooterGroup
                        | DisplayMode::TableRow
                );
                if table || table_part {
                    return match style.display {
                        DisplayMode::TableRow
                        | DisplayMode::TableRowGroup
                        | DisplayMode::TableHeaderGroup
                        | DisplayMode::TableFooterGroup => Some(PhysicalEdges::default()),
                        DisplayMode::TableCaption if table => {
                            Some(self.specified_margins(style, self.block(parent)?.width))
                        }
                        _ => Some(self.specified_margins(style, basis)),
                    };
                }
            }
        }
        let dir = if block.parent == NO_RECORD {
            style.direction
        } else {
            self.style(block.parent)
                .map_or(style.direction, |style| style.direction)
        };
        let used = resolve_in(style, basis, None, dir, None);
        let margins = style.margin.map(|value| value.resolve(Some(basis)));
        let (left, right) = if style.width.is_auto() && margins[1].is_some() && margins[3].is_some()
        {
            (margins[3].unwrap_or(0.0), margins[1].unwrap_or(0.0))
        } else {
            (
                used.margin_left,
                basis - (used.width + used.edges_x) - used.margin_left,
            )
        };
        Some(PhysicalEdges {
            top: block.margin_top,
            right,
            bottom: block.margin_bottom,
            left,
        })
    }

    pub(crate) fn padding_box(&self, piece: RecordPiece) -> Option<Rounded> {
        let rect = self.border_box(piece)?.0;
        let border = self.edges(piece)?.border;
        Some(Rounded(inset_rect(rect, border)))
    }

    pub(crate) fn content_box(&self, piece: RecordPiece) -> Option<Rounded> {
        let rect = self.padding_box(piece)?.0;
        let padding = self.edges(piece)?.padding;
        Some(Rounded(inset_rect(rect, padding)))
    }

    pub(crate) fn doc_position(&self, piece: RecordPiece) -> Option<PhysicalPoint> {
        let origin = self.origin(piece)?;
        Some(PhysicalPoint {
            x: origin.rounded.0,
            y: origin.rounded.1,
        })
    }

    pub(crate) fn absolute_layout_rect(&self, piece: RecordPiece) -> Option<PhysicalRect> {
        let (rect, origin) = self.rounded_with_origin(piece)?;
        Some(PhysicalRect {
            x: origin.rounded.0,
            y: origin.rounded.1,
            width: rect.width,
            height: rect.height,
        })
    }
}
