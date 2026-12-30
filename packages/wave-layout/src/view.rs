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
    FragmentTree, LineBox, LineItem, SpanView,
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
    pub is_anchored: bool,
    pub transform: Option<[f32; 6]>,
}

/// Answer a boolean question from the piece's fragment.
macro_rules! fragment_flag {
    ($name:ident) => {
        #[inline]
        pub fn $name(self, piece: Piece) -> bool {
            self.fragment(piece)
                .is_some_and(|fragment| fragment.$name())
        }
    };
}

/// Lines of a piece.
enum LinesIter<'a> {
    Fragments {
        tree: &'a FragmentTree,
        lines: &'a [LineBox],
        index: usize,
    },
}

impl<'a> Iterator for LinesIter<'a> {
    type Item = Line<'a>;

    fn next(&mut self) -> Option<Line<'a>> {
        match self {
            Self::Fragments { tree, lines, index } => {
                let line = lines.get(*index)?;
                *index += 1;
                Some(Line {
                    rect: line.rect,
                    baseline: line.baseline,
                    items: tree.line_items(line),
                })
            }
        }
    }
}

/// Lines with their items of a piece.
enum LinesWithItems<'a> {
    Fragments {
        tree: &'a FragmentTree,
        lines: &'a [LineBox],
        index: usize,
    },
}

impl<'a> Iterator for LinesWithItems<'a> {
    type Item = (&'a LineBox, &'a [LineItem]);

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Fragments { tree, lines, index } => {
                let line = lines.get(*index)?;
                *index += 1;
                Some((line, tree.line_items(line)))
            }
        }
    }
}

/// Children of a piece, or nothing.
enum Children<'a> {
    Fragments(FragmentChildren<'a>),
    Empty,
}

impl Iterator for Children<'_> {
    type Item = Piece;

    fn next(&mut self) -> Option<Piece> {
        match self {
            Children::Fragments(inner) => inner.next().map(|id| Piece::of_fragment(id.index())),
            Children::Empty => None,
        }
    }
}

impl From<Piece> for FragmentId {
    /// Only for paint's fragment-only view.
    #[inline]
    fn from(piece: Piece) -> Self {
        FragmentId::from_index(piece.index()).unwrap_or(FragmentId::FIRST)
    }
}

impl Piece {
    #[inline]
    pub fn index(self) -> u32 {
        self.0
    }

    #[inline]
    fn of_fragment(index: u32) -> Self {
        Self(index)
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

#[derive(Clone)]
pub struct Line<'a> {
    rect: PhysicalRect,
    baseline: f32,
    items: &'a [LineItem],
}

fn view_item(item: &LineItem) -> ViewItem {
    match item {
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
            is_rtl,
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
            is_rtl: *is_rtl,
            vertical: *is_vertical,
        },
        LineItem::InlineBoxDecoration {
            node_id,
            generated_by,
            rect,
            margin_offset_x,
            opacity,
            cut_start,
            cut_end,
            before,
            ..
        } => ViewItem::Decoration {
            node: *node_id,
            generated_by: *generated_by,
            rect: *rect,
            margin_offset_x: *margin_offset_x,
            opacity: *opacity,
            cut_start: *cut_start,
            cut_end: *cut_end,
            before: *before,
        },
        LineItem::AtomicBox { fragment_id, x, y } => ViewItem::Atomic {
            piece: Piece::of_fragment(fragment_id.index()),
            x: *x,
            y: *y,
        },
    }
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
        is_rtl: bool,
        vertical: bool,
    },
    Decoration {
        node: Option<NodeId>,
        generated_by: Option<BoxId>,
        rect: PhysicalRect,
        margin_offset_x: f32,
        opacity: f32,
        cut_start: bool,
        cut_end: bool,
        before: f32,
    },
    Atomic {
        piece: Piece,
        x: f32,
        y: f32,
    },
}

impl Line<'_> {
    #[inline]
    pub fn rect(&self) -> PhysicalRect {
        self.rect
    }

    #[inline]
    pub fn baseline(&self) -> f32 {
        self.baseline
    }

    #[inline]
    pub fn items(&self) -> impl Iterator<Item = ViewItem> + '_ {
        self.items.iter().map(view_item)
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

    /// Run `f` with a view over the last layout.
    pub fn with_view<R>(&self, _doc: &Document, f: impl FnOnce(LayoutView<'_>) -> R) -> R {
        f(self.view())
    }
}

impl<'a> LayoutView<'a> {
    /// View over paint's fragments, which have no box tree or scroll state.
    pub fn for_paint(fragments: &'a FragmentTree) -> Self {
        Self {
            fragments,
            boxes: None,
            scroll: None,
            engine: None,
        }
    }

    /// Wrap a layout id as a piece.
    #[inline]
    pub fn piece(self, id: FragmentId) -> Piece {
        self.fragment_piece(id)
    }

    #[inline]
    fn fragment_piece(self, id: FragmentId) -> Piece {
        Piece::of_fragment(id.index())
    }

    /// The fragment behind a piece.
    #[inline]
    fn fragment_id(self, piece: Piece) -> Option<FragmentId> {
        FragmentId::from_index(piece.index())
    }

    #[inline]
    fn fragment(self, piece: Piece) -> Option<&'a Fragment> {
        self.fragments.get(self.fragment_id(piece)?)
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
        self.fragments
            .fragments_for_node(node)
            .iter()
            .copied()
            .map(move |id| self.fragment_piece(id))
    }

    #[inline]
    pub fn inline_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> + 'a {
        self.fragments
            .inline_fragments_for_node(node)
            .map(move |id| self.fragment_piece(id))
    }

    #[inline]
    pub fn first_piece(self, node: NodeId) -> Option<Piece> {
        self.own_pieces(node).next().or_else(|| {
            self.fragments
                .inline_fragment_for_node(node)
                .map(|id| self.fragment_piece(id))
        })
    }
    /// The node's own first piece and, only when it has none, the first inline piece.
    #[inline]
    pub fn own_and_inline_first(self, node: NodeId) -> (Option<Piece>, Option<Piece>) {
        let own = self.own_pieces(node).next();
        let inline = if own.is_none() {
            self.fragments
                .inline_fragment_for_node(node)
                .map(|id| self.fragment_piece(id))
        } else {
            None
        };
        (own, inline)
    }

    /// Whether the piece is the fragment of a block whose children are freed.
    #[inline]
    pub fn is_freed_block(self, piece: Piece) -> bool {
        self.fragment_id(piece)
            .is_some_and(|id| self.fragments.is_freed_block(id))
    }

    /// Whether the piece has a child to paint.
    #[inline]
    pub fn has_children(self, piece: Piece) -> bool {
        self.first_child(piece).is_some()
    }

    /// The band index of a piece's children when its fragments have one.
    #[inline]
    pub fn child_spans(self, piece: Piece) -> Option<crate::child_index::ParentIndex<'a>> {
        self.fragments.child_index().get(self.fragment_id(piece)?)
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
    pub fn split_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> + 'a {
        self.fragments
            .split_parts(node)
            .into_iter()
            .map(move |id| self.fragment_piece(id))
    }

    #[inline]
    pub fn split_block_node(self, piece: Piece) -> Option<NodeId> {
        self.fragments.split_block_node(self.fragment_id(piece)?)
    }

    #[inline]
    pub fn is_sticky(self, piece: Piece) -> bool {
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
        self.fragment(piece).is_some()
    }

    /// Whether the piece holds lines that are shaped on demand rather than kept shaped.
    #[inline]
    pub fn is_evicted_inline(self, piece: Piece) -> bool {
        let Some(id) = self.fragment_id(piece) else {
            return false;
        };
        let Some(fragment) = self.fragments.get(id) else {
            return false;
        };
        match fragment.payload() {
            FragmentPayload::EvictedInline { .. } => true,
            FragmentPayload::LineRange { .. } => self.fragments.partial_lines(id).is_some(),
            _ => false,
        }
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
    pub fn parent(self, piece: Piece) -> Option<Piece> {
        let parent = self.fragment(piece)?.parent?;
        Some(self.fragment_piece(parent))
    }

    #[inline]
    pub fn children(self, piece: Piece) -> impl Iterator<Item = Piece> + 'a {
        match self.fragment_id(piece) {
            Some(id) => Children::Fragments(self.fragments.children(id)),
            None => Children::Empty,
        }
    }

    #[inline]
    pub fn facts(self, piece: Piece) -> Option<PieceFacts> {
        let id = self.fragment_id(piece)?;
        let fragment = self.fragments.get(id)?;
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
            is_anchored: fragment.is_anchored(),
            transform: self.fragments.transform_of(id, fragment).map(|t| t.matrix),
        })
    }

    #[inline]
    pub fn first_child(self, piece: Piece) -> Option<Piece> {
        let child = self.fragment(piece)?.first_child?;
        Some(self.fragment_piece(child))
    }

    #[inline]
    pub fn border_rect(self, piece: Piece) -> Option<PhysicalRect> {
        Some(self.fragment(piece)?.border_rect)
    }

    #[inline]
    pub fn next_sibling(self, piece: Piece) -> Option<Piece> {
        let next = self.fragment(piece)?.next_sibling?;
        Some(self.fragment_piece(next))
    }

    #[inline]
    pub fn node(self, piece: Piece) -> Option<NodeId> {
        self.fragment(piece)?.node_id
    }

    fragment_flag!(is_stacking_context);
    fragment_flag!(is_positioned);
    fragment_flag!(is_float);
    fragment_flag!(is_inline_level);
    fragment_flag!(skips_contents);
    fragment_flag!(visibility_hidden);
    fragment_flag!(is_fixed_position);
    fragment_flag!(clips_overflow);
    fragment_flag!(is_anchored);

    /// Whether a hit on the piece is ignored by pointer events.
    #[inline]
    pub fn pointer_events_none(self, piece: Piece) -> bool {
        self.fragment(piece)
            .is_some_and(|fragment| fragment.pointer_events_none())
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

    /// Counts the changes to the line payloads of the tree, which a reshape bumps.
    #[inline]
    pub fn line_epoch(self) -> u32 {
        self.fragments.line_epoch()
    }

    /// The pseudo-element that generated `piece`'s box or wraps it.
    #[inline]
    pub fn generating_pseudo(self, piece: Piece) -> Option<PseudoSource> {
        self.boxes?.generating_pseudo(self.box_id(piece)?)
    }

    /// The pseudo-element whose principal box `piece` is.
    #[inline]
    pub fn pseudo_box(self, piece: Piece) -> Option<PseudoSource> {
        self.boxes?.pseudo_box(self.box_id(piece)?)
    }

    /// The image URL of a generated replaced box, which has no DOM node to find it by.
    #[inline]
    pub fn content_image_url(self, piece: Piece) -> Option<&'a str> {
        let boxes = self.boxes?;
        boxes.content_image_url(self.box_id(piece)?)
    }

    #[inline]
    pub fn border_box(self, piece: Piece) -> Option<Rounded> {
        Some(Rounded(self.fragment(piece)?.border_rect))
    }

    #[inline]
    pub fn ink_overflow(self, piece: Piece) -> Option<PhysicalRect> {
        let id = self.fragment_id(piece)?;
        Some(self.fragments.get(id)?.ink_overflow(self.fragments))
    }

    #[inline]
    pub fn scroll_overflow(self, piece: Piece) -> Option<PhysicalSize> {
        let id = self.fragment_id(piece)?;
        Some(self.fragments.get(id)?.scroll_overflow(self.fragments))
    }

    #[inline]
    pub fn glyphs(self) -> SpanView<'a, FragmentGlyph> {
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
        let run = query::Run::new(self.glyphs(), item)?;
        let start = range.start.max(run.source.start);
        let end = range.end.min(run.source.end);
        if start >= end {
            return None;
        }
        let (from, length) = run.extent(text.text(), &(start..end));
        Some(from..from + length)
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
        let fragment = self.fragment(piece)?;
        Some(Rounded(fragment.content_rect(self.fragments)))
    }

    #[inline]
    pub fn padding_box(self, piece: Piece) -> Option<Rounded> {
        let fragment = self.fragment(piece)?;
        Some(Rounded(fragment.padding_rect(self.fragments)))
    }

    #[inline]
    pub fn edges(self, piece: Piece) -> Option<Edges> {
        let fragment = self.fragment(piece)?;
        Some(Edges {
            border: fragment.border(self.fragments),
            padding: fragment.padding(self.fragments),
        })
    }

    #[inline]
    pub fn margin(self, piece: Piece) -> Option<PhysicalEdges> {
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
        LinesWithItems::Fragments {
            tree: self.fragments,
            lines,
            index: 0,
        }
    }

    #[inline]
    pub fn lines(self, piece: Piece) -> impl Iterator<Item = Line<'a>> + 'a {
        let lines = match self.fragment(piece) {
            Some(fragment) => self.fragments.lines_for(fragment),
            None => &[],
        };
        LinesIter::Fragments {
            tree: self.fragments,
            lines,
            index: 0,
        }
    }

    #[inline]
    pub fn len(self) -> usize {
        self.fragments.len()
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
        moved.into_iter().map(|id| Piece::of_fragment(id.index()))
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
    pub fn transform(self, piece: Piece) -> Option<[f32; 6]> {
        self.fragments.transform(self.fragment_id(piece)?)
    }

    #[inline]
    pub fn transform_origin_pct(self, piece: Piece) -> [f32; 2] {
        self.fragment_id(piece)
            .map_or([0.5, 0.5], |id| self.fragments.transform_origin_pct(id))
    }

    #[inline]
    pub fn has_transform(self, piece: Piece) -> bool {
        self.fragment(piece).is_some_and(|f| f.has_transform())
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
        query::absolute_border_rect(self.fragments, self.fragment_id(piece)?, scroll)
    }

    #[inline]
    pub fn absolute_layout_rect(self, piece: Piece) -> Option<PhysicalRect> {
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
        query::visit_placed_fragments(self.fragments, start, start_matrix, |id, _, matrix| {
            visit(self.fragment_piece(id), matrix)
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
        self.fragment_id(piece).map_or_else(
            || query::IDENTITY,
            |id| query::viewport_transform(self.fragments, id, scroll),
        )
    }

    #[inline]
    pub fn doc_position(self, piece: Piece) -> Option<PhysicalPoint> {
        query::doc_position(self.fragments, self.fragment_id(piece)?)
    }

    #[inline]
    pub fn sticky_offset(self, piece: Piece, scroll: &ScrollState) -> PhysicalPoint {
        self.fragment_id(piece)
            .map_or_else(PhysicalPoint::default, |id| {
                query::compute_sticky_offset(self.fragments, id, scroll)
            })
    }

    #[inline]
    pub fn sticky_shift(self, piece: Piece, scroll: &ScrollState) -> PhysicalPoint {
        let mut shift = PhysicalPoint::default();
        let Some(id) = self.fragment_id(piece) else {
            return shift;
        };
        let chain = query::sticky_chain(self.fragments, id, scroll);
        for (_, offset) in chain.into_iter().rev() {
            shift.x += offset.x;
            shift.y += offset.y;
        }
        let anchor = query::anchor_scroll_shift(self.fragments, id, scroll);
        shift.x += anchor.x;
        shift.y += anchor.y;
        shift
    }

    #[inline]
    pub fn sticky_shifts(
        self,
        piece: Piece,
        scroll: &ScrollState,
    ) -> impl Iterator<Item = PhysicalPoint> {
        let anchor = self
            .fragment_id(piece)
            .map(|id| query::anchor_scroll_shift(self.fragments, id, scroll));
        let anchor = anchor.filter(|s| s.x != 0.0 || s.y != 0.0).into_iter();
        self.fragment_id(piece)
            .map_or_else(Vec::new, |id| {
                query::sticky_chain(self.fragments, id, scroll)
                    .into_iter()
                    .rev()
                    .map(|(_, shift)| shift)
                    .collect()
            })
            .into_iter()
            .chain(anchor)
    }

    #[inline]
    pub fn sticky_nodes(self) -> Vec<(Piece, Option<NodeId>)> {
        query::sticky_nodes(self.fragments)
            .into_iter()
            .map(|(id, node)| (self.fragment_piece(id), node))
            .collect()
    }

    #[inline]
    pub fn sticky_insets(self, piece: Piece) -> Option<[Option<f32>; 4]> {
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
                matches!(fragment.payload(), FragmentPayload::Sticky(_)).then_some(id)
            })?;
        let boxes = self.boxes?;
        let fragment = self.fragments.get(piece)?;
        let box_style = boxes.style(fragment.box_id)?;
        query::sticky_raw_insets(self.fragments, node, box_style.inset(), viewport)
    }

    #[inline]
    pub fn sticky_shift_for_node(self, node: NodeId, scroll: &ScrollState) -> PhysicalPoint {
        query::sticky_shift_for_node(self.fragments, node, scroll)
    }

    #[inline]
    pub fn composed_transform(self, piece: Piece) -> [f32; 6] {
        self.fragment_id(piece).map_or_else(
            || query::IDENTITY,
            |id| query::composed_transform(self.fragments, id),
        )
    }

    #[inline]
    pub fn bounding_client_rect(self, node: NodeId, scroll: &ScrollState) -> Option<PhysicalRect> {
        query::bounding_client_rect(self.fragments, node, scroll)
    }

    #[inline]
    pub fn inline_line_rects(self, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
        query::inline_line_rects(self.fragments, node, scroll)
    }

    /// Viewport-space client rects for a DOM node.
    #[inline]
    pub fn client_rects(self, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
        query::client_rects(self.fragments, node, scroll)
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

    /// The pieces under hit_point, topmost first in visual stacking order.
    #[inline]
    pub fn hit_candidates(self, hit_point: PhysicalPoint) -> impl Iterator<Item = Hit> + 'a {
        let hits = self.scroll.into_iter().flat_map(move |scroll| {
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
        });
        Box::new(hits)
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
