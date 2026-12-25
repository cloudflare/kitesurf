// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Geometry answers read from the sweep's records, beside the old FragmentTree answers.

use std::cell::OnceCell;
use std::mem::size_of;
use std::sync::Arc;

use smallvec::SmallVec;
use style::selector_parser::PseudoElement;
use wave_dom::element::ElementData;
use wave_dom::{Document, NodeId};

use super::flow::resolve_in;
use super::record::{
    BlockRecord, Chunks, Origin, NO_RECORD, RECORD_AFTER, RECORD_ANONYMOUS, RECORD_ATOMIC,
    RECORD_BEFORE, RECORD_DEAD, RECORD_FLOATED, RECORD_POSITIONED,
};
use super::walk::Records;
use crate::box_tree::{is_inline_level_box, BoxKind, PseudoSource};
use super::read_scroll::ScrollView;
use super::read_transform::RecordTransform;
use crate::fc::block::resolve_edges;
use crate::fragment::{inset_rect, FragmentTree};
use crate::geometry::{
    Direction, PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize, WritingMode,
};
use crate::query::{self, ScrollMetrics, ScrollState};
use crate::style_extract::{
    extract_box_style, AlignValue, BoxStyle, DisplayMode, FloatSide, LengthPct, PositionKind,
};
use crate::view::{Edges, RecordRead, Rounded};
use crate::FragmentId;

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
#[derive(Debug)]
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

    pub(crate) fn build(records: &Records) -> Self {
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

impl super::RecordLayout {
    /// The block records of this layout, for the readers over them.
    pub(crate) fn read_records(&self) -> &Records {
        &self.records
    }

    /// The root block record, for scroll keys when there are no fragments.
    pub(crate) fn root_record(&self) -> Option<u32> {
        self.records
            .blocks
            .live()
            .find(|(_, block)| block.parent == NO_RECORD)
            .map(|(id, _)| id)
    }
}

/// The sweep's style table with one style per block record, filled on demand.
#[derive(Debug)]
pub(crate) struct ReadStyles {
    slots: Vec<OnceCell<Option<Arc<BoxStyle>>>>,
    paragraph_blocks: OnceCell<Vec<(u32, NodeId)>>,
}

impl ReadStyles {
    pub(crate) fn new(records: &Records) -> Self {
        let mut slots = Vec::with_capacity(records.blocks.len() as usize);
        slots.resize_with(records.blocks.len() as usize, OnceCell::new);
        Self {
            slots,
            paragraph_blocks: OnceCell::new(),
        }
    }

    /// Blocks holding paragraphs with their node, sorted by block id for binary search.
    fn paragraph_blocks(&self, records: &Records) -> &[(u32, NodeId)] {
        self.paragraph_blocks.get_or_init(|| {
            let mut list: Vec<(u32, NodeId)> = records
                .paragraphs
                .iter()
                .filter_map(|paragraph| {
                    let block = records.blocks.get(paragraph.block)?;
                    Some((paragraph.block, block.node))
                })
                .collect();
            list.sort_unstable();
            list.dedup();
            list
        })
    }

    pub(super) fn style<'s>(
        &'s self,
        doc: &Document,
        records: &Records,
        record: u32,
    ) -> Option<&'s BoxStyle> {
        let slot = self.slots.get(record as usize)?;
        slot.get_or_init(|| self.compute(doc, records, record))
            .as_deref()
    }

    fn compute(&self, doc: &Document, records: &Records, record: u32) -> Option<Arc<BoxStyle>> {
        let block = records.blocks.get(record)?;
        if block.flags & RECORD_DEAD != 0 {
            return None;
        }
        if let Some(el) = doc.element(block.node) {
            if let Some(style) = element_style(el) {
                return Some(style);
            }
        }
        if block.flags & (RECORD_BEFORE | RECORD_AFTER) != 0 {
            let pseudo = if block.flags & RECORD_BEFORE != 0 {
                PseudoElement::Before
            } else {
                PseudoElement::After
            };
            let computed = doc.probe_pseudo_style(block.node, pseudo)?;
            return Some(Arc::new(extract_box_style(&computed)));
        }
        if block.flags & RECORD_ANONYMOUS != 0 {
            let parent = self.style(doc, records, block.parent)?;
            return Some(Arc::new(BoxStyle::inherited_for_anonymous(
                parent,
                DisplayMode::Block,
            )));
        }
        if doc.element(block.node).is_none() && doc.text(block.node).is_some() {
            let parent = self.style(doc, records, block.parent)?;
            return Some(Arc::new(text_style(parent)));
        }
        None
    }

    pub(super) fn style_index(
        &self,
        doc: &Document,
        records: &Records,
        record: u32,
    ) -> Option<usize> {
        self.style(doc, records, record)?;
        Some(record as usize)
    }

    pub(super) fn style_count(&self) -> usize {
        self.slots.len()
    }

    pub(super) fn style_at<'s>(
        &'s self,
        doc: &Document,
        records: &Records,
        index: usize,
    ) -> Option<&'s BoxStyle> {
        u32::try_from(index)
            .ok()
            .and_then(|record| self.style(doc, records, record))
    }
}

/// The sweep's style of one element, extracted the way the layout table makes it.
fn element_style(el: &ElementData) -> Option<Arc<BoxStyle>> {
    let data = el.stylo_data.borrow();
    let computed = data.styles.get_primary()?;
    let mut style = Arc::new(extract_box_style(computed));
    let flows = !matches!(
        style.display,
        DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid
    );
    if flows && el.ns.is_html() && &*el.local_name == "button" {
        let style = Arc::make_mut(&mut style);
        style.rare_mut().align_content = AlignValue::Center;
        if let Some(rare) = style.rare.as_mut().filter(|rare| rare.align_content_unsafe) {
            Arc::make_mut(rare).align_content_unsafe = false;
        }
    }
    Some(style)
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
    styles: &'a ReadStyles,
    pub(super) records: &'a Records,
    pub(super) index: &'a NodeIndex,
    fragments: Option<&'a FragmentTree>,
}

impl<'a> RecordView<'a> {
    pub(crate) fn new(
        doc: &'a Document,
        styles: &'a ReadStyles,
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
        self.styles.style(self.doc, self.records, record)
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
        self.styles.style_index(self.doc, self.records, record)
    }

    pub(super) fn style_count(&self) -> usize {
        self.styles.style_count()
    }

    pub(super) fn style_at(&self, index: usize) -> Option<&'a BoxStyle> {
        self.styles.style_at(self.doc, self.records, index)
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
        let skipped = RECORD_DEAD
            | if skip_positioned {
                RECORD_POSITIONED
            } else {
                0
            };
        let block = self.records.blocks.get(piece.0)?;
        if block.flags & skipped != 0 {
            return None;
        }
        let parent = block.parent;
        if parent == NO_RECORD || piece.0 <= parent {
            return None;
        }
        let parent_end = self.records.blocks.get(parent)?.end;
        let mut next = block.end.max(piece.0.saturating_add(1));
        while next < parent_end {
            let sibling = self.records.blocks.get(next)?;
            let index = next;
            next = sibling.end.max(next + 1);
            if sibling.flags & skipped != 0 {
                continue;
            }
            return Some(RecordPiece(index));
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
        let list = self.styles.paragraph_blocks(self.records);
        let after = list.partition_point(|&(id, _)| id <= piece.0);
        if after > 0 && list[after - 1].0 == piece.0 {
            return Some(true);
        }
        let stop = list.partition_point(|&(id, _)| id < end);
        let anonymous = list
            .get(after..stop)
            .is_some_and(|entries| entries.iter().any(|&(_, node)| node == block.node));
        Some(anonymous)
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
        let Some(offset) = self.records.captions.get(parent).copied() else {
            return 0.0;
        };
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
            offset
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
        let mut stack: SmallVec<[(u32, Origin); 16]> = SmallVec::new();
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
        let physical = |edges: [f32; 4]| PhysicalEdges {
            top: edges[0],
            right: edges[1],
            bottom: edges[2],
            left: edges[3],
        };
        let padding = style.padding();
        let stored = self.records.borders.get(piece.0).copied();
        let (border, padding) = if padding
            .iter()
            .all(|value| matches!(value, LengthPct::Px(_)))
        {
            let px = padding.map(|value| match value {
                LengthPct::Px(px) => px.max(0.0),
                _ => 0.0,
            });
            let border =
                stored.unwrap_or_else(|| physical(style.border.map(|value| value.max(0.0))));
            (border, physical(px))
        } else {
            let basis = self.containing_width(piece.0);
            let resolved = resolve_edges(style, basis, WritingMode::HorizontalTb, Direction::Ltr);
            let border = stored.unwrap_or_else(|| physical(resolved.border));
            (border, physical(resolved.padding))
        };
        Some(Edges { border, padding })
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

fn axis_overflow_excess(extent: f32, border_box: f32, border_end: f32, raw: f32) -> f32 {
    if extent > border_box {
        return (extent - border_box + border_end).max(0.0);
    }
    if border_end > 0.0 && raw >= border_box - 0.01 {
        return border_end;
    }
    0.0
}

/// Record answers for the queries that the old fragment tree still serves.
impl<'a> RecordRead<'a> {
    pub(crate) fn view(&self) -> RecordView<'a> {
        RecordView::new(self.doc, self.styles, self.records, self.index, None)
    }

    pub(super) fn transform(&self, view: RecordView<'a>) -> &RecordTransform<'a> {
        self.transform
            .get_or_init(|| RecordTransform::new(self.doc, view, self.records, self.index))
    }

    /// The box kind of a record piece, from its node, style and children.
    pub(crate) fn box_kind(&self, id: u32) -> Option<BoxKind> {
        let block = self.records.blocks.get(id)?;
        if block.flags & RECORD_DEAD != 0 {
            return None;
        }
        if self.doc.text(block.node).is_some() {
            return Some(BoxKind::Text);
        }
        let view = self.view();
        let style = view.style(id)?;
        let display = style.display;
        if block.flags & RECORD_ANONYMOUS != 0 && block.flags & (RECORD_BEFORE | RECORD_AFTER) == 0
        {
            return Some(BoxKind::AnonymousBlock);
        }
        let Some(el) = self.doc.element(block.node) else {
            return BoxKind::from_display(display);
        };
        let holds = view.all_children(RecordPiece(id)).next().is_some();
        crate::box_builder::box_kind_for_element(self.doc, block.node, el, display, holds)
    }

    /// The pseudo-element that generated a record piece or wraps it.
    pub(crate) fn hit_pseudo(&self, id: u32) -> Option<PseudoElement> {
        let view = self.view();
        let mut current = Some(RecordPiece(id));
        while let Some(piece) = current {
            if let Some(source) = view.pseudo_source(piece) {
                return Some(source.pseudo);
            }
            if view.style_node(piece).is_some() {
                return None;
            }
            let block = view.block(piece)?;
            current = (block.parent != NO_RECORD).then_some(RecordPiece(block.parent));
        }
        None
    }

    /// ResizeObserver boxes `[content_w, content_h, border_w, border_h]` from the records.
    pub(crate) fn resize_observer_boxes(&self, node: NodeId) -> Option<[f32; 4]> {
        let view = self.view();
        let piece = view.first_piece(node)?;
        let Rounded(rect) = view.border_box(piece)?;
        let edges = view.edges(piece)?;
        let content_w = (rect.width
            - edges.border.left
            - edges.border.right
            - edges.padding.left
            - edges.padding.right)
            .max(0.0);
        let content_h = (rect.height
            - edges.border.top
            - edges.border.bottom
            - edges.padding.top
            - edges.padding.bottom)
            .max(0.0);
        Some([content_w, content_h, rect.width, rect.height])
    }

    /// Visit the records below `start` with the matrix that places each one, composed on the way
    /// down from `start_matrix`.
    pub(crate) fn visit_placed(
        &self,
        start: u32,
        start_matrix: [f32; 6],
        visit: &mut dyn FnMut(u32, [f32; 6]) -> bool,
    ) {
        let view = self.view();
        let transform = self.transform(view);
        let root = RecordPiece(start);
        let mut stack: SmallVec<[(RecordPiece, [f32; 6]); 16]> = SmallVec::new();
        stack.extend(view.all_children(root).map(|child| (child, start_matrix)));
        while let Some((piece, outer)) = stack.pop() {
            let Some(Rounded(rect)) = view.border_box(piece) else {
                continue;
            };
            let position = query::mat_translate(rect.x, rect.y);
            let own = match transform.transform_of(piece) {
                Some(matrix) => {
                    let origin = transform.transform_origin_pct(piece).unwrap_or([0.5, 0.5]);
                    let (ox, oy) = (rect.width * origin[0], rect.height * origin[1]);
                    query::mat_mul(position, query::transform_about(matrix, ox, oy))
                }
                None => position,
            };
            let matrix = query::mat_mul(outer, own);
            if visit(piece.0, matrix) {
                stack.extend(view.all_children(piece).map(|child| (child, matrix)));
            }
        }
    }

    fn transformed_scroll_extent(
        &self,
        container: RecordPiece,
        view: RecordView<'a>,
        scroll_view: &ScrollView<'_, '_>,
    ) -> (f32, f32) {
        let transform = self.transform(view);
        if !transform.has_any_transform() {
            return (0.0, 0.0);
        }
        let mut max_x = 0.0f32;
        let mut max_y = 0.0f32;
        let mut has_transform = false;
        self.visit_placed(container.0, query::IDENTITY, &mut |id, matrix| {
            let piece = RecordPiece(id);
            if scroll_view.is_fixed_position(piece).unwrap_or(false) {
                return false;
            }
            if transform.transform_of(piece).is_some() {
                has_transform = true;
            }
            let Some(Rounded(rect)) = view.border_box(piece) else {
                return false;
            };
            let local = query::rect(0.0, 0.0, rect.width, rect.height);
            let bbox = query::transform_local_rect(matrix, local);
            max_x = max_x.max(bbox.x + bbox.width);
            max_y = max_y.max(bbox.y + bbox.height);
            !scroll_view.clips_overflow(piece).unwrap_or(false)
        });
        if has_transform {
            (max_x, max_y)
        } else {
            (0.0, 0.0)
        }
    }

    /// Client and scroll metrics of a node from the records.
    pub(crate) fn scroll_metrics(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<ScrollMetrics> {
        let view = self.view();
        let piece = view.first_piece(node)?;
        let Rounded(rect) = view.border_box(piece)?;
        let edges = view.edges(piece)?;
        let scroll_view: ScrollView<'a, 'static> =
            ScrollView::without_text(self.doc, self.records, view);
        let fallback = PhysicalSize {
            width: rect.width,
            height: rect.height,
        };
        let mut overflow = scroll_view.scroll_overflow(piece).unwrap_or(fallback);
        let (extent_w, extent_h) = self.transformed_scroll_extent(piece, view, &scroll_view);
        overflow.width = overflow.width.max(extent_w);
        overflow.height = overflow.height.max(extent_h);
        let border = edges.border;
        let client_width = (rect.width - border.left - border.right).max(0.0);
        let client_height = (rect.height - border.top - border.bottom).max(0.0);
        let offset =
            FragmentId::from_index(piece.0).map_or(PhysicalPoint::default(), |id| scroll.get(id));
        Some(ScrollMetrics {
            client_width,
            client_height,
            scroll_width: overflow.width.max(client_width),
            scroll_height: overflow.height.max(client_height),
            scroll_left: offset.x,
            scroll_top: offset.y,
        })
    }

    /// Scrollable overflow excess of a node's children, as the old fragment answer gives it.
    pub(crate) fn scroll_excess_from_metrics(
        &self,
        node: NodeId,
        metrics: ScrollMetrics,
    ) -> Option<(f32, f32)> {
        let view = self.view();
        let piece = view.first_piece(node)?;
        let Rounded(rect) = view.border_box(piece)?;
        let border = view.edges(piece)?.border;
        let scroll_view: ScrollView<'a, 'static> =
            ScrollView::without_text(self.doc, self.records, view);
        let (raw_w, raw_h) = if border.right > 0.0 || border.bottom > 0.0 {
            let mut max_x = 0.0f32;
            let mut max_y = 0.0f32;
            for child in view.all_children(piece) {
                if scroll_view.is_fixed_position(child).unwrap_or(false) {
                    continue;
                }
                let Some(Rounded(child_rect)) = view.border_box(child) else {
                    continue;
                };
                let scroll = scroll_view.scroll_overflow(child).unwrap_or(PhysicalSize {
                    width: child_rect.width,
                    height: child_rect.height,
                });
                let clips = scroll_view.clips_overflow(child).unwrap_or(false);
                let (content_w, content_h) = if clips {
                    (child_rect.width, child_rect.height)
                } else {
                    (scroll.width, scroll.height)
                };
                let margin = view.margin(child).unwrap_or_default();
                max_x = max_x
                    .max(child_rect.x + content_w)
                    .max(child_rect.x + child_rect.width + margin.right);
                max_y = max_y
                    .max(child_rect.y + content_h)
                    .max(child_rect.y + child_rect.height + margin.bottom);
            }
            (max_x, max_y)
        } else {
            (0.0, 0.0)
        };
        Some((
            axis_overflow_excess(metrics.scroll_width, rect.width, border.right, raw_w),
            axis_overflow_excess(metrics.scroll_height, rect.height, border.bottom, raw_h),
        ))
    }
}
