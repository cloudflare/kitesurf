// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::ops::Range;

use smallvec::SmallVec;
use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId};

use crate::box_tree::{BoxKind, BoxTree, PseudoSource};
use crate::field_text::FieldText;
use crate::style_extract::BoxStyle;
use crate::fragment::{
    ColumnInfo, DetailedGridInfo, Fragment, FragmentChildren, FragmentGlyph, FragmentPayload,
    FragmentTree, LineBox, LineItem,
};
use crate::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::query::{self, RunText, ScrollState};
use crate::sweep::read::RecordChildren;
use crate::view_records::RecordSource;
use crate::{BoxId, FragmentId, LayoutEngine};

/// The high bit of a piece marks a record index; without it the low bits are a dense fragment
/// index, shifted past the records.
const RECORD_BIT: u32 = 1 << 31;

#[derive(Clone, Copy)]
pub struct LayoutView<'a> {
    fragments: &'a FragmentTree,
    boxes: Option<&'a BoxTree>,
    scroll: Option<&'a ScrollState>,
    engine: Option<&'a LayoutEngine>,
    records: Option<&'a RecordSource<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Piece(u32);

/// A piece under a point and the node a hit on it targets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Hit {
    pub piece: Piece,
    pub node: Option<NodeId>,
}

#[derive(Clone, Copy)]
pub struct PieceFacts {
    pub border: PhysicalRect,
    pub node: Option<NodeId>,
    pub first_child: Option<Piece>,
    pub next_sibling: Option<Piece>,
    pub is_stacking_context: bool,
    pub is_fixed_position: bool,
    pub is_positioned: bool,
    pub is_float: bool,
    pub is_inline_level: bool,
    pub clips_overflow: bool,
    pub skips_contents: bool,
    pub is_sticky: bool,
    pub transform: Option<[f32; 6]>,
}

/// Children of a piece from records, fragments, or nothing.
enum Children<'a> {
    Records(RecordChildren<'a>),
    Fragments(FragmentChildren<'a>, u32),
    Empty,
}

impl Iterator for Children<'_> {
    type Item = Piece;

    fn next(&mut self) -> Option<Piece> {
        match self {
            Children::Records(inner) => inner.next().map(|piece| Piece::of_record(piece.0)),
            Children::Fragments(inner, offset) => inner
                .next()
                .map(|id| Piece::of_fragment(id.index(), *offset)),
            Children::Empty => None,
        }
    }
}

impl From<Piece> for FragmentId {
    /// Only for paint's fragment-only view; record pieces have no fragment id here.
    #[inline]
    fn from(piece: Piece) -> Self {
        FragmentId::from_index(piece.index()).unwrap_or(FragmentId::FIRST)
    }
}

impl Piece {
    #[inline]
    pub fn index(self) -> u32 {
        self.0 & !RECORD_BIT
    }

    #[inline]
    fn record(self) -> Option<u32> {
        (self.0 & RECORD_BIT != 0).then_some(self.0 & !RECORD_BIT)
    }

    #[inline]
    fn of_record(index: u32) -> Self {
        Self(index | RECORD_BIT)
    }

    #[inline]
    fn of_fragment(index: u32, offset: u32) -> Self {
        Self(index + offset)
    }
}

/// What paints a piece's style: an element node or a pseudo-element's box id.
#[derive(Clone, Copy)]
pub enum StyleOwner {
    Node(NodeId),
    Pseudo(BoxId),
}

#[derive(Clone, Copy)]
pub struct Rounded(pub PhysicalRect);

#[derive(Clone, Copy)]
pub struct Edges {
    pub border: PhysicalEdges,
    pub padding: PhysicalEdges,
}

#[derive(Clone, Copy)]
pub struct Line<'a> {
    rect: PhysicalRect,
    baseline: f32,
    items: &'a [LineItem],
    offset: u32,
}

#[derive(Clone, Copy)]
pub enum ViewItem {
    TextRun {
        node: Option<NodeId>,
        generated_by: Option<BoxId>,
        font_id: u32,
        font_size_px: f32,
        glyph_start: u32,
        glyph_len: u32,
        source_start: u32,
        source_end: u32,
        x: f32,
        y: f32,
        width: f32,
        vertical: bool,
    },
    Decoration {
        node: Option<NodeId>,
        generated_by: Option<BoxId>,
        rect: PhysicalRect,
        margin_offset_x: f32,
    },
    Atomic {
        piece: Piece,
        x: f32,
        y: f32,
    },
}

impl<'a> Line<'a> {
    #[inline]
    pub fn rect(self) -> PhysicalRect {
        self.rect
    }

    #[inline]
    pub fn baseline(self) -> f32 {
        self.baseline
    }

    #[inline]
    pub fn items(self) -> impl Iterator<Item = ViewItem> + 'a {
        let offset = self.offset;
        self.items.iter().map(move |item| match item {
            LineItem::TextRun {
                node_id,
                generated_by,
                font_id,
                font_size_px,
                glyph_start,
                glyph_len,
                source_start,
                source_end,
                x,
                y,
                width,
                is_vertical,
                ..
            } => ViewItem::TextRun {
                node: *node_id,
                generated_by: *generated_by,
                font_id: *font_id,
                font_size_px: *font_size_px,
                glyph_start: *glyph_start,
                glyph_len: *glyph_len,
                source_start: *source_start,
                source_end: *source_end,
                x: *x,
                y: *y,
                width: *width,
                vertical: *is_vertical,
            },
            LineItem::InlineBoxDecoration {
                node_id,
                generated_by,
                rect,
                margin_offset_x,
                ..
            } => ViewItem::Decoration {
                node: *node_id,
                generated_by: *generated_by,
                rect: *rect,
                margin_offset_x: *margin_offset_x,
            },
            LineItem::AtomicBox { fragment_id, x, y } => ViewItem::Atomic {
                piece: Piece::of_fragment(fragment_id.index(), offset),
                x: *x,
                y: *y,
            },
        })
    }
}

impl LayoutEngine {
    pub fn view(&self) -> LayoutView<'_> {
        LayoutView {
            fragments: self.fragments(),
            boxes: Some(self.boxes()),
            scroll: Some(self.scroll()),
            engine: Some(self),
            records: None,
        }
    }
}

impl<'a> LayoutView<'a> {
    /// View over paint's layout records, which have no box tree or scroll state.
    /// Goes away with the switch to the new layout records.
    pub fn for_paint(fragments: &'a FragmentTree) -> Self {
        Self {
            fragments,
            boxes: None,
            scroll: None,
            engine: None,
            records: None,
        }
    }

    /// Wrap a layout id as a piece, for callers that still hold one.
    /// Goes away with the switch to the new layout records.
    #[inline]
    pub fn piece(self, id: FragmentId) -> Piece {
        self.fragment_piece(id)
    }

    #[inline]
    fn record_offset(self) -> u32 {
        self.records.map_or(0, |records| records.len())
    }

    #[inline]
    fn fragment_piece(self, id: FragmentId) -> Piece {
        Piece::of_fragment(id.index(), self.record_offset())
    }

    #[inline]
    fn piece_from_dense(self, index: u32) -> Piece {
        match self.records {
            Some(records) if index < records.len() => Piece::of_record(index),
            Some(_) => Piece(index - self.record_offset()),
            None => Piece(index),
        }
    }

    /// The fragment behind a piece: its own, or the bridge fragment of a record's node.
    #[inline]
    fn fragment_id(self, piece: Piece) -> Option<FragmentId> {
        if let Some(id) = piece.record() {
            let node = self.records?.node(id)?;
            return self
                .fragments
                .fragments_for_node(node)
                .first()
                .copied()
                .or_else(|| self.fragments.inline_fragment_for_node(node));
        }
        FragmentId::from_index(piece.index().checked_sub(self.record_offset())?)
    }

    #[inline]
    fn fragment(self, piece: Piece) -> Option<&'a Fragment> {
        self.fragments.get(self.fragment_id(piece)?)
    }

    #[inline]
    fn record_id(self, piece: Piece) -> Option<u32> {
        piece.record().filter(|_| self.records.is_some())
    }

    /// The element node or pseudo box that owns `piece`'s style.
    /// An inner fragment of a sticky pseudo box belongs to its outer fragment and is skipped.
    #[inline]
    pub fn style_owner(self, piece: Piece) -> Option<StyleOwner> {
        let fragment = self.fragment(piece)?;
        if let Some(node) = fragment.node_id {
            return Some(StyleOwner::Node(node));
        }
        let parent = fragment.parent.and_then(|id| self.fragments.get(id));
        let is_inner = parent.is_some_and(|parent| parent.box_id == fragment.box_id);
        (!is_inner).then_some(StyleOwner::Pseudo(fragment.box_id))
    }

    #[inline]
    pub fn own_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> + Clone + 'a {
        let offset = self.record_offset();
        self.fragments
            .fragments_for_node(node)
            .iter()
            .copied()
            .map(move |id| Piece::of_fragment(id.index(), offset))
    }

    #[inline]
    pub fn inline_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> + 'a {
        let offset = self.record_offset();
        self.fragments
            .inline_fragments_for_node(node)
            .map(move |id| Piece::of_fragment(id.index(), offset))
    }

    #[inline]
    pub fn first_piece(self, node: NodeId) -> Option<Piece> {
        if let Some(records) = self.records {
            if let Some(id) = records.first_piece(node) {
                return Some(Piece::of_record(id));
            }
        }
        self.own_pieces(node).next().or_else(|| {
            self.fragments
                .inline_fragment_for_node(node)
                .map(|id| self.fragment_piece(id))
        })
    }

    #[inline]
    pub fn has_split_parts(self, node: NodeId) -> bool {
        !self.fragments.split_parts(node).is_empty()
    }

    #[inline]
    pub fn is_stand_in(self, piece: Piece) -> bool {
        self.fragment_id(piece)
            .is_some_and(|id| self.fragments.stand_in_owner(id).is_some())
    }

    #[inline]
    pub fn stand_in_owner(self, piece: Piece) -> Option<Piece> {
        let id = self.fragment_id(piece)?;
        self.fragments
            .stand_in_owner(id)
            .map(|id| self.fragment_piece(id))
    }

    #[inline]
    pub fn split_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> {
        let offset = self.record_offset();
        self.fragments
            .split_parts(node)
            .into_iter()
            .map(move |id| Piece::of_fragment(id.index(), offset))
    }

    #[inline]
    pub fn split_block_node(self, piece: Piece) -> Option<NodeId> {
        self.fragments.split_block_node(self.fragment_id(piece)?)
    }

    #[inline]
    pub fn is_sticky(self, piece: Piece) -> bool {
        if let Some(id) = self.record_id(piece) {
            if let Some(sticky) = self.records.and_then(|records| records.is_sticky(id)) {
                return sticky;
            }
        }
        self.fragment(piece)
            .is_some_and(|fragment| matches!(fragment.payload(), FragmentPayload::Sticky(_)))
    }

    #[inline]
    pub fn is_table_part(self, piece: Piece) -> bool {
        self.fragment(piece)
            .is_some_and(|fragment| fragment.is_table_part())
    }

    #[inline]
    pub fn contains(self, piece: Piece) -> bool {
        if let Some(id) = self.record_id(piece) {
            return self.records.is_some_and(|records| records.is_live(id));
        }
        self.fragment(piece).is_some()
    }

    #[inline]
    pub fn is_evicted_inline(self, piece: Piece) -> bool {
        self.fragment(piece).is_some_and(|fragment| {
            matches!(fragment.payload(), FragmentPayload::EvictedInline { .. })
        })
    }

    #[inline]
    pub fn has_evicted(self) -> bool {
        self.fragments.has_evicted()
    }

    #[inline]
    pub fn has_field(self, node: NodeId) -> bool {
        self.fragments.field_of(node).is_some()
    }

    #[inline]
    pub fn field_text(self, piece: Piece) -> Option<&'a FieldText> {
        self.fragments
            .field_text(self.fragment_id(piece)?)
            .map(|text| &**text)
    }

    #[inline]
    pub fn visibility_hidden(self, piece: Piece) -> bool {
        self.fragment(piece)
            .is_some_and(|fragment| fragment.visibility_hidden())
    }

    #[inline]
    pub fn skips_contents(self, piece: Piece) -> bool {
        self.fragment(piece)
            .is_some_and(|fragment| fragment.skips_contents())
    }

    #[inline]
    pub fn parent(self, piece: Piece) -> Option<Piece> {
        if let Some(id) = self.record_id(piece) {
            let parent = self.records?.parent(id)?;
            return Some(Piece::of_record(parent));
        }
        let parent = self.fragment(piece)?.parent?;
        Some(self.fragment_piece(parent))
    }

    #[inline]
    pub fn children(self, piece: Piece) -> impl Iterator<Item = Piece> + 'a {
        if let Some(id) = self.record_id(piece) {
            if let Some(records) = self.records {
                return Children::Records(records.children(id));
            }
        }
        let offset = self.record_offset();
        match self.fragment_id(piece) {
            Some(id) => Children::Fragments(self.fragments.children(id), offset),
            None => Children::Empty,
        }
    }

    #[inline]
    pub fn facts(self, piece: Piece) -> Option<PieceFacts> {
        let fragment = self.fragment(piece)?;
        Some(PieceFacts {
            border: fragment.border_rect,
            node: fragment.node_id,
            first_child: fragment.first_child.map(|id| self.fragment_piece(id)),
            next_sibling: fragment.next_sibling.map(|id| self.fragment_piece(id)),
            is_stacking_context: fragment.is_stacking_context(),
            is_fixed_position: fragment.is_fixed_position(),
            is_positioned: fragment.is_positioned(),
            is_float: fragment.is_float(),
            is_inline_level: fragment.is_inline_level(),
            clips_overflow: fragment.clips_overflow(),
            skips_contents: fragment.skips_contents(),
            is_sticky: matches!(fragment.payload(), FragmentPayload::Sticky(_)),
            transform: self.fragments.transform(self.fragment_id(piece)?),
        })
    }

    #[inline]
    pub fn next_sibling(self, piece: Piece) -> Option<Piece> {
        if let Some(id) = self.record_id(piece) {
            let next = self.records?.next_sibling(id)?;
            return Some(Piece::of_record(next));
        }
        let next = self.fragment(piece)?.next_sibling?;
        Some(self.fragment_piece(next))
    }

    #[inline]
    pub fn node(self, piece: Piece) -> Option<NodeId> {
        if let Some(id) = self.record_id(piece) {
            return self.records?.node(id);
        }
        self.fragment(piece)?.node_id
    }

    #[inline]
    pub fn is_stacking_context(self, piece: Piece) -> bool {
        self.fragment(piece)
            .is_some_and(|fragment| fragment.is_stacking_context())
    }

    #[inline]
    pub fn is_positioned(self, piece: Piece) -> bool {
        self.fragment(piece)
            .is_some_and(|fragment| fragment.is_positioned())
    }

    #[inline]
    pub fn is_float(self, piece: Piece) -> bool {
        self.fragment(piece)
            .is_some_and(|fragment| fragment.is_float())
    }

    #[inline]
    pub fn is_inline_level(self, piece: Piece) -> bool {
        self.fragment(piece)
            .is_some_and(|fragment| fragment.is_inline_level())
    }

    #[inline]
    pub fn z_index(self, piece: Piece) -> Option<i32> {
        let id = self.fragment_id(piece)?;
        self.fragments.get(id)?.z_index(self.fragments)
    }

    #[inline]
    pub fn has_lines(self, piece: Piece) -> bool {
        let Some(fragment) = self.fragment(piece) else {
            return false;
        };
        !self.fragments.lines_for(fragment).is_empty()
            || matches!(fragment.payload(), FragmentPayload::LineRange { .. })
    }

    #[inline]
    pub fn border_box(self, piece: Piece) -> Option<Rounded> {
        if let Some(id) = self.record_id(piece) {
            if let Some(rect) = self.records?.border_box(id) {
                return Some(rect);
            }
        }
        Some(Rounded(self.fragment(piece)?.border_rect))
    }

    #[inline]
    pub(crate) fn piece_id(self, piece: Piece) -> Option<FragmentId> {
        self.fragment_id(piece)
    }

    #[inline]
    pub fn ink_overflow(self, piece: Piece) -> Option<PhysicalRect> {
        if let Some(id) = self.record_id(piece) {
            if let Some(rect) = self.records?.ink_overflow(id) {
                return Some(rect);
            }
        }
        let id = self.fragment_id(piece)?;
        Some(self.fragments.get(id)?.ink_overflow(self.fragments))
    }

    #[inline]
    pub fn scroll_overflow(self, piece: Piece) -> Option<PhysicalSize> {
        if let Some(id) = self.record_id(piece) {
            if let Some(size) = self.records?.scroll_overflow(id) {
                return Some(size);
            }
        }
        let id = self.fragment_id(piece)?;
        Some(self.fragments.get(id)?.scroll_overflow(self.fragments))
    }

    #[inline]
    pub fn glyphs(self) -> &'a [FragmentGlyph] {
        self.fragments.glyphs()
    }

    /// How far a selected range of a text run reaches along the run.
    #[inline]
    pub fn span_in_run(
        self,
        text: &RunText<'_>,
        item: &LineItem,
        range: &Range<usize>,
    ) -> Option<Range<f32>> {
        text.span_in_run(self.fragments, item, range)
    }

    #[inline]
    fn record_piece(self, piece: Piece) -> Option<(u32, &'a RecordSource<'a>)> {
        Some((piece.record()?, self.records?))
    }

    /// Where the text of a form field starts in its border box.
    #[inline]
    pub fn field_text_origin(
        self,
        text: &FieldText,
        piece: Piece,
        scroll: PhysicalPoint,
    ) -> Option<PhysicalPoint> {
        let fragment = self.fragment(piece)?;
        Some(text.origin(self.fragments, fragment, scroll))
    }

    #[inline]
    pub fn content_box(self, piece: Piece) -> Option<Rounded> {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(rect) = records.content_box(id) {
                return Some(rect);
            }
        }
        let fragment = self.fragment(piece)?;
        Some(Rounded(fragment.content_rect(self.fragments)))
    }

    #[inline]
    pub fn padding_box(self, piece: Piece) -> Option<Rounded> {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(rect) = records.padding_box(id) {
                return Some(rect);
            }
        }
        let fragment = self.fragment(piece)?;
        Some(Rounded(fragment.padding_rect(self.fragments)))
    }

    #[inline]
    pub fn edges(self, piece: Piece) -> Option<Edges> {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(edges) = records.edges(id) {
                return Some(edges);
            }
        }
        let fragment = self.fragment(piece)?;
        Some(Edges {
            border: fragment.border(self.fragments),
            padding: fragment.padding(self.fragments),
        })
    }

    #[inline]
    pub fn margin(self, piece: Piece) -> Option<PhysicalEdges> {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(margin) = records.margin(id) {
                return Some(margin);
            }
        }
        let fragment = self.fragment(piece)?;
        Some(fragment.margin(self.fragments))
    }

    #[inline]
    pub fn box_id(self, piece: Piece) -> Option<BoxId> {
        Some(self.fragment(piece)?.box_id)
    }

    #[inline]
    pub fn box_kind(self, piece: Piece) -> Option<BoxKind> {
        let boxes = self.boxes?;
        let fragment = self.fragment(piece)?;
        Some(boxes.get(fragment.box_id)?.kind)
    }

    #[inline]
    pub fn box_style(self, piece: Piece) -> Option<&'a BoxStyle> {
        let boxes = self.boxes?;
        let fragment = self.fragment(piece)?;
        let node = boxes.get(fragment.box_id)?;
        Some(boxes.style_by_id(node.style_id))
    }

    #[inline]
    pub fn anchor_zero_axes(self, piece: Piece) -> Option<u8> {
        Some(self.fragment(piece)?.anchor_zero_axes())
    }

    #[inline]
    pub fn column_info(self, piece: Piece) -> Option<&'a ColumnInfo> {
        let fragment = self.fragment(piece)?;
        let FragmentPayload::Columns(index) = fragment.payload() else {
            return None;
        };
        self.fragments.column_info(index)
    }

    #[inline]
    pub fn grid_piece(self, node: NodeId) -> Option<Piece> {
        self.fragments
            .fragments_for_node(node)
            .iter()
            .copied()
            .find(|&id| {
                self.fragments
                    .get(id)
                    .is_some_and(|f| matches!(f.payload(), FragmentPayload::Grid(_)))
            })
            .map(|id| self.fragment_piece(id))
    }

    #[inline]
    pub fn grid_info(self, piece: Piece) -> Option<&'a DetailedGridInfo> {
        let fragment = self.fragment(piece)?;
        let FragmentPayload::Grid(index) = fragment.payload() else {
            return None;
        };
        self.fragments.grid_info(index)
    }

    /// The line boxes of a piece with their items, for paint.
    #[inline]
    pub fn lines_with_items(
        self,
        piece: Piece,
    ) -> impl Iterator<Item = (&'a LineBox, &'a [LineItem])> + 'a {
        let lines = match self.fragment(piece) {
            Some(fragment) => self.fragments.lines_for(fragment),
            None => &[],
        };
        lines
            .iter()
            .map(move |line| (line, self.fragments.line_items(line)))
    }

    #[inline]
    pub fn lines(self, piece: Piece) -> impl Iterator<Item = Line<'a>> + 'a {
        let offset = self.record_offset();
        let lines = match self.fragment(piece) {
            Some(fragment) => self.fragments.lines_for(fragment),
            None => &[],
        };
        lines.iter().map(move |line| Line {
            rect: line.rect,
            baseline: line.baseline,
            items: self.fragments.line_items(line),
            offset,
        })
    }

    #[inline]
    pub fn len(self) -> usize {
        self.fragments.len() + self.record_offset() as usize
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn child_index(self) -> &'a crate::child_index::ChildIndex {
        self.fragments.child_index()
    }

    #[inline]
    pub fn root_piece(self) -> Option<Piece> {
        if let Some(records) = self.records {
            if let Some(id) = records.root() {
                return Some(Piece::of_record(id));
            }
        }
        self.fragments.root().map(|id| self.fragment_piece(id))
    }

    #[inline]
    pub fn scroll_offset(self, piece: Piece) -> PhysicalPoint {
        self.scroll.map_or(PhysicalPoint::default(), |scroll| {
            self.scroll_offset_in(scroll, piece)
        })
    }

    #[inline]
    pub fn scroll_offset_in(self, scroll: &ScrollState, piece: Piece) -> PhysicalPoint {
        FragmentId::from_index(piece.index()).map_or(PhysicalPoint::default(), |id| scroll.get(id))
    }

    #[inline]
    pub fn changed_scroll_pieces(
        self,
        before: &ScrollState,
    ) -> impl Iterator<Item = Piece> + 'static {
        let moved = self
            .scroll
            .map_or_else(Vec::new, |scroll| scroll.changed_since(before));
        let records_len = self.record_offset();
        let records_present = self.records.is_some();
        moved.into_iter().map(move |id| {
            let index = id.index();
            if records_present && index < records_len {
                Piece::of_record(index)
            } else {
                Piece(index - if records_present { records_len } else { 0 })
            }
        })
    }

    #[inline]
    pub fn clamped_root_scroll(self, width: f32, height: f32) -> ScrollState {
        let Some(scroll) = self.scroll else {
            return ScrollState::default();
        };
        let mut scroll = scroll.clone();
        let Some(root) = self.root_piece() else {
            return scroll;
        };
        let Some(key) = FragmentId::from_index(root.index()) else {
            return scroll;
        };
        let Some(overflow) = self.scroll_overflow(root) else {
            return scroll;
        };
        let raw = scroll.get(key);
        let max_x = (overflow.width - width).max(0.0);
        let max_y = (overflow.height - height).max(0.0);
        scroll.set(
            key,
            PhysicalPoint {
                x: raw.x.clamp(0.0, max_x),
                y: raw.y.clamp(0.0, max_y),
            },
        );
        scroll
    }

    #[inline]
    pub fn is_fixed_position(self, piece: Piece) -> bool {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(fixed) = records.is_fixed_position(id) {
                return fixed;
            }
        }
        self.fragment(piece)
            .is_some_and(|fragment| fragment.is_fixed_position())
    }

    #[inline]
    pub fn clips_overflow(self, piece: Piece) -> bool {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(clips) = records.clips_overflow(id) {
                return clips;
            }
        }
        self.fragment(piece)
            .is_some_and(|fragment| fragment.clips_overflow())
    }

    #[inline]
    pub fn transform(self, piece: Piece) -> Option<[f32; 6]> {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(matrix) = records.transform(id) {
                return Some(matrix);
            }
        }
        self.fragments.transform(self.fragment_id(piece)?)
    }

    #[inline]
    pub fn transform_origin_pct(self, piece: Piece) -> [f32; 2] {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(origin) = records.transform_origin_pct(id) {
                return origin;
            }
        }
        self.fragment_id(piece)
            .map_or([0.5, 0.5], |id| self.fragments.transform_origin_pct(id))
    }

    #[inline]
    pub fn line_pieces(self, node: NodeId) -> SmallVec<[Piece; 2]> {
        query::fragments_with_lines_for(self.fragments, node)
            .into_iter()
            .map(|id| self.fragment_piece(id))
            .collect()
    }

    #[inline]
    pub fn absolute_border_rect(self, piece: Piece, scroll: &ScrollState) -> Option<PhysicalRect> {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(rect) = records.absolute_border_rect(id, scroll) {
                return Some(rect);
            }
        }
        query::absolute_border_rect(self.fragments, self.fragment_id(piece)?, scroll)
    }

    #[inline]
    pub fn absolute_layout_rect(self, piece: Piece) -> Option<PhysicalRect> {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(rect) = records.absolute_layout_rect(id) {
                return Some(rect);
            }
        }
        query::absolute_layout_rect(self.fragments, self.fragment_id(piece)?)
    }

    #[inline]
    pub fn visit_placed(
        self,
        start: Piece,
        start_matrix: [f32; 6],
        mut visit: impl FnMut(Piece, [f32; 6]) -> bool,
    ) {
        let Some(start) = self.fragment_id(start) else {
            return;
        };
        let offset = self.record_offset();
        query::visit_placed_fragments(self.fragments, start, start_matrix, |id, _, matrix| {
            visit(Piece::of_fragment(id.index(), offset), matrix)
        });
    }

    #[inline]
    pub fn scroll_metrics(
        self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<query::ScrollMetrics> {
        query::scroll_metrics(self.fragments, node, scroll)
    }

    #[inline]
    pub fn scroll_excess_from_metrics(
        self,
        node: NodeId,
        metrics: query::ScrollMetrics,
    ) -> Option<(f32, f32)> {
        query::scroll_excess_from_metrics(self.fragments, node, metrics)
    }

    #[inline]
    pub fn viewport_transform(self, piece: Piece, scroll: &ScrollState) -> [f32; 6] {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(matrix) = records.viewport_transform(id, scroll) {
                return matrix;
            }
        }
        self.fragment_id(piece).map_or_else(
            || query::IDENTITY,
            |id| query::viewport_transform(self.fragments, id, scroll),
        )
    }

    #[inline]
    pub fn doc_position(self, piece: Piece) -> Option<PhysicalPoint> {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(point) = records.doc_position(id) {
                return Some(point);
            }
        }
        query::doc_position(self.fragments, self.fragment_id(piece)?)
    }

    #[inline]
    pub fn sticky_offset(self, piece: Piece, scroll: &ScrollState) -> PhysicalPoint {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(offset) = records.sticky_offset(id, scroll) {
                return offset;
            }
        }
        self.fragment_id(piece)
            .map_or_else(PhysicalPoint::default, |id| {
                query::compute_sticky_offset(self.fragments, id, scroll)
            })
    }

    #[inline]
    pub fn sticky_shift(self, piece: Piece, scroll: &ScrollState) -> PhysicalPoint {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(shift) = records.sticky_shift(id, scroll) {
                return shift;
            }
        }
        let mut shift = PhysicalPoint::default();
        let Some(id) = self.fragment_id(piece) else {
            return shift;
        };
        let chain = query::sticky_chain(self.fragments, id, scroll);
        for (_, offset) in chain.into_iter().rev() {
            shift.x += offset.x;
            shift.y += offset.y;
        }
        shift
    }

    #[inline]
    pub fn sticky_shifts(
        self,
        piece: Piece,
        scroll: &ScrollState,
    ) -> impl Iterator<Item = PhysicalPoint> {
        let shifts = if let Some((id, records)) = self.record_piece(piece) {
            records.sticky_shifts(id, scroll)
        } else {
            None
        };
        shifts
            .unwrap_or_else(|| {
                self.fragment_id(piece).map_or_else(Vec::new, |id| {
                    query::sticky_chain(self.fragments, id, scroll)
                        .into_iter()
                        .rev()
                        .map(|(_, shift)| shift)
                        .collect()
                })
            })
            .into_iter()
    }

    #[inline]
    pub fn sticky_nodes(self) -> Vec<(Piece, Option<NodeId>)> {
        if let Some(records) = self.records {
            return records
                .sticky_nodes()
                .into_iter()
                .map(|(id, node)| (Piece::of_record(id), node))
                .collect();
        }
        query::sticky_nodes(self.fragments)
            .into_iter()
            .map(|(id, node)| (self.fragment_piece(id), node))
            .collect()
    }

    #[inline]
    pub fn sticky_insets(self, piece: Piece) -> Option<[Option<f32>; 4]> {
        if let Some((id, records)) = self.record_piece(piece) {
            return records.sticky_insets(id);
        }
        let fragment = self.fragment(piece)?;
        let FragmentPayload::Sticky(index) = fragment.payload() else {
            return None;
        };
        let constraint = self.fragments.sticky(index)?;
        Some([
            constraint.top,
            constraint.right,
            constraint.bottom,
            constraint.left,
        ])
    }

    #[inline]
    pub fn sticky_resolved_insets(self, node: NodeId) -> Option<[Option<f32>; 4]> {
        if let Some(records) = self.records {
            return records.sticky_resolved_insets(node);
        }
        query::sticky_resolved_insets(self.fragments, node)
    }

    #[inline]
    pub fn sticky_raw_insets(
        self,
        node: NodeId,
        viewport: PhysicalSize,
    ) -> Option<[Option<f32>; 4]> {
        if let Some(records) = self.records {
            return records.sticky_raw_insets(node, viewport);
        }
        let piece = self
            .fragments
            .fragments_for_node(node)
            .iter()
            .copied()
            .find_map(|id| {
                let fragment = self.fragments.get(id)?;
                matches!(fragment.payload(), FragmentPayload::Sticky(_)).then_some(id)
            })?;
        let boxes = self.boxes?;
        let fragment = self.fragments.get(piece)?;
        let box_style = boxes.style(fragment.box_id)?;
        query::sticky_raw_insets(self.fragments, node, box_style.inset, viewport)
    }

    #[inline]
    pub fn sticky_shift_for_node(self, node: NodeId, scroll: &ScrollState) -> PhysicalPoint {
        if let Some(records) = self.records {
            if let Some(shift) = records.sticky_shift_for_node(node, scroll) {
                return shift;
            }
        }
        query::sticky_shift_for_node(self.fragments, node, scroll)
    }

    #[inline]
    pub fn composed_transform(self, piece: Piece) -> [f32; 6] {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(matrix) = records.composed_transform(id) {
                return matrix;
            }
        }
        self.fragment_id(piece).map_or_else(
            || query::IDENTITY,
            |id| query::composed_transform(self.fragments, id),
        )
    }

    #[inline]
    pub fn bounding_client_rect(self, node: NodeId, scroll: &ScrollState) -> Option<PhysicalRect> {
        if let Some(records) = self.records {
            if let Some(rect) = records.bounding_client_rect(node, scroll) {
                return Some(rect);
            }
        }
        query::bounding_client_rect(self.fragments, node, scroll)
    }

    #[inline]
    pub fn inline_line_rects(self, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
        query::inline_line_rects(self.fragments, node, scroll)
    }

    #[inline]
    pub fn text_node_rect(self, node: NodeId, scroll: &ScrollState) -> Option<PhysicalRect> {
        query::text_node_rect(self.fragments, node, scroll)
    }

    #[inline]
    pub fn split_inline_offset_box(self, node: NodeId) -> Option<PhysicalRect> {
        query::split_inline_offset_box(self.fragments, node)
    }

    #[inline]
    pub fn node_y_ranges(self) -> Vec<(NodeId, f32, f32)> {
        query::node_y_ranges(self.fragments)
    }

    #[inline]
    pub fn resize_observer_boxes(self, node: NodeId) -> Option<[f32; 4]> {
        query::resize_observer_boxes(self.fragments, node)
    }

    /// The pieces under `hit_point`, topmost first in visual stacking order.
    #[inline]
    pub fn hit_candidates(self, hit_point: PhysicalPoint) -> impl Iterator<Item = Hit> + 'a {
        self.scroll.into_iter().flat_map(move |scroll| {
            query::hit_candidates(self.fragments, self.boxes, hit_point, scroll).map(move |hit| {
                let piece = self.fragment_piece(hit.fragment_id);
                let Some(fragment) = self.fragments.get(hit.fragment_id) else {
                    return Hit {
                        piece,
                        node: hit.node_id,
                    };
                };
                let mut node = hit.node_id;
                if matches!(fragment.payload(), FragmentPayload::EvictedInline { .. }) {
                    if let Some(evicted) = self.evicted_inline_hit_node(fragment.box_id) {
                        node = Some(evicted);
                    }
                }
                if node.is_none() {
                    node = self.pseudo_hit_node(fragment.box_id);
                }
                Hit { piece, node }
            })
        })
    }

    /// The pseudo-element a hit on `piece` landed in.
    #[inline]
    pub fn hit_pseudo(self, piece: Piece) -> Option<PseudoElement> {
        let fragment = self.fragment(piece)?;
        Some(self.enclosing_pseudo_box(fragment.box_id)?.pseudo)
    }

    /// Text node and UTF-16 caret offset under a viewport point.
    #[inline]
    pub fn caret_from_point(
        self,
        doc: &Document,
        hit_point: PhysicalPoint,
    ) -> Option<(NodeId, usize)> {
        let scroll = self.scroll?;
        let places = self.engine?.places();
        query::caret_from_point(self.fragments, doc, places, hit_point, scroll)
    }

    /// The UTF-16 offset in the value of the text field `node` for a click at a viewport point.
    #[inline]
    pub fn field_offset_at(
        self,
        doc: &Document,
        node: NodeId,
        point: PhysicalPoint,
    ) -> Option<usize> {
        self.engine?.field_offset_at(doc, node, point)
    }

    fn pseudo_hit_node(self, box_id: BoxId) -> Option<NodeId> {
        Some(self.enclosing_pseudo_box(box_id)?.origin)
    }

    fn enclosing_pseudo_box(self, box_id: BoxId) -> Option<PseudoSource> {
        let boxes = self.boxes?;
        let mut current = Some(box_id);
        while let Some(id) = current {
            if let Some(source) = boxes.pseudo_box(id) {
                return Some(source);
            }
            let box_node = boxes.get(id)?;
            if box_node.node_id.is_some() {
                return None;
            }
            current = box_node.parent;
        }
        None
    }

    fn evicted_inline_hit_node(self, box_id: BoxId) -> Option<NodeId> {
        let boxes = self.boxes?;
        let mut stack = vec![box_id];
        let mut fallback = None;
        while let Some(id) = stack.pop() {
            if let Some(box_node) = boxes.get(id) {
                if box_node.kind == BoxKind::Text {
                    if let Some(node) = box_node.node_id {
                        return Some(node);
                    }
                }
                if fallback.is_none() {
                    fallback = box_node.node_id;
                }
            }
            stack.extend(boxes.children(id));
        }
        fallback
    }
}
