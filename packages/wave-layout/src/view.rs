// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::OnceCell;
use std::ops::Range;

use smallvec::SmallVec;
use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId};
use wave_text::fonts::FontRegistry;

use crate::box_tree::{BoxKind, BoxTree, PseudoSource};
use crate::field_text::FieldText;
use crate::style_extract::{BoxStyle, PositionKind};
use crate::fragment::{
    ColumnInfo, DetailedGridInfo, Fragment, FragmentChildren, FragmentGlyph, FragmentPayload,
    FragmentTree, LineBox, LineItem,
};
use crate::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::query::{self, RunText, ScrollState};
use crate::sort::{ordered_i32, sort_keyed};
use crate::sweep::read::{NodeIndex, ReadStyles, RecordChildren, RecordPiece, RecordView, RoundedCache};
use crate::sweep::read_lines::LinesRef;

use crate::sweep::walk::Records;
use crate::{BoxId, FragmentId, LayoutEngine};
pub use crate::sweep::read_lines::LineCache;
pub use crate::view_records::RecordSource;

/// The high bit of a piece marks a record index; without it the low bits are a dense fragment
/// index, shifted past the records.
const RECORD_BIT: u32 = 1 << 31;

/// The records of one page with the style table and node index that read them.
pub struct RecordRead<'a> {
    pub(crate) doc: &'a Document,
    pub(crate) records: &'a Records,
    pub(crate) styles: &'a ReadStyles,
    pub(crate) index: &'a NodeIndex,
    pub(crate) rounded: &'a RoundedCache,
    pub(crate) line_cache: Option<LineCache<'a>>,
    pub(crate) borrowed_lines: OnceCell<Vec<OnceCell<Option<LinesRef>>>>,
    #[allow(dead_code)]
    _calcs: crate::style_extract::CalcGuard,
}

#[derive(Clone, Copy)]
pub struct LayoutView<'a> {
    fragments: &'a FragmentTree,
    boxes: Option<&'a BoxTree>,
    scroll: Option<&'a ScrollState>,
    engine: Option<&'a LayoutEngine>,
    records: Option<&'a RecordSource<'a>>,
    read: Option<&'a RecordRead<'a>>,
    glyphs: Option<&'a [FragmentGlyph]>,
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

/// One line of a piece with its items, built from the records.
pub struct ViewLine {
    pub rect: PhysicalRect,
    pub baseline: f32,
    pub ascent: f32,
    pub descent: f32,
    pub central_baseline: bool,
    pub items: Vec<ViewItem>,
}

/// The lines of one record piece and the glyphs their text runs index.
pub struct ViewLines {
    pub lines: Vec<ViewLine>,
    pub glyphs: Vec<FragmentGlyph>,
}

/// Answer a boolean question from the records first, else from the bridge fragments.
macro_rules! record_flag {
    ($name:ident) => {
        #[inline]
        pub fn $name(self, piece: Piece) -> bool {
            if let Some(value) = self.record_answer(piece, |records, id| records.$name(id)) {
                return value;
            }
            self.fragment(piece)
                .is_some_and(|fragment| fragment.$name())
        }
    };
}

/// Lines of a piece from records, fragments, or nothing.
enum LinesIter<'a> {
    Records {
        view: LayoutView<'a>,
        lines: LinesRef,
        index: usize,
    },
    Fragments {
        tree: &'a FragmentTree,
        lines: &'a [LineBox],
        offset: u32,
        index: usize,
    },
}

impl<'a> Iterator for LinesIter<'a> {
    type Item = Line<'a>;

    fn next(&mut self) -> Option<Line<'a>> {
        match self {
            Self::Records { view, lines, index } => {
                let at = *index;
                let line = lines.lines.get(at)?;
                let (rect, baseline) = (line.rect, line.baseline);
                let start = line.item_start as usize;
                let end = start.saturating_add(line.item_len as usize);
                *index += 1;
                let items = lines.items.get(start..end).unwrap_or_default();
                let view = *view;
                let items = view.view_line_items(lines, at, items);
                Some(Line {
                    rect,
                    baseline,
                    items: LineItems::Owned(items),
                })
            }
            Self::Fragments {
                tree,
                lines,
                offset,
                index,
            } => {
                let line = lines.get(*index)?;
                *index += 1;
                Some(Line {
                    rect: line.rect,
                    baseline: line.baseline,
                    items: LineItems::Borrowed {
                        items: tree.line_items(line),
                        offset: *offset,
                    },
                })
            }
        }
    }
}

/// Lines with their items of a piece from records, fragments, or nothing.
enum LinesWithItems<'a> {
    Records {
        lines: &'a [LineBox],
        items: &'a [LineItem],
        index: usize,
    },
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
            Self::Records {
                lines,
                items,
                index,
            } => {
                let line = lines.get(*index)?;
                *index += 1;
                let start = line.item_start as usize;
                let end = start.saturating_add(line.item_len as usize);
                Some((line, items.get(start..end).unwrap_or_default()))
            }
            Self::Fragments { tree, lines, index } => {
                let line = lines.get(*index)?;
                *index += 1;
                Some((line, tree.line_items(line)))
            }
        }
    }
}

/// Hit candidates from records or the bridge fragments.
enum HitIter<'a> {
    Records(std::vec::IntoIter<Hit>),
    Fragments(Box<dyn Iterator<Item = Hit> + 'a>),
}

impl Iterator for HitIter<'_> {
    type Item = Hit;

    fn next(&mut self) -> Option<Hit> {
        match self {
            Self::Records(inner) => inner.next(),
            Self::Fragments(inner) => inner.next(),
        }
    }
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

#[derive(Clone)]
pub struct Line<'a> {
    rect: PhysicalRect,
    baseline: f32,
    items: LineItems<'a>,
}

#[derive(Clone)]
enum LineItems<'a> {
    Borrowed { items: &'a [LineItem], offset: u32 },
    Owned(Vec<ViewItem>),
}

enum LineItemsIter<'a> {
    Borrowed {
        items: std::slice::Iter<'a, LineItem>,
        offset: u32,
    },
    Owned(std::slice::Iter<'a, ViewItem>),
}

impl Iterator for LineItemsIter<'_> {
    type Item = ViewItem;

    fn next(&mut self) -> Option<ViewItem> {
        match self {
            Self::Borrowed { items, offset } => {
                let item = items.next()?;
                Some(view_item(item, *offset))
            }
            Self::Owned(items) => items.next().copied(),
        }
    }
}

fn view_item(item: &LineItem, offset: u32) -> ViewItem {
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
            piece: Piece::of_fragment(fragment_id.index(), offset),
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
        match &self.items {
            LineItems::Borrowed { items, offset } => LineItemsIter::Borrowed {
                items: items.iter(),
                offset: *offset,
            },
            LineItems::Owned(items) => LineItemsIter::Owned(items.iter()),
        }
    }
}

impl LayoutEngine {
    /// The records of the last layout, with the tables that read them. None when the old
    /// layout owns the page.
    pub fn record_read<'a>(&'a self, doc: &'a Document) -> Option<RecordRead<'a>> {
        let calcs = self.calcs.enter();
        let records = self.records.as_deref()?.read_records();
        let index = self.record_index.get_or_init(|| NodeIndex::build(records));
        let styles = self.record_styles.get_or_init(|| ReadStyles::new(records));
        let line_cache = self.record_fonts.as_ref().map(|fonts| {
            LineCache::with_fonts(RecordView::new(doc, styles, records, index, None), fonts)
        });
        Some(RecordRead {
            doc,
            records,
            styles,
            index,
            rounded: &self.record_rounded,
            line_cache,
            borrowed_lines: OnceCell::new(),
            _calcs: calcs,
        })
    }

    pub fn view(&self) -> LayoutView<'_> {
        LayoutView {
            fragments: self.fragments(),
            boxes: Some(self.boxes()),
            scroll: Some(self.scroll()),
            engine: Some(self),
            records: None,
            read: None,
            glyphs: None,
        }
    }

    /// Run `f` with a view over the last layout, backed by sweep records when no fragments exist.
    pub fn with_view<R>(&self, doc: &Document, f: impl FnOnce(LayoutView<'_>) -> R) -> R {
        if self.fragments().root().is_none() {
            if let Some(read) = self.record_read(doc) {
                let source = read.source();
                return f(LayoutView::from_read(&source, &read, self));
            }
        }
        f(self.view())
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
            read: None,
            glyphs: None,
        }
    }

    /// A view over one page's records, with the engine's fragments for the answers the records
    /// do not give yet.
    pub fn from_records(source: &'a RecordSource<'a>, engine: &'a LayoutEngine) -> Self {
        Self {
            fragments: engine.fragments(),
            boxes: Some(engine.boxes()),
            scroll: Some(engine.scroll()),
            engine: Some(engine),
            records: Some(source),
            read: None,
            glyphs: None,
        }
    }

    /// A view over one page's records and the read tables that answer geometry from them.
    pub fn from_read(
        source: &'a RecordSource<'a>,
        read: &'a RecordRead<'a>,
        engine: &'a LayoutEngine,
    ) -> Self {
        let mut view = Self::from_records(source, engine);
        view.read = Some(read);
        view
    }

    /// A copy of this view whose glyph lookups read `glyphs`, such as a record line cache's.
    pub fn with_glyphs<'b>(self, glyphs: &'b [FragmentGlyph]) -> LayoutView<'b>
    where
        'a: 'b,
    {
        LayoutView {
            fragments: self.fragments,
            boxes: self.boxes,
            scroll: self.scroll,
            engine: self.engine,
            records: self.records,
            read: self.read,
            glyphs: Some(glyphs),
        }
    }

    /// The cache that shapes this view's record lines on demand, when it has records.
    pub fn line_cache(self, fonts: &FontRegistry) -> Option<LineCache<'a>> {
        self.records.map(|records| records.line_cache(fonts))
    }

    /// Wrap a layout id as a piece, for callers that still hold one.
    /// Goes away with the switch to the new layout records.
    #[inline]
    pub fn piece(self, id: FragmentId) -> Piece {
        if self
            .records
            .is_some_and(|records| id.index() < records.len())
        {
            return Piece::of_record(id.index());
        }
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

    /// Ask the records of `piece` a question, when it has them.
    #[inline]
    fn record_answer<T>(
        self,
        piece: Piece,
        ask: impl FnOnce(&'a RecordSource<'a>, u32) -> Option<T>,
    ) -> Option<T> {
        let (id, records) = self.record_piece(piece)?;
        ask(records, id)
    }

    /// The element node or pseudo box that owns `piece`'s style.
    /// An inner fragment of a sticky pseudo box belongs to its outer fragment and is skipped.
    #[inline]
    pub fn style_owner(self, piece: Piece) -> Option<StyleOwner> {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(source) = records.pseudo_source(id) {
                return self.pseudo_box_id(piece, source).map(StyleOwner::Pseudo);
            }
            return records.style_node(id).map(StyleOwner::Node);
        }
        let fragment = self.fragment(piece)?;
        if let Some(node) = fragment.node_id {
            return Some(StyleOwner::Node(node));
        }
        let parent = fragment.parent.and_then(|id| self.fragments.get(id));
        let is_inner = parent.is_some_and(|parent| parent.box_id == fragment.box_id);
        (!is_inner).then_some(StyleOwner::Pseudo(fragment.box_id))
    }

    /// The pseudo box of a record piece, from the box tree or its bridge fragment.
    fn pseudo_box_id(self, piece: Piece, source: PseudoSource) -> Option<BoxId> {
        self.find_pseudo_box(source).or_else(|| {
            self.fragment(piece)
                .filter(|fragment| fragment.node_id.is_none())
                .map(|fragment| fragment.box_id)
        })
    }

    /// The box tree's pseudo box for `source`, for record pieces that have no fragment.
    fn find_pseudo_box(self, source: PseudoSource) -> Option<BoxId> {
        let boxes = self.boxes?;
        (0..boxes.len())
            .filter_map(|index| BoxId::from_index(index as u32))
            .find(|&id| {
                boxes.pseudo_box(id).is_some_and(|found| {
                    found.origin == source.origin && found.pseudo == source.pseudo
                })
            })
    }

    #[inline]
    pub fn own_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> + Clone + 'a {
        let record = self
            .records
            .and_then(|records| records.first_piece(node))
            .map(Piece::of_record);
        let offset = self.record_offset();
        // A node the records hold is one box; only the rest fall back to the bridge fragments.
        let list: &'a [FragmentId] = match record {
            Some(_) => &[],
            None => self.fragments.fragments_for_node(node),
        };
        record.into_iter().chain(
            list.iter()
                .copied()
                .map(move |id| Piece::of_fragment(id.index(), offset)),
        )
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

    /// Whether the piece has a child to paint, from the records or the bridge fragments.
    #[inline]
    pub fn has_children(self, piece: Piece) -> bool {
        if let Some((id, records)) = self.record_piece(piece) {
            return records.children(id).next().is_some();
        }
        self.facts(piece)
            .is_some_and(|facts| facts.first_child.is_some())
    }

    /// The band index of a piece's children when its fragments have one. Record children are
    /// walked from the first child through its siblings.
    #[inline]
    pub fn child_spans(self, piece: Piece) -> Option<crate::child_index::ParentIndex<'a>> {
        if self.record_piece(piece).is_some() {
            return None;
        }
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
        if let Some(sticky) = self.record_answer(piece, |records, id| records.is_sticky(id)) {
            return sticky;
        }
        self.fragment(piece)
            .is_some_and(|fragment| matches!(fragment.payload(), FragmentPayload::Sticky(_)))
    }

    #[inline]
    pub fn is_table_part(self, piece: Piece) -> bool {
        if let Some(table_part) = self.record_answer(piece, |records, id| records.is_table_part(id))
        {
            return table_part;
        }
        self.fragment(piece)
            .is_some_and(|fragment| fragment.is_table_part())
    }

    #[inline]
    pub fn contains(self, piece: Piece) -> bool {
        if let Some(live) = self.record_answer(piece, |records, id| Some(records.is_live(id))) {
            return live;
        }
        self.fragment(piece).is_some()
    }

    /// Whether the piece holds lines that are shaped on demand rather than kept shaped.
    #[inline]
    pub fn is_evicted_inline(self, piece: Piece) -> bool {
        if let Some(lines) = self.record_answer(piece, |records, id| records.has_lines(id)) {
            return lines;
        }
        self.fragment(piece).is_some_and(|fragment| {
            matches!(fragment.payload(), FragmentPayload::EvictedInline { .. })
        })
    }

    #[inline]
    pub fn has_evicted(self) -> bool {
        self.records.is_some() || self.fragments.has_evicted()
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
        if let Some((id, records)) = self.record_piece(piece) {
            return records.parent(id).map(Piece::of_record);
        }
        let parent = self.fragment(piece)?.parent?;
        Some(self.fragment_piece(parent))
    }

    #[inline]
    pub fn children(self, piece: Piece) -> impl Iterator<Item = Piece> + 'a {
        if let Some((id, records)) = self.record_piece(piece) {
            return Children::Records(records.children(id));
        }
        let offset = self.record_offset();
        match self.fragment_id(piece) {
            Some(id) => Children::Fragments(self.fragments.children(id), offset),
            None => Children::Empty,
        }
    }

    #[inline]
    pub fn facts(self, piece: Piece) -> Option<PieceFacts> {
        if let Some((id, records)) = self.record_piece(piece) {
            let border = records.border_box(id)?.0;
            let child = records.children(id).next();
            return Some(PieceFacts {
                border,
                node: records.style_node(id),
                first_child: child.map(|piece| Piece::of_record(piece.0)),
                next_sibling: records.next_paint_sibling(id).map(Piece::of_record),
                is_stacking_context: records.is_stacking_context(id).unwrap_or(false),
                is_fixed_position: records.is_fixed_position(id).unwrap_or(false),
                is_positioned: records.is_positioned(id).unwrap_or(false),
                is_float: records.is_float(id).unwrap_or(false),
                is_inline_level: records.is_inline_level(id).unwrap_or(false),
                clips_overflow: records.clips_overflow(id).unwrap_or(false),
                skips_contents: records.skips_contents(id).unwrap_or(false),
                is_sticky: records.is_sticky(id).unwrap_or(false),
                transform: records.transform(id),
            });
        }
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
            transform: self.fragments.transform(id),
        })
    }

    #[inline]
    pub fn next_sibling(self, piece: Piece) -> Option<Piece> {
        if let Some((id, records)) = self.record_piece(piece) {
            return records.next_paint_sibling(id).map(Piece::of_record);
        }
        let next = self.fragment(piece)?.next_sibling?;
        Some(self.fragment_piece(next))
    }

    #[inline]
    pub fn node(self, piece: Piece) -> Option<NodeId> {
        if let Some((id, records)) = self.record_piece(piece) {
            return records.style_node(id);
        }
        self.fragment(piece)?.node_id
    }

    record_flag!(is_stacking_context);
    record_flag!(is_positioned);
    record_flag!(is_float);
    record_flag!(is_inline_level);
    record_flag!(skips_contents);
    record_flag!(visibility_hidden);
    record_flag!(is_fixed_position);
    record_flag!(clips_overflow);

    /// Whether a hit on the piece is ignored by pointer events.
    #[inline]
    pub fn pointer_events_none(self, piece: Piece) -> bool {
        if self.record_piece(piece).is_some() {
            return self
                .box_style(piece)
                .is_some_and(|style| style.pointer_events_none());
        }
        self.fragment(piece)
            .is_some_and(|fragment| fragment.pointer_events_none())
    }

    #[inline]
    fn record_fixed_position(self, piece: Piece) -> bool {
        if self.record_piece(piece).is_some() {
            return self
                .box_style(piece)
                .is_some_and(|style| style.position == PositionKind::Fixed);
        }
        self.fragment(piece)
            .is_some_and(|fragment| fragment.is_fixed_position())
    }

    #[inline]
    fn element_name(self, piece: Piece) -> Option<&'a str> {
        let read = self.read?;
        let node = self.node(piece)?;
        let el = read.doc.element(node)?;
        Some(&el.local_name)
    }

    #[inline]
    fn is_body_piece(self, piece: Piece) -> bool {
        self.element_name(piece) == Some("body")
    }

    #[inline]
    fn offset_root(self, piece: Piece) -> bool {
        self.record_fixed_position(piece)
            || matches!(self.element_name(piece), Some("body" | "html"))
    }

    #[inline]
    pub fn z_index(self, piece: Piece) -> Option<i32> {
        if let Some((id, records)) = self.record_piece(piece) {
            return records.z_index(id);
        }
        let id = self.fragment_id(piece)?;
        self.fragments.get(id)?.z_index(self.fragments)
    }

    #[inline]
    pub fn has_lines(self, piece: Piece) -> bool {
        if let Some(lines) = self.record_answer(piece, |records, id| records.has_lines(id)) {
            return lines;
        }
        let Some(fragment) = self.fragment(piece) else {
            return false;
        };
        !self.fragments.lines_for(fragment).is_empty()
            || matches!(fragment.payload(), FragmentPayload::LineRange { .. })
    }

    /// The lines of a record piece, shaped on demand. None for fragment pieces and for a page
    /// that has no line cache.
    pub fn record_lines(self, piece: Piece, cache: &LineCache<'_>) -> Option<ViewLines> {
        let id = self.record_piece(piece)?.0;
        let mut lines = cache.lines_ref(RecordPiece(id))?;
        let glyphs = std::mem::take(&mut lines.glyphs);
        let mut out = ViewLines {
            lines: Vec::with_capacity(lines.lines.len()),
            glyphs,
        };
        for (index, line) in lines.lines.iter().enumerate() {
            let start = line.item_start as usize;
            let end = start.saturating_add(line.item_len as usize);
            let items = lines.items.get(start..end).unwrap_or_default();
            let items = self.view_line_items(&lines, index, items);
            out.lines.push(ViewLine {
                rect: line.rect,
                baseline: line.baseline,
                ascent: line.ascent,
                descent: line.descent,
                central_baseline: line.central_baseline,
                items,
            });
        }
        Some(out)
    }

    fn view_line_items(self, lines: &LinesRef, index: usize, items: &[LineItem]) -> Vec<ViewItem> {
        let (from, len) = lines.line_atomics.get(index).copied().unwrap_or((0, 0));
        let (from, to) = (from as usize, from as usize + len as usize);
        let atomics = lines.atomics.get(from..to).unwrap_or_default();
        let mut out: Vec<ViewItem> = Vec::with_capacity(items.len() + atomics.len());
        out.extend(items.iter().map(|item| view_item(item, 0)));
        for atomic in atomics {
            let Some(piece) = atomic.node.and_then(|node| self.first_piece(node)) else {
                continue;
            };
            out.push(ViewItem::Atomic {
                piece,
                x: atomic.x,
                y: atomic.y,
            });
        }
        out
    }

    /// The pseudo-element that generated `piece`'s box or wraps it, from records or boxes.
    #[inline]
    pub fn generating_pseudo(self, piece: Piece) -> Option<PseudoSource> {
        if let Some(source) = self.record_answer(piece, |records, id| records.pseudo_source(id)) {
            return Some(source);
        }
        self.boxes?.generating_pseudo(self.box_id(piece)?)
    }

    /// The pseudo-element whose principal box `piece` is.
    #[inline]
    pub fn pseudo_box(self, piece: Piece) -> Option<PseudoSource> {
        if let Some(source) = self.record_answer(piece, |records, id| records.pseudo_source(id)) {
            return Some(source);
        }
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
        if let Some(rect) = self.record_answer(piece, |records, id| records.border_box(id)) {
            return Some(rect);
        }
        Some(Rounded(self.fragment(piece)?.border_rect))
    }

    #[inline]
    pub fn ink_overflow(self, piece: Piece) -> Option<PhysicalRect> {
        if let Some(rect) = self.record_answer(piece, |records, id| records.ink_overflow(id)) {
            return Some(rect);
        }
        let id = self.fragment_id(piece)?;
        Some(self.fragments.get(id)?.ink_overflow(self.fragments))
    }

    #[inline]
    pub fn scroll_overflow(self, piece: Piece) -> Option<PhysicalSize> {
        if let Some(size) = self.record_answer(piece, |records, id| records.scroll_overflow(id)) {
            return Some(size);
        }
        let id = self.fragment_id(piece)?;
        Some(self.fragments.get(id)?.scroll_overflow(self.fragments))
    }

    #[inline]
    pub fn glyphs(self) -> &'a [FragmentGlyph] {
        self.glyphs.unwrap_or_else(|| self.fragments.glyphs())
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
        if let Some(rect) = self.record_answer(piece, |records, id| records.content_box(id)) {
            return Some(rect);
        }
        let fragment = self.fragment(piece)?;
        Some(Rounded(fragment.content_rect(self.fragments)))
    }

    #[inline]
    pub fn padding_box(self, piece: Piece) -> Option<Rounded> {
        if let Some(rect) = self.record_answer(piece, |records, id| records.padding_box(id)) {
            return Some(rect);
        }
        let fragment = self.fragment(piece)?;
        Some(Rounded(fragment.padding_rect(self.fragments)))
    }

    #[inline]
    pub fn edges(self, piece: Piece) -> Option<Edges> {
        if let Some(edges) = self.record_answer(piece, |records, id| records.edges(id)) {
            return Some(edges);
        }
        let fragment = self.fragment(piece)?;
        Some(Edges {
            border: fragment.border(self.fragments),
            padding: fragment.padding(self.fragments),
        })
    }

    #[inline]
    pub fn margin(self, piece: Piece) -> Option<PhysicalEdges> {
        if let Some(margin) = self.record_answer(piece, |records, id| records.margin(id)) {
            return Some(margin);
        }
        let fragment = self.fragment(piece)?;
        Some(fragment.margin(self.fragments))
    }

    #[inline]
    pub fn box_id(self, piece: Piece) -> Option<BoxId> {
        if let Some((id, records)) = self.record_piece(piece) {
            if let Some(source) = records.pseudo_source(id) {
                return self.pseudo_box_id(piece, source);
            }
            if records.style_node(id).is_none() {
                return self.parent(piece).and_then(|parent| self.box_id(parent));
            }
            if let Some(fragment) = self.fragment(piece) {
                return Some(fragment.box_id);
            }
            return BoxId::from_index(0x8000_0000 | id);
        }
        Some(self.fragment(piece)?.box_id)
    }

    #[inline]
    pub fn box_kind(self, piece: Piece) -> Option<BoxKind> {
        if let (Some(id), Some(read)) = (piece.record(), self.read) {
            if let Some(kind) = read.box_kind(id) {
                return Some(kind);
            }
        }
        let boxes = self.boxes?;
        let fragment = self.fragment(piece)?;
        Some(boxes.get(fragment.box_id)?.kind)
    }

    #[inline]
    pub fn box_style(self, piece: Piece) -> Option<&'a BoxStyle> {
        if let Some(style) = self.record_answer(piece, |records, id| records.box_style(id)) {
            return Some(style);
        }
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
        if let Some(id) = piece.record() {
            if let Some(lines) = self.read.and_then(|read| read.borrowed_lines(id)) {
                return LinesWithItems::Records {
                    lines: &lines.lines,
                    items: &lines.items,
                    index: 0,
                };
            }
        }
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
        if let Some(id) = piece.record() {
            if let Some(lines) = self
                .read
                .and_then(|read| read.record_line_cache())
                .and_then(|cache| cache.lines_ref(RecordPiece(id)))
            {
                return LinesIter::Records {
                    view: self,
                    lines,
                    index: 0,
                };
            }
        }
        let offset = self.record_offset();
        let lines = match self.fragment(piece) {
            Some(fragment) => self.fragments.lines_for(fragment),
            None => &[],
        };
        LinesIter::Fragments {
            tree: self.fragments,
            lines,
            offset,
            index: 0,
        }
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
    pub fn transform(self, piece: Piece) -> Option<[f32; 6]> {
        if let Some(matrix) = self.record_answer(piece, |records, id| records.transform(id)) {
            return Some(matrix);
        }
        self.fragments.transform(self.fragment_id(piece)?)
    }

    #[inline]
    pub fn transform_origin_pct(self, piece: Piece) -> [f32; 2] {
        if let Some(origin) =
            self.record_answer(piece, |records, id| records.transform_origin_pct(id))
        {
            return origin;
        }
        self.fragment_id(piece)
            .map_or([0.5, 0.5], |id| self.fragments.transform_origin_pct(id))
    }

    #[inline]
    pub fn line_pieces(self, node: NodeId) -> SmallVec<[Piece; 2]> {
        if let Some(read) = self.read {
            if let Some(cache) = read.record_line_cache() {
                let mut out = SmallVec::new();
                if let Some(piece) = cache.line_piece(node) {
                    out.push(Piece::of_record(piece.0));
                }
                return out;
            }
        }
        query::fragments_with_lines_for(self.fragments, node)
            .into_iter()
            .map(|id| self.fragment_piece(id))
            .collect()
    }

    #[inline]
    pub fn absolute_border_rect(self, piece: Piece, scroll: &ScrollState) -> Option<PhysicalRect> {
        if let Some(rect) = self.record_answer(piece, |records, id| {
            records.absolute_border_rect(id, scroll)
        }) {
            return Some(rect);
        }
        query::absolute_border_rect(self.fragments, self.fragment_id(piece)?, scroll)
    }

    #[inline]
    pub fn absolute_layout_rect(self, piece: Piece) -> Option<PhysicalRect> {
        if let Some(rect) =
            self.record_answer(piece, |records, id| records.absolute_layout_rect(id))
        {
            return Some(rect);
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
        if let (Some(id), Some(read)) = (start.record(), self.read) {
            read.visit_placed(id, start_matrix, &mut |id, matrix| {
                visit(Piece::of_record(id), matrix)
            });
            return;
        }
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
        if let Some(read) = self.read {
            if let Some(metrics) = read.scroll_metrics(node, scroll) {
                return Some(metrics);
            }
        }
        query::scroll_metrics(self.fragments, node, scroll)
    }

    #[inline]
    pub fn scroll_excess_from_metrics(
        self,
        node: NodeId,
        metrics: query::ScrollMetrics,
    ) -> Option<(f32, f32)> {
        if let Some(read) = self.read {
            if let Some(excess) = read.scroll_excess_from_metrics(node, metrics) {
                return Some(excess);
            }
        }
        query::scroll_excess_from_metrics(self.fragments, node, metrics)
    }

    #[inline]
    pub fn viewport_transform(self, piece: Piece, scroll: &ScrollState) -> [f32; 6] {
        if let Some(matrix) =
            self.record_answer(piece, |records, id| records.viewport_transform(id, scroll))
        {
            return matrix;
        }
        self.fragment_id(piece).map_or_else(
            || query::IDENTITY,
            |id| query::viewport_transform(self.fragments, id, scroll),
        )
    }

    #[inline]
    pub fn doc_position(self, piece: Piece) -> Option<PhysicalPoint> {
        if let Some(point) = self.record_answer(piece, |records, id| records.doc_position(id)) {
            return Some(point);
        }
        query::doc_position(self.fragments, self.fragment_id(piece)?)
    }

    #[inline]
    pub fn sticky_offset(self, piece: Piece, scroll: &ScrollState) -> PhysicalPoint {
        if let Some(offset) =
            self.record_answer(piece, |records, id| records.sticky_offset(id, scroll))
        {
            return offset;
        }
        self.fragment_id(piece)
            .map_or_else(PhysicalPoint::default, |id| {
                query::compute_sticky_offset(self.fragments, id, scroll)
            })
    }

    #[inline]
    pub fn sticky_shift(self, piece: Piece, scroll: &ScrollState) -> PhysicalPoint {
        if let Some(shift) =
            self.record_answer(piece, |records, id| records.sticky_shift(id, scroll))
        {
            return shift;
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
        let shifts = self.record_answer(piece, |records, id| records.sticky_shifts(id, scroll));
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
        query::sticky_raw_insets(self.fragments, node, box_style.inset(), viewport)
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
        if let Some(matrix) =
            self.record_answer(piece, |records, id| records.composed_transform(id))
        {
            return matrix;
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
        if let Some(read) = self.read {
            if let Some(cache) = read.record_line_cache() {
                if let Some(rects) = cache.inline_line_rects(node, scroll) {
                    if !rects.is_empty() {
                        return rects;
                    }
                }
            }
            if let Some(rects) = read.client_rects(node, scroll) {
                return rects;
            }
        }
        query::inline_line_rects(self.fragments, node, scroll)
    }

    /// Viewport-space client rects for a DOM node.
    #[inline]
    pub fn client_rects(self, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
        if let Some(read) = self.read {
            if let Some(rects) = read.client_rects(node, scroll) {
                return rects;
            }
        }
        query::client_rects(self.fragments, node, scroll)
    }

    #[inline]
    pub fn text_node_rect(self, node: NodeId, scroll: &ScrollState) -> Option<PhysicalRect> {
        if let Some(read) = self.read {
            if let Some(cache) = read.record_line_cache() {
                if let Some(rect) = cache.text_node_rect(node, scroll) {
                    return Some(rect);
                }
            }
        }
        query::text_node_rect(self.fragments, node, scroll)
    }

    #[inline]
    pub fn split_inline_offset_box(self, node: NodeId) -> Option<PhysicalRect> {
        query::split_inline_offset_box(self.fragments, node)
    }

    #[inline]
    pub fn node_y_ranges(self) -> Vec<(NodeId, f32, f32)> {
        if let Some(read) = self.read {
            if let Some(cache) = read.record_line_cache() {
                return cache.node_y_ranges();
            }
        }
        query::node_y_ranges(self.fragments)
    }

    #[inline]
    pub fn resize_observer_boxes(self, node: NodeId) -> Option<[f32; 4]> {
        if let Some(read) = self.read {
            if let Some(boxes) = read.resize_observer_boxes(node) {
                return Some(boxes);
            }
        }
        query::resize_observer_boxes(self.fragments, node)
    }

    /// The pieces under hit_point, topmost first in visual stacking order.
    #[inline]
    pub fn hit_candidates(self, hit_point: PhysicalPoint) -> impl Iterator<Item = Hit> + 'a {
        if self.read.is_some() {
            return HitIter::Records(record_hit_candidates(self, hit_point).into_iter());
        }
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
        HitIter::Fragments(Box::new(hits))
    }

    /// The pseudo-element a hit on `piece` landed in.
    #[inline]
    pub fn hit_pseudo(self, piece: Piece) -> Option<PseudoElement> {
        if let (Some(id), Some(read)) = (piece.record(), self.read) {
            return read.hit_pseudo(id);
        }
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
        if let Some(read) = self.read {
            let scroll = self.scroll?;
            let cache = read.record_line_cache()?;
            let root = self.root_piece()?;
            let mut order = Vec::new();
            record_stacking_order(self, root, &mut order);
            let mut nearest: Option<(f32, (NodeId, usize))> = None;
            for piece in order.into_iter().rev() {
                if self.visibility_hidden(piece) || self.pointer_events_none(piece) {
                    continue;
                }
                if !record_point_in_clipping_ancestors(self, piece, hit_point, scroll) {
                    continue;
                }
                let Some(id) = piece.record() else {
                    continue;
                };
                let matrix = self.viewport_transform(piece, scroll);
                let Some(inv) = query::mat_invert(matrix) else {
                    continue;
                };
                let (lx, ly) = query::mat_apply(inv, hit_point.x, hit_point.y);
                let local = query::point(lx, ly);
                let Some((away, caret)) = cache.caret_in_piece(RecordPiece(id), local, doc) else {
                    continue;
                };
                if nearest.is_some_and(|(least, _)| least <= away) {
                    continue;
                }
                nearest = Some((away, caret));
                if away == 0.0 {
                    break;
                }
            }
            return nearest.map(|(_, caret)| caret);
        }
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

#[derive(Default)]
struct RecordFlowOrder {
    blocks: Vec<Piece>,
    floats: Vec<Piece>,
    inline: Vec<Piece>,
}

impl RecordFlowOrder {
    fn extend_into(self, out: &mut Vec<Piece>) {
        out.extend(self.blocks);
        out.extend(self.floats);
        out.extend(self.inline);
    }
}

enum RecordZeroOrder {
    Stack(Piece),
    Auto(Vec<Piece>),
}

#[derive(Default)]
struct RecordHitBuckets {
    neg: Vec<(i32, usize, Piece)>,
    pos0: Vec<(usize, RecordZeroOrder)>,
    pos: Vec<(i32, usize, Piece)>,
}

fn record_paint_children(view: LayoutView<'_>, piece: Piece) -> SmallVec<[Piece; 8]> {
    let mut out: SmallVec<[Piece; 8]> = SmallVec::new();
    for child in view.children(piece) {
        if !view.is_positioned(child) {
            out.push(child);
        }
    }
    for child in view.children(piece) {
        if view.is_positioned(child) {
            out.push(child);
        }
    }
    out
}

fn record_hit_order_key(view: LayoutView<'_>, piece: Piece, count: usize) -> usize {
    if let Some(node) = view.node(piece) {
        return node.index() as usize * 2;
    }
    if let Some(source) = view.generating_pseudo(piece) {
        return source.origin.index() as usize * 2 + 1;
    }
    u32::MAX as usize + count
}

fn record_hit_order(view: LayoutView<'_>, root: Piece, out: &mut Vec<Piece>) {
    out.push(root);
    let mut buckets = RecordHitBuckets::default();
    let mut flow = RecordFlowOrder::default();
    let mut counter = 0usize;
    record_hit_participants(view, root, &mut counter, &mut flow, &mut buckets);
    sort_keyed(&mut buckets.neg, &mut |a| (ordered_i32(a.0), a.1));
    for (_, _, piece) in buckets.neg {
        record_hit_order(view, piece, out);
    }
    flow.extend_into(out);
    sort_keyed(&mut buckets.pos0, &mut |a| (a.0, 0));
    for (_, entry) in buckets.pos0 {
        match entry {
            RecordZeroOrder::Stack(piece) => record_hit_order(view, piece, out),
            RecordZeroOrder::Auto(local) => out.extend(local),
        }
    }
    sort_keyed(&mut buckets.pos, &mut |a| (ordered_i32(a.0), a.1));
    for (_, _, piece) in buckets.pos {
        record_hit_order(view, piece, out);
    }
}

fn record_hit_participants(
    view: LayoutView<'_>,
    parent: Piece,
    counter: &mut usize,
    flow: &mut RecordFlowOrder,
    buckets: &mut RecordHitBuckets,
) {
    if view.skips_contents(parent) {
        return;
    }
    for child in record_paint_children(view, parent) {
        let order = record_hit_order_key(view, child, *counter);
        *counter += 1;
        if view.is_stacking_context(child) {
            let zval = view.z_index(child).unwrap_or(0);
            if zval < 0 {
                buckets.neg.push((zval, order, child));
            } else if zval > 0 {
                buckets.pos.push((zval, order, child));
            } else {
                buckets.pos0.push((order, RecordZeroOrder::Stack(child)));
            }
        } else if view.is_positioned(child) {
            let mut local = RecordFlowOrder::default();
            record_hit_participants(view, child, counter, &mut local, buckets);
            let mut own = vec![child];
            local.extend_into(&mut own);
            buckets.pos0.push((order, RecordZeroOrder::Auto(own)));
        } else if view.is_float(child) {
            let mut sub = RecordFlowOrder::default();
            record_hit_participants(view, child, counter, &mut sub, buckets);
            flow.floats.push(child);
            sub.extend_into(&mut flow.floats);
        } else if view.is_inline_level(child) {
            let mut sub = RecordFlowOrder::default();
            record_hit_participants(view, child, counter, &mut sub, buckets);
            flow.inline.push(child);
            sub.extend_into(&mut flow.inline);
        } else {
            flow.blocks.push(child);
            record_hit_participants(view, child, counter, flow, buckets);
        }
    }
}

enum RecordZeroEntry {
    Stack(Piece),
    Auto(Vec<Piece>),
}

fn record_stacking_order(view: LayoutView<'_>, root: Piece, out: &mut Vec<Piece>) {
    out.push(root);
    let mut neg = Vec::new();
    let mut pos0 = Vec::new();
    let mut pos = Vec::new();
    let mut flow = Vec::new();
    let mut counter = 0usize;
    record_stacking_participants(
        view,
        root,
        &mut counter,
        &mut flow,
        &mut neg,
        &mut pos0,
        &mut pos,
    );
    sort_keyed(&mut neg, &mut |a| (ordered_i32(a.0), a.1));
    for (_, _, piece) in neg {
        record_stacking_order(view, piece, out);
    }
    out.extend(flow);
    sort_keyed(&mut pos0, &mut |a| (a.0, 0));
    for (_, entry) in pos0 {
        match entry {
            RecordZeroEntry::Stack(piece) => record_stacking_order(view, piece, out),
            RecordZeroEntry::Auto(local) => out.extend(local),
        }
    }
    sort_keyed(&mut pos, &mut |a| (ordered_i32(a.0), a.1));
    for (_, _, piece) in pos {
        record_stacking_order(view, piece, out);
    }
}

fn record_stacking_participants(
    view: LayoutView<'_>,
    parent: Piece,
    counter: &mut usize,
    flow: &mut Vec<Piece>,
    neg: &mut Vec<(i32, usize, Piece)>,
    pos0: &mut Vec<(usize, RecordZeroEntry)>,
    pos: &mut Vec<(i32, usize, Piece)>,
) {
    for child in record_paint_children(view, parent) {
        let order = view
            .node(child)
            .map_or(u32::MAX as usize + *counter, |node| node.index() as usize);
        *counter += 1;
        if view.is_stacking_context(child) {
            let zval = view.z_index(child).unwrap_or(0);
            if zval < 0 {
                neg.push((zval, order, child));
            } else if zval > 0 {
                pos.push((zval, order, child));
            } else {
                pos0.push((order, RecordZeroEntry::Stack(child)));
            }
        } else if view.is_positioned(child) {
            let mut local = vec![child];
            record_stacking_participants(view, child, counter, &mut local, neg, pos0, pos);
            pos0.push((order, RecordZeroEntry::Auto(local)));
        } else {
            flow.push(child);
            record_stacking_participants(view, child, counter, flow, neg, pos0, pos);
        }
    }
}

fn record_point_in_clipping_ancestors(
    view: LayoutView<'_>,
    piece: Piece,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> bool {
    let is_fixed = |candidate: Piece| {
        view.record_fixed_position(candidate)
            || (view.offset_root(candidate)
                && view.is_positioned(candidate)
                && !view.is_body_piece(candidate))
    };
    let mut fixed_skip = is_fixed(piece);
    let root = view.root_piece();
    let mut current = view.parent(piece);
    while let Some(ancestor) = current {
        if root == Some(ancestor) {
            break;
        }
        let ancestor_fixed = is_fixed(ancestor);
        if fixed_skip && view.transform(ancestor).is_some() {
            fixed_skip = false;
        }
        if view.clips_overflow(ancestor) && !fixed_skip {
            let matrix = view.viewport_transform(ancestor, scroll);
            let Some(rect) = view.border_box(ancestor).map(|rounded| rounded.0) else {
                return false;
            };
            let Some(edges) = view.edges(ancestor) else {
                return false;
            };
            let local = query::rect(
                edges.border.left,
                edges.border.top,
                (rect.width - edges.border.left - edges.border.right).max(0.0),
                (rect.height - edges.border.top - edges.border.bottom).max(0.0),
            );
            let clip_rect = query::transform_local_rect(matrix, local);
            if !query::rect_contains(clip_rect, hit_point) {
                return false;
            }
        }
        if ancestor_fixed {
            fixed_skip = true;
        }
        current = view.parent(ancestor);
    }
    true
}

fn record_hit_candidates(view: LayoutView<'_>, hit_point: PhysicalPoint) -> Vec<Hit> {
    let Some(scroll) = view.scroll else {
        return Vec::new();
    };
    let Some(root) = view.root_piece() else {
        return Vec::new();
    };
    let mut order = Vec::new();
    record_hit_order(view, root, &mut order);
    let cache = view.read.and_then(|read| read.record_line_cache());
    let mut out = Vec::new();
    for piece in order.into_iter().rev() {
        if view.visibility_hidden(piece) || view.pointer_events_none(piece) {
            continue;
        }
        if !record_point_in_clipping_ancestors(view, piece, hit_point, scroll) {
            continue;
        }
        let Some(rect) = view.border_box(piece).map(|rounded| rounded.0) else {
            continue;
        };
        let matrix = view.viewport_transform(piece, scroll);
        let Some(inv) = query::mat_invert(matrix) else {
            continue;
        };
        let (lx, ly) = query::mat_apply(inv, hit_point.x, hit_point.y);
        let local = query::point(lx, ly);
        let bounds = query::rect(0.0, 0.0, rect.width, rect.height);
        if !query::rect_contains(bounds, local) {
            continue;
        }
        let mut node = view.node(piece);
        if node.is_none() {
            node = view
                .box_id(piece)
                .and_then(|box_id| view.pseudo_hit_node(box_id));
        }
        let base = Hit { piece, node };
        if !view.skips_contents(piece) {
            if let (Some(cache), Some(id)) = (cache, piece.record()) {
                if let Some((node, atomic)) = cache.inline_hit(RecordPiece(id), local) {
                    let piece = atomic.map_or(piece, |atomic| Piece::of_record(atomic.0));
                    let hit = Hit {
                        piece,
                        node: Some(node),
                    };
                    if hit != base {
                        out.push(hit);
                    }
                }
            }
        }
        out.push(base);
    }
    out
}
