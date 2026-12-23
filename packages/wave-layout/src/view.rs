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
    ColumnInfo, DetailedGridInfo, FragmentGlyph, FragmentPayload, FragmentTree, LineBox, LineItem,
};
use crate::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::query::{self, RunText, ScrollState};
use crate::{BoxId, FragmentId, LayoutEngine};

#[derive(Clone, Copy)]
pub struct LayoutView<'a> {
    fragments: &'a FragmentTree,
    boxes: Option<&'a BoxTree>,
    scroll: Option<&'a ScrollState>,
    engine: Option<&'a LayoutEngine>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Piece(FragmentId);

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

impl Piece {
    #[inline]
    pub fn index(self) -> u32 {
        self.0.index()
    }
}

impl From<Piece> for FragmentId {
    #[inline]
    fn from(piece: Piece) -> Self {
        piece.0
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
        self.items.iter().map(|item| match item {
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
                piece: Piece(*fragment_id),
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
        }
    }

    /// Wrap a layout id as a piece, for callers that still hold one.
    /// Goes away with the switch to the new layout records.
    #[inline]
    pub fn piece(self, id: FragmentId) -> Piece {
        Piece(id)
    }

    /// The element node or pseudo box that owns `piece`'s style.
    /// An inner fragment of a sticky pseudo box belongs to its outer fragment and is skipped.
    #[inline]
    pub fn style_owner(self, piece: Piece) -> Option<StyleOwner> {
        let fragment = self.fragments.get(piece.0)?;
        if let Some(node) = fragment.node_id {
            return Some(StyleOwner::Node(node));
        }
        let parent = fragment.parent.and_then(|id| self.fragments.get(id));
        let is_inner = parent.is_some_and(|parent| parent.box_id == fragment.box_id);
        (!is_inner).then_some(StyleOwner::Pseudo(fragment.box_id))
    }

    #[inline]
    pub fn own_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> + Clone + 'a {
        self.fragments
            .fragments_for_node(node)
            .iter()
            .copied()
            .map(Piece)
    }

    #[inline]
    pub fn inline_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> + 'a {
        self.fragments.inline_fragments_for_node(node).map(Piece)
    }

    #[inline]
    pub fn first_piece(self, node: NodeId) -> Option<Piece> {
        self.own_pieces(node)
            .next()
            .or_else(|| self.fragments.inline_fragment_for_node(node).map(Piece))
    }

    #[inline]
    pub fn has_split_parts(self, node: NodeId) -> bool {
        !self.fragments.split_parts(node).is_empty()
    }

    #[inline]
    pub fn is_stand_in(self, piece: Piece) -> bool {
        self.fragments.stand_in_owner(piece.0).is_some()
    }

    #[inline]
    pub fn stand_in_owner(self, piece: Piece) -> Option<Piece> {
        self.fragments.stand_in_owner(piece.0).map(Piece)
    }

    #[inline]
    pub fn split_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> {
        self.fragments.split_parts(node).into_iter().map(Piece)
    }

    #[inline]
    pub fn split_block_node(self, piece: Piece) -> Option<NodeId> {
        self.fragments.split_block_node(piece.0)
    }

    #[inline]
    pub fn is_sticky(self, piece: Piece) -> bool {
        self.fragments
            .get(piece.0)
            .is_some_and(|fragment| matches!(fragment.payload(), FragmentPayload::Sticky(_)))
    }

    #[inline]
    pub fn is_table_part(self, piece: Piece) -> bool {
        self.fragments
            .get(piece.0)
            .is_some_and(|fragment| fragment.is_table_part())
    }

    #[inline]
    pub fn contains(self, piece: Piece) -> bool {
        self.fragments.get(piece.0).is_some()
    }

    #[inline]
    pub fn is_evicted_inline(self, piece: Piece) -> bool {
        self.fragments.get(piece.0).is_some_and(|fragment| {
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
        self.fragments.field_text(piece.0).map(|text| &**text)
    }

    #[inline]
    pub fn visibility_hidden(self, piece: Piece) -> bool {
        self.fragments
            .get(piece.0)
            .is_some_and(|fragment| fragment.visibility_hidden())
    }

    #[inline]
    pub fn skips_contents(self, piece: Piece) -> bool {
        self.fragments
            .get(piece.0)
            .is_some_and(|fragment| fragment.skips_contents())
    }

    #[inline]
    pub fn parent(self, piece: Piece) -> Option<Piece> {
        self.fragments.get(piece.0)?.parent.map(Piece)
    }

    #[inline]
    pub fn children(self, piece: Piece) -> impl Iterator<Item = Piece> + 'a {
        self.fragments.children(piece.0).map(Piece)
    }

    #[inline]
    pub fn facts(self, piece: Piece) -> Option<PieceFacts> {
        let fragment = self.fragments.get(piece.0)?;
        Some(PieceFacts {
            border: fragment.border_rect,
            node: fragment.node_id,
            first_child: fragment.first_child.map(Piece),
            next_sibling: fragment.next_sibling.map(Piece),
            is_stacking_context: fragment.is_stacking_context(),
            is_fixed_position: fragment.is_fixed_position(),
            is_positioned: fragment.is_positioned(),
            is_float: fragment.is_float(),
            is_inline_level: fragment.is_inline_level(),
            clips_overflow: fragment.clips_overflow(),
            skips_contents: fragment.skips_contents(),
            is_sticky: matches!(fragment.payload(), FragmentPayload::Sticky(_)),
            transform: self.fragments.transform(piece.0),
        })
    }

    #[inline]
    pub fn next_sibling(self, piece: Piece) -> Option<Piece> {
        self.fragments.get(piece.0)?.next_sibling.map(Piece)
    }

    #[inline]
    pub fn node(self, piece: Piece) -> Option<NodeId> {
        self.fragments.get(piece.0)?.node_id
    }

    #[inline]
    pub fn is_stacking_context(self, piece: Piece) -> bool {
        self.fragments
            .get(piece.0)
            .is_some_and(|fragment| fragment.is_stacking_context())
    }

    #[inline]
    pub fn is_positioned(self, piece: Piece) -> bool {
        self.fragments
            .get(piece.0)
            .is_some_and(|fragment| fragment.is_positioned())
    }

    #[inline]
    pub fn is_float(self, piece: Piece) -> bool {
        self.fragments
            .get(piece.0)
            .is_some_and(|fragment| fragment.is_float())
    }

    #[inline]
    pub fn is_inline_level(self, piece: Piece) -> bool {
        self.fragments
            .get(piece.0)
            .is_some_and(|fragment| fragment.is_inline_level())
    }

    #[inline]
    pub fn z_index(self, piece: Piece) -> Option<i32> {
        self.fragments.get(piece.0)?.z_index(self.fragments)
    }

    #[inline]
    pub fn has_lines(self, piece: Piece) -> bool {
        let Some(fragment) = self.fragments.get(piece.0) else {
            return false;
        };
        !self.fragments.lines_for(fragment).is_empty()
            || matches!(fragment.payload(), FragmentPayload::LineRange { .. })
    }

    #[inline]
    pub fn border_box(self, piece: Piece) -> Option<Rounded> {
        Some(Rounded(self.fragments.get(piece.0)?.border_rect))
    }

    #[inline]
    pub(crate) fn piece_id(self, piece: Piece) -> Option<FragmentId> {
        Some(piece.0)
    }

    #[inline]
    pub fn ink_overflow(self, piece: Piece) -> Option<PhysicalRect> {
        let fragment = self.fragments.get(piece.0)?;
        Some(fragment.ink_overflow(self.fragments))
    }

    #[inline]
    pub fn scroll_overflow(self, piece: Piece) -> Option<PhysicalSize> {
        let fragment = self.fragments.get(piece.0)?;
        Some(fragment.scroll_overflow(self.fragments))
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

    /// Where the text of a form field starts in its border box.
    #[inline]
    pub fn field_text_origin(
        self,
        text: &FieldText,
        piece: Piece,
        scroll: PhysicalPoint,
    ) -> Option<PhysicalPoint> {
        let fragment = self.fragments.get(piece.0)?;
        Some(text.origin(self.fragments, fragment, scroll))
    }

    #[inline]
    pub fn content_box(self, piece: Piece) -> Option<Rounded> {
        let fragment = self.fragments.get(piece.0)?;
        Some(Rounded(fragment.content_rect(self.fragments)))
    }

    #[inline]
    pub fn padding_box(self, piece: Piece) -> Option<Rounded> {
        let fragment = self.fragments.get(piece.0)?;
        Some(Rounded(fragment.padding_rect(self.fragments)))
    }

    #[inline]
    pub fn edges(self, piece: Piece) -> Option<Edges> {
        let fragment = self.fragments.get(piece.0)?;
        Some(Edges {
            border: fragment.border(self.fragments),
            padding: fragment.padding(self.fragments),
        })
    }

    #[inline]
    pub fn margin(self, piece: Piece) -> Option<PhysicalEdges> {
        let fragment = self.fragments.get(piece.0)?;
        Some(fragment.margin(self.fragments))
    }

    #[inline]
    pub fn box_id(self, piece: Piece) -> Option<BoxId> {
        Some(self.fragments.get(piece.0)?.box_id)
    }

    #[inline]
    pub fn box_kind(self, piece: Piece) -> Option<BoxKind> {
        let boxes = self.boxes?;
        let fragment = self.fragments.get(piece.0)?;
        Some(boxes.get(fragment.box_id)?.kind)
    }

    #[inline]
    pub fn box_style(self, piece: Piece) -> Option<&'a BoxStyle> {
        let boxes = self.boxes?;
        let fragment = self.fragments.get(piece.0)?;
        let node = boxes.get(fragment.box_id)?;
        Some(boxes.style_by_id(node.style_id))
    }

    #[inline]
    pub fn anchor_zero_axes(self, piece: Piece) -> Option<u8> {
        Some(self.fragments.get(piece.0)?.anchor_zero_axes())
    }

    #[inline]
    pub fn column_info(self, piece: Piece) -> Option<&'a ColumnInfo> {
        let fragment = self.fragments.get(piece.0)?;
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
            .map(Piece)
    }

    #[inline]
    pub fn grid_info(self, piece: Piece) -> Option<&'a DetailedGridInfo> {
        let fragment = self.fragments.get(piece.0)?;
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
        let lines = match self.fragments.get(piece.0) {
            Some(fragment) => self.fragments.lines_for(fragment),
            None => &[],
        };
        lines
            .iter()
            .map(move |line| (line, self.fragments.line_items(line)))
    }

    #[inline]
    pub fn lines(self, piece: Piece) -> impl Iterator<Item = Line<'a>> + 'a {
        let lines = match self.fragments.get(piece.0) {
            Some(fragment) => self.fragments.lines_for(fragment),
            None => &[],
        };
        lines.iter().map(move |line| Line {
            rect: line.rect,
            baseline: line.baseline,
            items: self.fragments.line_items(line),
        })
    }

    #[inline]
    pub fn len(self) -> usize {
        self.fragments.len()
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.fragments.is_empty()
    }

    #[inline]
    pub fn child_index(self) -> &'a crate::child_index::ChildIndex {
        self.fragments.child_index()
    }

    #[inline]
    pub fn root_piece(self) -> Option<Piece> {
        self.fragments.root().map(Piece)
    }

    #[inline]
    pub fn scroll_offset(self, piece: Piece) -> PhysicalPoint {
        self.scroll
            .map_or(PhysicalPoint::default(), |scroll| scroll.get(piece.0))
    }

    #[inline]
    pub fn scroll_offset_in(self, scroll: &ScrollState, piece: Piece) -> PhysicalPoint {
        scroll.get(piece.0)
    }

    #[inline]
    pub fn changed_scroll_pieces(
        self,
        before: &ScrollState,
    ) -> impl Iterator<Item = Piece> + 'static {
        let moved = self
            .scroll
            .map_or_else(Vec::new, |scroll| scroll.changed_since(before));
        moved.into_iter().map(Piece)
    }

    #[inline]
    pub fn clamped_root_scroll(self, width: f32, height: f32) -> ScrollState {
        let Some(scroll) = self.scroll else {
            return ScrollState::default();
        };
        let mut scroll = scroll.clone();
        let Some(root) = self.fragments.root() else {
            return scroll;
        };
        let Some(root_fragment) = self.fragments.get(root) else {
            return scroll;
        };
        let raw = scroll.get(root);
        let overflow = root_fragment.scroll_overflow(self.fragments);
        let max_x = (overflow.width - width).max(0.0);
        let max_y = (overflow.height - height).max(0.0);
        scroll.set(
            root,
            PhysicalPoint {
                x: raw.x.clamp(0.0, max_x),
                y: raw.y.clamp(0.0, max_y),
            },
        );
        scroll
    }

    #[inline]
    pub fn is_fixed_position(self, piece: Piece) -> bool {
        self.fragments
            .get(piece.0)
            .is_some_and(|fragment| fragment.is_fixed_position())
    }

    #[inline]
    pub fn clips_overflow(self, piece: Piece) -> bool {
        self.fragments
            .get(piece.0)
            .is_some_and(|fragment| fragment.clips_overflow())
    }

    #[inline]
    pub fn transform(self, piece: Piece) -> Option<[f32; 6]> {
        self.fragments.transform(piece.0)
    }

    #[inline]
    pub fn transform_origin_pct(self, piece: Piece) -> [f32; 2] {
        self.fragments.transform_origin_pct(piece.0)
    }

    #[inline]
    pub fn line_pieces(self, node: NodeId) -> SmallVec<[Piece; 2]> {
        query::fragments_with_lines_for(self.fragments, node)
            .into_iter()
            .map(Piece)
            .collect()
    }

    #[inline]
    pub fn absolute_border_rect(self, piece: Piece, scroll: &ScrollState) -> Option<PhysicalRect> {
        query::absolute_border_rect(self.fragments, piece.0, scroll)
    }

    #[inline]
    pub fn absolute_layout_rect(self, piece: Piece) -> Option<PhysicalRect> {
        query::absolute_layout_rect(self.fragments, piece.0)
    }

    #[inline]
    pub fn visit_placed(
        self,
        start: Piece,
        start_matrix: [f32; 6],
        mut visit: impl FnMut(Piece, [f32; 6]) -> bool,
    ) {
        query::visit_placed_fragments(self.fragments, start.0, start_matrix, |id, _, matrix| {
            visit(Piece(id), matrix)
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
        query::viewport_transform(self.fragments, piece.0, scroll)
    }

    #[inline]
    pub fn doc_position(self, piece: Piece) -> Option<PhysicalPoint> {
        query::doc_position(self.fragments, piece.0)
    }

    #[inline]
    pub fn sticky_offset(self, piece: Piece, scroll: &ScrollState) -> PhysicalPoint {
        query::compute_sticky_offset(self.fragments, piece.0, scroll)
    }

    #[inline]
    pub fn sticky_shift(self, piece: Piece, scroll: &ScrollState) -> PhysicalPoint {
        let mut shift = PhysicalPoint::default();
        let chain = query::sticky_chain(self.fragments, piece.0, scroll);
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
        query::sticky_chain(self.fragments, piece.0, scroll)
            .into_iter()
            .rev()
            .map(|(_, shift)| shift)
    }

    #[inline]
    pub fn sticky_nodes(self) -> Vec<(Piece, Option<NodeId>)> {
        query::sticky_nodes(self.fragments)
            .into_iter()
            .map(|(id, node)| (Piece(id), node))
            .collect()
    }

    #[inline]
    pub fn sticky_insets(self, piece: Piece) -> Option<[Option<f32>; 4]> {
        let fragment = self.fragments.get(piece.0)?;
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
        query::sticky_resolved_insets(self.fragments, node)
    }

    #[inline]
    pub fn sticky_raw_insets(
        self,
        node: NodeId,
        viewport: PhysicalSize,
    ) -> Option<[Option<f32>; 4]> {
        let piece = self
            .fragments
            .fragments_for_node(node)
            .iter()
            .copied()
            .find_map(|id| {
                let fragment = self.fragments.get(id)?;
                matches!(fragment.payload(), FragmentPayload::Sticky(_)).then_some(Piece(id))
            })?;
        let boxes = self.boxes?;
        let fragment = self.fragments.get(piece.0)?;
        let box_style = boxes.style(fragment.box_id)?;
        query::sticky_raw_insets(self.fragments, node, box_style.inset, viewport)
    }

    #[inline]
    pub fn sticky_shift_for_node(self, node: NodeId, scroll: &ScrollState) -> PhysicalPoint {
        query::sticky_shift_for_node(self.fragments, node, scroll)
    }

    #[inline]
    pub fn composed_transform(self, piece: Piece) -> [f32; 6] {
        query::composed_transform(self.fragments, piece.0)
    }

    #[inline]
    pub fn bounding_client_rect(self, node: NodeId, scroll: &ScrollState) -> Option<PhysicalRect> {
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
                let Some(fragment) = self.fragments.get(hit.fragment_id) else {
                    return Hit {
                        piece: Piece(hit.fragment_id),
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
                Hit {
                    piece: Piece(hit.fragment_id),
                    node,
                }
            })
        })
    }

    /// The pseudo-element a hit on `piece` landed in.
    #[inline]
    pub fn hit_pseudo(self, piece: Piece) -> Option<PseudoElement> {
        let fragment = self.fragments.get(piece.0)?;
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
