// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline formatting, intrinsic sizing, line breaking, and glyph placement.
mod baseline;
mod floats;
pub mod first_line;

#[rustfmt::skip]
mod inner {
mod ellipsis;
mod justify;
mod prepared;
mod ruby_lines;
mod spacing_trim;
mod word_pieces;
mod wrap_style;
use ellipsis::{Cut, Room, Shown, ShownGlyphs};
pub(crate) use prepared::PreparedInlines;
use prepared::{prepare, ContentKey, SizeUse};
use word_pieces::WordPieces;
use super::baseline::{Alignment, BaselineShift, BoxExtents, ParentMetrics};
use super::floats::{FloatFrame, LineFloat};
use super::first_line::{first_line_break_before, first_line_cutoff, first_line_marker, first_line_note_break, first_line_style_at, split_first_line_text, FirstLineRun};
use std::cell::Cell;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use style::values::computed::UnicodeBidi;
use wave_dom::flat_tree::{flat_parent, for_each_flat_child};
use wave_dom::NodeKind;
use wave_text::bidi_segment::{
    collapse_whitespace_into_ascii_flag, edge_grapheme, grapheme_boundaries, line_break_opportunities_configured,
    reset_trailing_line_ws_levels, resolve_bidi_runs_known_ascii,
    visual_reorder_levels_into, BidiRun, BreakOpportunity, LineBreakConfig, WhiteSpaceMode,
};
use wave_text::fonts::{FontFamilyRef, FontId, FontResolveOptions, ResolvedFont};
use wave_text::shape::{ShapeContext, ShapedBuffer, ShapedGlyph, ShapedRun, ShapeRunOptions, ShapeRunParams};
use crate::fc::ruby::BaseContent;
use crate::box_tree::{is_inline_level_box, BoxKind, BoxNode, BoxTree, StyleId};
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate, OofStaticPosition};
use crate::fc::block::{align_content_shift, cell_block_sizing, clear_flags, logical_place, ratio_block_from_inline, ratio_border_box, ratio_inline_from_block, reproject_space, root_effective_mode_dir, solve_auto_margins};
use crate::fc::align::{inline_start_side, PhysSide};
use crate::fc::inline_block_baseline::inline_block_baseline;
use crate::fc::{union_rect, LayoutCtx};
use crate::fragment::{needs_stand_in, EvictedLine, FragmentInit, FragmentPayload, LineBox, LineItem};
use crate::sort::sort_keyed;
use crate::geometry::{ceil_to_layout_unit, Direction, IntrinsicSizes, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{extract_box_style, is_filtered_inline, is_relative_inline, BoxSizing, BoxStyle, ClearSide, DisplayMode, FloatSide, FontFamilyEntry, FontVariantCapsMode, LengthPct, LengthPctAuto, ListStyleType, OverflowMode, OverflowWrap, PositionKind, TextAlign, TextWrapStyle, VerticalAlign};
use crate::{BoxId, FragmentId};
use wave_text::font_choice::FontChoices;
pub(super) const FIT_SLACK: f32 = 1e-3;
#[cfg(test)]
thread_local! {
    static SHORT_PATHS: std::cell::Cell<bool> = std::cell::Cell::new(true);
    static FAST_PLAN_HITS: std::cell::Cell<u32> = std::cell::Cell::new(0);
    static BIDI_SKIP_HITS: std::cell::Cell<u32> = std::cell::Cell::new(0);
}
#[cfg(test)]
fn short_paths() -> bool { SHORT_PATHS.with(|value| value.get()) }
#[cfg(not(test))]
fn short_paths() -> bool { true }
type NodeId = wave_dom::NodeId;

/// `resolve_style_font_text` through the choices kept in the text context. `font_key` is the
/// style's `font_choice_key`, which the caller computes once for many pieces of text.
#[inline]
fn choose_font(choices: &mut FontChoices, fonts: &wave_text::fonts::FontRegistry, font_key: u64, style: &BoxStyle, text: &str, language: Option<&str>) -> Option<(FontId, f32)> {
    if fonts.is_empty() {
        return None;
    }
    choices.get_or_resolve(font_key, text, language, || {
        resolve_style_font_text(fonts, style, text, language).map(|resolved| (resolved.id, resolved.weight))
    })
}

#[cold]
#[inline(never)]
fn new_inline_scratch() -> Box<InlineScratch> {
    Box::new(InlineScratch::default())
}

#[derive(Clone, Copy)]
struct ActiveSpan { node: Option<NodeId>, generated_by: Option<BoxId>, min_x: f32, max_x: f32, opacity: f32, offset_x: f32, offset_y: f32, ascent: f32, descent: f32, base: BaselineShift, shift: f32, cut_start: bool, clone: bool, clone_start: f32, clone_end: f32, carried_start: f32, carried_end: f32, carried: bool, before: f32, plain: bool, stand_in: bool, counts_up: bool, has_margin: bool, union_ok: bool, top: f32, bottom: f32 }
/// Containing block that a positioned inline element forms, grown as its lines are placed so a
/// box anchored to it does not search the fragments of every other inline element.
#[derive(Clone)]
struct RelativeOwner {
    style_id: StyleId,
    offset_y: f32,
    base: BaselineShift,
    line: Option<(f32, f32)>,
    ends: Option<(PhysicalRect, PhysicalRect)>,
    min: (f32, f32),
    max: (f32, f32),
}

impl RelativeOwner {
    fn new(style_id: StyleId) -> Self {
        Self { style_id, offset_y: 0.0, base: BaselineShift::default(), line: None, ends: None, min: (f32::INFINITY, f32::INFINITY), max: (f32::NEG_INFINITY, f32::NEG_INFINITY) }
    }

    fn add_fragment(&mut self, rect: PhysicalRect) {
        self.ends = Some((self.ends.map_or(rect, |(first, _)| first), rect));
        self.min = (self.min.0.min(rect.x), self.min.1.min(rect.y));
        self.max = (self.max.0.max(rect.x + rect.width), self.max.1.max(rect.y + rect.height));
    }
}

/// A piece of a text node that `::first-letter` split. Pieces shape apart, so each one says which
/// box styles it and whether it goes on with a word of the piece before it.
#[derive(Clone, Copy)]
struct TextPiece { node: NodeId, start: u32, letter_box: Option<BoxId>, continues_word: bool }

/// Capacity in bytes above which a scratch buffer grown for a large paragraph is released.
const TRIM_BYTES: usize = 32 << 10;

/// Reusable scratch buffers shared across inline formatting contexts in one layout pass.
#[derive(Default)]
pub struct InlineScratch {
    pub(super) collapsed_buf: String,
    text_pieces: Vec<TextPiece>,
    /// Start in `collapsed_buf` and offset in its node of each text that does not begin its node,
    /// ascending. Runs must count from the start of the node, or no DOM offset finds them.
    source_offsets: Vec<(u32, u32)>,
    /// Start in `collapsed_buf` and box of each generated text, ascending. A side table
    /// because DOM text far outnumbers it and need not carry a box in every `Part`.
    pub(super) generated_texts: Vec<(u32, BoxId)>,
    pub(super) raw: Vec<Raw>,
    /// The ruby columns of the pass, by ascending start.
    rubies: Vec<RubyMark>,
    visit_stack: Vec<Visit>,
    dom_stack: Vec<DomVisit>,
    dom_child_buf: Vec<NodeId>,
    child_buf: Vec<BoxId>,
    pub(super) items: Vec<Item>,
    /// The atomic boxes of the pass, by the index in `Item::Atomic`.
    pub(super) atomics_pool: Vec<Atomic>,
    /// The inline box edges of the pass, by the index in `Item::Edge`.
    pub(super) edges_pool: Vec<Edge>,
    /// Advance and flags of each item, parallel to `items` for the hot scans.
    pub(super) item_advances: Vec<f32>,
    pub(super) item_flags: Vec<u8>,
    /// Clone edge widths open at each gap between items, empty when no edge clones.
    clone_start: Vec<f32>,
    clone_end: Vec<f32>,
    /// Nearest raw item before and after each index that takes part in breaking.
    next_break_text: Vec<u32>,
    prev_break_text: Vec<u32>,
    /// Reused probe buffers for the boundary break test.
    probe: String,
    probe_breaks: Vec<BreakOpportunity>,
    /// Whether the pass has any non-zero bidi level or any inline box edge.
    has_bidi: bool,
    has_inline_edges: bool,
    has_stand_in_edge: bool,
    has_clone: bool,
    pub(super) floats: Vec<LineFloat>,
    pub(super) float_atoms: Vec<Atomic>,
    float_sizes: Vec<IntrinsicSizes>,
    pub(super) parts_pool: Vec<Part>,
    shaped: ShapedBuffer,
    bidi: Vec<BidiRun>,
    para_bidi: Vec<BidiRun>,
    bidi_tmp: Vec<BidiRun>,
    para_base: Vec<(u32, bool)>,
    bidi_open: Vec<&'static str>,
    breaks: Vec<BreakOpportunity>,
    plans: Vec<Plan>,
    lines: Vec<LineBox>,
    children: Vec<FragmentId>,
    oofs: Vec<(BoxId, OofStaticPosition, bool, Option<NodeId>)>,
    open_edges: Vec<f32>,
    oof_levels: Vec<u8>,
    oof_widths: Vec<f32>,
    oof_phys: Vec<Option<f32>>,
    oof_before: Vec<Option<u8>>,
    visuals: Vec<VisualItem>,
    /// Where the justified line at hand grows.
    gaps: Vec<justify::Gap>,
    levels: Vec<u8>,
    order: Vec<usize>,
    line_items: Vec<LineItem>,
    glyph_tmp: Vec<ShapedGlyph>,
    line_ranges: Vec<(usize, usize)>,
    edge_ranges: Vec<(usize, usize)>,
    item_extents: Vec<(f32, f32)>,
    seen_nodes: Vec<NodeId>,
    wide_spans: Vec<NodeId>,
    active_spans: Vec<ActiveSpan>,
    span_stack: Vec<ActiveSpan>,
    edge_stack: Vec<usize>,
    edge_pairs: Vec<(usize, usize)>,
    relative_owners: FxHashMap<NodeId, RelativeOwner>,
    relative_line_owners: Vec<NodeId>,
    pub(super) dom_styles: Vec<BoxStyle>,
    dom_styles_by_computed: FxHashMap<usize, StyleId>,
    dom_text_styles: Vec<(StyleId, StyleId)>,
    central_baseline: bool,
    alignment: Alignment,
    size_use: SizeUse,
    /// Words that `overflow-wrap: anywhere` may break inside, by item index, ascending.
    breakable: Vec<(u32, Clusters)>,
    pub(super) first_line: Option<FirstLineRun>,
    pub(super) first_line_break_inserted: bool,
    pub(super) first_line_styles: FxHashMap<NodeId, StyleId>,
    pub(super) first_line_computed: FxHashMap<NodeId, style::servo_arc::Arc<style::properties::ComputedValues>>,
}

impl InlineScratch {
    /// Release room that only a very large paragraph needed, so buffers grown for different
    /// paragraphs do not all stay alive until the pass ends.
    fn trim_large(&mut self) {
        fn trim<T>(v: &mut Vec<T>) {
            if v.capacity() * std::mem::size_of::<T>() > TRIM_BYTES {
                v.clear();
                v.shrink_to_fit();
            }
        }
        if self.collapsed_buf.capacity() > TRIM_BYTES {
            self.collapsed_buf.clear();
            self.collapsed_buf.shrink_to_fit();
        }
        trim(&mut self.text_pieces);
        trim(&mut self.source_offsets);
        trim(&mut self.generated_texts);
        trim(&mut self.raw);
        trim(&mut self.rubies);
        trim(&mut self.items);
        trim(&mut self.atomics_pool);
        trim(&mut self.edges_pool);
        trim(&mut self.item_advances);
        trim(&mut self.item_flags);
        trim(&mut self.clone_start);
        trim(&mut self.clone_end);
        trim(&mut self.next_break_text);
        trim(&mut self.prev_break_text);
        trim(&mut self.probe_breaks);
        trim(&mut self.floats);
        trim(&mut self.float_atoms);
        trim(&mut self.float_sizes);
        trim(&mut self.parts_pool);
        trim(&mut self.shaped.glyphs);
        trim(&mut self.shaped.runs);
        trim(&mut self.bidi);
        trim(&mut self.para_bidi);
        trim(&mut self.bidi_tmp);
        trim(&mut self.para_base);
        trim(&mut self.breaks);
        trim(&mut self.plans);
        trim(&mut self.lines);
        trim(&mut self.children);
        trim(&mut self.oofs);
        trim(&mut self.open_edges);
        trim(&mut self.oof_levels);
        trim(&mut self.oof_widths);
        trim(&mut self.oof_phys);
        trim(&mut self.oof_before);
        trim(&mut self.visuals);
        trim(&mut self.gaps);
        trim(&mut self.levels);
        trim(&mut self.order);
        trim(&mut self.line_items);
        trim(&mut self.glyph_tmp);
        trim(&mut self.line_ranges);
        trim(&mut self.edge_ranges);
        trim(&mut self.item_extents);
        trim(&mut self.seen_nodes);
        trim(&mut self.wide_spans);
        trim(&mut self.active_spans);
        trim(&mut self.span_stack);
        trim(&mut self.edge_stack);
        trim(&mut self.edge_pairs);
        trim(&mut self.relative_line_owners);
        trim(&mut self.dom_styles);
        trim(&mut self.dom_text_styles);
        trim(&mut self.breakable);
    }

    /// Store an atomic box and return its index in `Item::Atomic`.
    fn push_atomic(&mut self, atom: Atomic) -> u32 {
        let index = u32::try_from(self.atomics_pool.len()).unwrap_or(u32::MAX);
        self.atomics_pool.push(atom);
        index
    }

    /// Store an inline edge and return its index in `Item::Edge`.
    fn push_edge(&mut self, edge: Edge) -> u32 {
        let index = u32::try_from(self.edges_pool.len()).unwrap_or(u32::MAX);
        self.edges_pool.push(edge);
        index
    }

    fn push_item(&mut self, item: Item) {
        push_item_soa(&mut self.items, &mut self.item_advances, &mut self.item_flags, item, &self.parts_pool, &self.atomics_pool, &self.edges_pool);
    }

    /// Refresh the cached advance and flags of one item after it changed.
    fn refresh_item(&mut self, index: usize) {
        if index >= self.item_advances.len() || index >= self.item_flags.len() {
            self.sync_item_soa();
            return;
        }
        let Some(&item) = self.items.get(index) else { return };
        let (advance, flags) = item_soa(item, &self.parts_pool, &self.atomics_pool, &self.edges_pool);
        self.item_advances[index] = advance;
        self.item_flags[index] = flags;
    }

    /// Rebuild the clone edge widths from the items and their edges.
    fn refresh_clone_widths(&mut self) {
        let Self { items, edges_pool, clone_start, clone_end, .. } = self;
        clone_edge_widths_into(items, edges_pool, clone_start, clone_end);
    }

    /// Refresh the per-pass bidi and inline-edge flags.
    #[inline]
    fn refresh_pass_flags(&mut self, base_rtl: bool) {
        self.has_bidi = base_rtl
            || self.parts_pool.iter().any(|part| part.level != 0)
            || self.edges_pool.iter().any(|edge| edge.level != 0)
            || self.atomics_pool.iter().any(|atom| atom.level != 0);
        self.has_inline_edges = self.edges_pool.iter().any(|edge| edge.node_id.is_some());
        self.has_stand_in_edge = self.edges_pool.iter().any(|edge| edge.node_id.is_some() && edge.stand_in);
        self.has_clone = self.edges_pool.iter().any(|edge| edge.clone);
    }

    /// Rebuild the item SoA from the items and their pools.
    fn sync_item_soa(&mut self) {
        self.item_advances.clear();
        self.item_flags.clear();
        self.item_advances.reserve(self.items.len());
        self.item_flags.reserve(self.items.len());
        for index in 0..self.items.len() {
            let item = self.items[index];
            let (advance, flags) = item_soa(item, &self.parts_pool, &self.atomics_pool, &self.edges_pool);
            self.item_advances.push(advance);
            self.item_flags.push(flags);
        }
    }

    fn clear_for_pass(&mut self) {
        self.collapsed_buf.clear();
        self.generated_texts.clear();
        self.text_pieces.clear();
        self.source_offsets.clear();
        self.raw.clear();
        self.rubies.clear();
        self.visit_stack.clear();
        self.dom_stack.clear();
        self.dom_child_buf.clear();
        self.child_buf.clear();
        self.items.clear();
        self.atomics_pool.clear();
        self.edges_pool.clear();
        self.item_advances.clear();
        self.item_flags.clear();
        self.clone_start.clear();
        self.clone_end.clear();
        self.next_break_text.clear();
        self.prev_break_text.clear();
        self.probe.clear();
        self.probe_breaks.clear();
        self.has_bidi = false;
        self.has_inline_edges = false;
        self.has_stand_in_edge = false;
        self.has_clone = false;
        self.floats.clear();
        self.float_atoms.clear();
        self.float_sizes.clear();
        self.parts_pool.clear();
        self.shaped.clear();
        self.bidi.clear();
        self.para_bidi.clear();
        self.bidi_tmp.clear();
        self.para_base.clear();
        self.bidi_open.clear();
        self.breaks.clear();
        self.plans.clear();
        self.lines.clear();
        self.children.clear();
        self.oofs.clear();
        self.open_edges.clear();
        self.oof_levels.clear();
        self.oof_widths.clear();
        self.oof_phys.clear();
        self.oof_before.clear();
        self.visuals.clear();
        self.gaps.clear();
        self.levels.clear();
        self.order.clear();
        self.line_items.clear();
        self.glyph_tmp.clear();
        self.line_ranges.clear();
        self.edge_ranges.clear();
        self.item_extents.clear();
        self.seen_nodes.clear();
        self.wide_spans.clear();
        self.active_spans.clear();
        self.span_stack.clear();
        self.edge_stack.clear();
        self.edge_pairs.clear();
        self.relative_owners.clear();
        self.relative_line_owners.clear();
        self.dom_styles.clear();
        self.dom_styles_by_computed.clear();
        self.dom_text_styles.clear();
        self.alignment.clear();
        self.size_use = SizeUse::default();
        self.breakable.clear();
        self.first_line = None;
        self.first_line_break_inserted = false;
        self.first_line_styles.clear();
        self.first_line_computed.clear();
    }
    // A collapsed piece adds nothing to the buffer, so the next one starts at the same offset.
    // The later piece is then the one that has the text.
    fn text_piece(&self, node: Option<NodeId>, start: u32) -> Option<&TextPiece> {
        self.text_pieces.iter().rev().find(|piece| piece.start == start && Some(piece.node) == node)
    }
    fn source_offset(&self, start: u32) -> u32 {
        let index = self.source_offsets.binary_search_by_key(&start, |&(start, _)| start);
        index.map_or(0, |index| self.source_offsets[index].1)
    }
    pub(super) fn add_source_offset(&mut self, start: u32, offset: u32) {
        match self.source_offsets.last_mut() {
            Some((last, sum)) if *last == start => *sum = sum.saturating_add(offset),
            _ => self.source_offsets.push((start, offset)),
        }
    }
    /// Keep counting in the text after `cut`, where the first line ends in the text at `start`.
    /// The two halves shape apart, so the second would start again from zero.
    pub(super) fn cut_source_offset(&mut self, start: u32, cut: u32) {
        let offset = self.source_offset(start).saturating_add(cut.saturating_sub(start));
        self.add_source_offset(cut, offset);
    }
    fn generated_text_box(&self, part: &Part) -> Option<BoxId> {
        if part.node_id.is_some() { return self.text_piece(part.node_id, part.text_base)?.letter_box; }
        let index = self.generated_texts.binary_search_by_key(&part.text_base, |&(start, _)| start).ok()?;
        Some(self.generated_texts[index].1)
    }
    pub(super) fn push_dom_style(&mut self, boxes: &BoxTree, style: BoxStyle) -> StyleId {
        let index = boxes.style_count() + self.dom_styles.len();
        self.dom_styles.push(style);
        StyleId(u32::try_from(index).unwrap_or(u32::MAX))
    }
}

#[inline]
pub(super) fn style_by_id<'a>(boxes: &'a BoxTree, dom_styles: &'a [BoxStyle], id: StyleId) -> &'a BoxStyle {
    let index = id.0 as usize;
    if index < boxes.style_count() {
        boxes.style_by_id(id)
    } else {
        &dom_styles[index - boxes.style_count()]
    }
}

#[derive(Clone, Copy)]
pub(super) struct Edge {
    node_id: Option<NodeId>,
    /// Whether this is an edge of a ruby.
    is_ruby: bool,
    generated_by: Option<BoxId>,
    width: f32,
    margin: f32,
    opacity: f32,
    level: u8,
    break_after: bool,
    start: bool,
    rtl: bool,
    offset_x: f32,
    offset_y: f32,
    /// Inline border on this side, between the border box and the padding box.
    border: f32,
    /// `box-decoration-break: clone`: this edge repeats on every line the box spans.
    clone: bool,
    /// Width of the opposite edge, added when the box continues past a line break.
    other_width: f32,
    /// Border-box extents around the baseline.
    ascent: f32,
    descent: f32,
    extents: BoxExtents,
    base: BaselineShift,
    cut_start: bool,
    cut_end: bool,
    /// Nothing on this box paints or moves, so it may report its children's border boxes too.
    plain: bool,
    /// Whether the element keeps a stand-in fragment when its line is not kept.
    stand_in: bool,
    /// This element's border box joins its parent's rect on this line.
    counts_up: bool,
    /// A box with a margin keeps its parent from reporting more than its own box.
    has_margin: bool,
}
impl Edge {
    #[inline]
    fn is_line_left(self) -> bool { self.start != self.rtl }
    /// Whether the line is as high as the strut of this box. In standards mode an inline box has a
    /// strut even when only its children have text, in quirks mode it needs a border or padding.
    #[inline]
    fn has_strut(self, quirks: bool) -> bool {
        if quirks { (self.width - self.margin).abs() > FIT_SLACK } else { self.start }
    }
}
#[derive(Clone, Copy)]
pub(super) struct RawText { pub(super) node_id: Option<NodeId>, pub(super) start: u32, pub(super) len: u32, pub(super) style_id: StyleId, pub(super) is_ascii: bool, pub(super) offset_x: f32, pub(super) offset_y: f32, pub(super) span_owner: Option<NodeId>, pub(super) base: BaselineShift, pub(super) first_line: Option<BoxId>, pub(super) symbol_marker: bool }
fn is_out_of_flow(item: &Item) -> bool { matches!(item, Item::Oof(..) | Item::OofBlock(..)) }
#[derive(Clone, Copy)]
pub(super) enum Raw { Text(RawText), Bidi { start: u32, len: u32, style_id: StyleId }, Edge(Edge, bool), Atomic(BoxId, Option<NodeId>, BaselineShift, u32, (f32, f32)), Ruby(BoxId, Option<NodeId>, BaselineShift, RubyMark), Oof(BoxId, bool, Option<NodeId>, (f32, f32)), OofBlock(BoxId, bool, Option<NodeId>, (f32, f32)), Float(BoxId, f32, f32), Break(StyleId, Option<NodeId>), BreakChance, FirstLineBreak(StyleId) }
#[derive(Clone, Copy)]
enum Visit { Enter(BoxId, f32, f32, BaselineShift), Exit(Edge, &'static str, StyleId) }
#[derive(Clone, Copy)]
enum DomVisit { Enter(NodeId, StyleId, f32, f32, BaselineShift), Exit(Edge, &'static str, StyleId) }
#[derive(Clone, Copy)]
struct Tab {
    space: f32,
    size: f32,
    length: bool,
    /// Width at the position in the text where the tab was last looked at.
    seen: f32,
    /// Whether the tab keeps that width. One behind a ruby column whose annotation reaches over
    /// it ends where it would without that.
    fixed: bool,
}
#[derive(Clone, Copy)]
pub(super) struct Part {
    pub(super) run: ShapedRun,
    node_id: Option<NodeId>,
    level: u8,
    tab: Option<Tab>,
    trailing_start: u16,
    trailing_len: u16,
    trailing_width: f32,
    line_height: f32,
    ascent: f32,
    descent: f32,
    base: BaselineShift,
    offset_x: f32,
    offset_y: f32,
    pub(super) soft_hyphen: bool,
    pub(super) text_base: u32,
    span_owner: Option<NodeId>,
    pub(super) bidi_only: bool,
    hidden: bool,
    first_line: Option<BoxId>,
    /// Whether this part's style allows trimming fullwidth punctuation.
    spacing_trim: bool,
    trim_leading: f32,
    trim_trailing: f32,
}
impl Part {
    /// Whether the run holds nothing but a tab or spaces.
    fn is_blank(&self) -> bool {
        self.tab.is_some() || (self.trailing_len > 0 && u32::from(self.trailing_len) == self.run.glyph_len)
    }
}
#[derive(Clone, Copy)]
pub(super) struct TextAtom { part_start: u32, part_len: u16, trailing_width: f32, trailing_space: f32, kept_space: f32, starts_space: bool, visible: bool, break_after: bool, is_cut: bool, mandatory: bool, forced_break: bool, conditional_hyphen: bool, clear: ClearSide, break_metrics: (f32, f32), newline: Option<(NodeId, u32)> }
#[derive(Clone, Copy)]
/// `saved` is how much narrower the box gets when it is measured at its least size. `over_end` is
/// how far the annotation of a ruby column reaches over what follows. `grows` tells whether the
/// base of a ruby column takes part when its line is justified.
pub(super) struct Atomic { saved: f32, fragment: Option<FragmentId>, size: PhysicalSize, padding: PhysicalEdges, border: PhysicalEdges, margin: PhysicalEdges, inline: f32, block: f32, margin_start: f32, margin_end: f32, margin_before: f32, margin_after: f32, baseline: f32, level: u8, pub(super) bidi_offset: u32, break_after: bool, valign: VerticalAlign, line_height: f32, offset_x: f32, offset_y: f32, span_owner: Option<NodeId>, parent: ParentMetrics, base: BaselineShift, ruby: Option<crate::fragment::RubyExtents>, over_end: f32, grows: bool }
#[derive(Clone, Copy)]
pub(super) enum Item { Text(TextAtom), Edge(u32), Pending(BoxId, Option<NodeId>, BaselineShift, u32, (f32, f32)), Atomic(u32), Oof(BoxId, bool, Option<NodeId>, (f32, f32)), OofBlock(BoxId, bool, Option<NodeId>, (f32, f32)), PendingFloat(BoxId, f32, f32), Float(u32) }
/// `Item::Atomic` holds an index into `InlineScratch::atomics_pool`, `Item::Edge` one into
/// `InlineScratch::edges_pool`.
const _: () = assert!(std::mem::size_of::<Item>() <= 56);

impl Part {
    #[inline]
    fn width(&self, x: f32) -> f32 {
        self.tab.as_ref().map_or(self.run.advance, |tab| {
            if tab.fixed { return tab.seen; }
            let origin = crate::fc::ruby::current_tab_origin();
            let x = x + origin;
            (next_tab_stop_robust(x, tab.space, tab.size, tab.length) - x).max(0.0)
        })
    }
}
fn next_tab_stop_robust(x: f32, space: f32, size: f32, length: bool) -> f32 {
    if !x.is_finite() { return x; }
    let advance = if length { size } else { size * space };
    if !advance.is_finite() || advance <= 0.0 { return x; }
    let rem = x.rem_euclid(advance);
    let mut distance = if rem == 0.0 { advance } else { advance - rem };
    if space.is_finite() && distance < space * 0.5 { distance += advance; }
    let stop = x + distance;
    if stop.is_finite() && stop > x { stop } else { x }
}
// CSS treats an atomic inline as one neutral character of its paragraph. Any neutral that is not
// a bracket resolves as U+FFFC does, and an ASCII one keeps LTR text on the bidi fast path.
const ATOMIC_PLACEHOLDER: char = '*';
/// Where a ruby column stands in the collapsed text. The first and last characters of its base
/// stand in for it there, for line breaking and bidi.
#[derive(Clone, Copy)]
pub(super) struct RubyMark { start: u32, len: u32, keeps_space: bool, content: BaseContent, has_annotation: bool, ends_line: bool }
pub(super) fn is_bidi_control_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}
fn bidi_part(
    source_start: u32,
    source_end: u32,
    level: u8,
    is_vertical: bool,
    text_base: u32,
    offset_x: f32,
    offset_y: f32,
) -> Part {
    Part {
        run: ShapedRun {
            font_id: 0,
            font_size_px: 0.0,
            glyph_start: 0,
            glyph_len: 0,
            source_start,
            source_end,
            advance: 0.0,
            is_rtl: level & 1 == 1,
            is_vertical,
        },
        node_id: None,
        level,
        tab: None,
        trailing_start: u16::MAX,
        trailing_len: 0,
        trailing_width: 0.0,
        line_height: 0.0,
        ascent: 0.0,
        descent: 0.0,
        base: BaselineShift::default(),
        offset_x,
        offset_y,
        soft_hyphen: false,
        text_base,
        span_owner: None,
        bidi_only: true,
        hidden: false,
        first_line: None,
        spacing_trim: false,
        trim_leading: 0.0,
        trim_trailing: 0.0,
    }
}
impl TextAtom {
    #[inline]
    pub(super) fn parts<'a>(&self, pool: &'a [Part]) -> &'a [Part] {
        let s = self.part_start as usize;
        &pool[s..s + self.part_len as usize]
    }
    #[inline]
    fn width(&self, x: f32, pool: &[Part]) -> f32 {
        if self.conditional_hyphen { return 0.0; }
        let mut cursor = x;
        for part in self.parts(pool) { cursor += part.width(cursor); }
        cursor - x
    }
    #[inline]
    fn hyphen_width(&self, x: f32, pool: &[Part]) -> f32 {
        if !self.conditional_hyphen { return 0.0; }
        let mut cursor = x;
        for part in self.parts(pool) { cursor += part.width(cursor); }
        cursor - x
    }
}
impl Item {
    #[inline]
    fn width(&self, x: f32, pool: &[Part], atomics: &[Atomic], edges: &[Edge]) -> f32 {
        match self {
            Self::Text(text) => text.width(x, pool),
            Self::Edge(index) => edges.get(*index as usize).map_or(0.0, |edge| edge.width),
            Self::Atomic(index) => atomics.get(*index as usize).map_or(0.0, |atomic| atomic.inline + atomic.margin_start + atomic.margin_end),
            Self::Pending(..) | Self::Oof(..) | Self::OofBlock(..) | Self::PendingFloat(..) | Self::Float(_) => 0.0,
        }
    }
    #[inline]
    fn hyphen_width(&self, x: f32, pool: &[Part]) -> f32 {
        if let Self::Text(text) = self { text.hyphen_width(x, pool) } else { 0.0 }
    }
    #[inline]
    fn is_conditional_hyphen(&self) -> bool {
        matches!(self, Self::Text(TextAtom { conditional_hyphen: true, .. }))
    }
    #[inline]
    fn trailing(&self) -> f32 { if let Self::Text(text) = self { text.trailing_width } else { 0.0 } }
    /// The space at the end of the item that `white-space` keeps: a line can break before it, but
    /// the widest line includes it.
    #[inline]
    fn kept_space(&self) -> f32 { if let Self::Text(text) = self { text.kept_space } else { 0.0 } }
    /// The space at the end of a line that ends with this item. Kept spaces of one element go on in
    /// the next one, while collapsed ones never meet.
    #[inline]
    fn tail_after(&self, width: f32, tail: f32) -> f32 {
        let goes_on = width > 0.0 && self.kept_space() >= width;
        self.trailing() + if goes_on { tail } else { 0.0 }
    }
    /// A line break without text of its own leaves the space before it at the end of the line.
    #[inline]
    fn keeps_trailing(&self, width: f32) -> bool { width == 0.0 && self.mandatory() }
    #[inline]
    fn visible(&self, edges: &[Edge]) -> bool {
        match self { Self::Text(text) => text.visible, Self::Edge(index) => edges.get(*index as usize).is_some_and(|edge| edge.width != 0.0), Self::Atomic(_) | Self::Pending(..) => true, Self::Oof(..) | Self::OofBlock(..) | Self::PendingFloat(..) | Self::Float(_) => false }
    }
    #[inline]
    fn break_after(&self, wrap: bool, atomics: &[Atomic], edges: &[Edge]) -> bool {
        match self { Self::Text(text) => text.break_after, Self::Edge(index) => edges.get(*index as usize).is_some_and(|edge| edge.break_after), Self::Atomic(index) => atomics.get(*index as usize).is_some_and(|atom| atom.break_after), Self::Pending(..) => wrap, Self::Oof(..) | Self::OofBlock(..) | Self::PendingFloat(..) | Self::Float(_) => false }
    }
    #[inline]
    fn mandatory(&self) -> bool { matches!(self, Self::Text(TextAtom { mandatory: true, .. })) }
    #[inline]
    fn is_forced_break(&self) -> bool { matches!(self, Self::Text(TextAtom { forced_break: true, .. })) }
    #[inline]
    fn is_bidi_marker(&self, pool: &[Part]) -> bool {
        matches!(self, Self::Text(text) if text.part_len > 0 && text.parts(pool).iter().all(|part| part.bidi_only))
    }

    /// The break after this item cuts a word that is wider than the line.
    fn is_cut(&self) -> bool { matches!(self, Self::Text(text) if text.is_cut) }

    /// A `<wbr>`: no glyphs and no width, only a chance to break.
    #[inline]
    fn is_break_chance(&self) -> bool {
        matches!(self, Self::Text(text) if text.part_len == 0 && text.break_after && !text.mandatory && !text.conditional_hyphen)
    }
    /// Width of the spaces at the end of this item, hanging or not.
    #[inline]
    fn trailing_space(&self) -> f32 { if let Self::Text(text) = self { text.trailing_space } else { 0.0 } }
    /// Whether this item's text starts with a space.
    #[inline]
    fn starts_space(&self) -> bool { matches!(self, Self::Text(text) if text.starts_space) }
}
const ITEM_EDGE: u8 = 1 << 0;
const ITEM_BIDI: u8 = 1 << 3;
const ITEM_BREAK_CHANCE: u8 = 1 << 4;
const ITEM_TEXT1: u8 = 1 << 5;
const ITEM_DIRECT: u8 = 1 << 6;
const ITEM_VISIBLE: u8 = 1 << 7;
/// The cached advance and flags of one item for the width and line scans.
#[inline]
fn item_soa(item: Item, parts: &[Part], atomics: &[Atomic], edges: &[Edge]) -> (f32, u8) {
    match item {
        Item::Text(text) => {
            let mut flags = if text.visible { ITEM_VISIBLE } else { 0 };
            let start = text.part_start as usize;
            let slice = parts.get(start..start.saturating_add(text.part_len as usize)).unwrap_or(&[]);
            if slice.len() == 1 {
                let part = &slice[0];
                if part.bidi_only { flags |= ITEM_BIDI; }
                if !text.conditional_hyphen && part.tab.is_none() {
                    return (part.run.advance, flags | ITEM_TEXT1);
                }
            } else if !slice.is_empty() && slice.iter().all(|part| part.bidi_only) {
                flags |= ITEM_BIDI;
            }
            if text.conditional_hyphen {
                return (0.0, flags | ITEM_DIRECT);
            }
            if text.part_len == 0 && text.break_after && !text.mandatory {
                flags |= ITEM_BREAK_CHANCE;
            }
            (0.0, flags)
        }
        Item::Edge(index) => {
            let edge = edges.get(index as usize);
            let visible = edge.is_some_and(|edge| edge.width != 0.0);
            let flags = ITEM_EDGE | ITEM_DIRECT | if visible { ITEM_VISIBLE } else { 0 };
            (edge.map_or(0.0, |edge| edge.width), flags)
        }
        Item::Atomic(index) => {
            let width = atomics.get(index as usize).map_or(0.0, |atom| atom.inline + atom.margin_start + atom.margin_end);
            (width, ITEM_DIRECT | ITEM_VISIBLE)
        }
        Item::Pending(..) => (0.0, ITEM_DIRECT | ITEM_VISIBLE),
        Item::Oof(..) | Item::OofBlock(..) | Item::PendingFloat(..) | Item::Float(_) => (0.0, ITEM_DIRECT),
    }
}
fn push_item_soa(items: &mut Vec<Item>, advances: &mut Vec<f32>, flags: &mut Vec<u8>, item: Item, parts: &[Part], atomics: &[Atomic], edges: &[Edge]) {
    let (advance, flag) = item_soa(item, parts, atomics, edges);
    items.push(item);
    advances.push(advance);
    flags.push(flag);
}
/// Push text items for `start..end` parts, splitting past `u16::MAX` so no part is lost.
fn push_text_split(items: &mut Vec<Item>, advances: &mut Vec<f32>, flags: &mut Vec<u8>, parts: &[Part], template: TextAtom, start: u32, end: u32) {
    let (mut at, mut first) = (start as usize, true);
    loop {
        let remaining = (end as usize).saturating_sub(at);
        let take = remaining.min(u16::MAX as usize);
        let last = take == remaining;
        let mut atom = template;
        atom.part_start = u32::try_from(at).unwrap_or(u32::MAX);
        atom.part_len = u16::try_from(take).unwrap_or(u16::MAX);
        if !first { atom.starts_space = false; }
        if !last {
            atom.trailing_width = 0.0;
            atom.trailing_space = 0.0;
            atom.kept_space = 0.0;
            atom.break_after = false;
            atom.mandatory = false;
            atom.forced_break = false;
            atom.clear = ClearSide::None;
            atom.break_metrics = (0.0, 0.0);
            atom.newline = None;
        }
        push_item_soa(items, advances, flags, Item::Text(atom), parts, &[], &[]);
        if last { break; }
        at += take;
        first = false;
    }
}
/// Width of an item, from the cached SoA when its advance does not depend on the cursor.
#[inline]
#[allow(clippy::too_many_arguments)]
fn item_width_soa(item: &Item, x: f32, pool: &[Part], atomics: &[Atomic], edges: &[Edge], index: usize, advances: &[f32], flags: &[u8]) -> f32 {
    let Some(&flag) = flags.get(index) else { return item.width(x, pool, atomics, edges) };
    let advance = advances.get(index).copied().unwrap_or(0.0);
    if flag & ITEM_DIRECT != 0 {
        advance
    } else if flag & ITEM_TEXT1 != 0 {
        (x + advance) - x
    } else if let Item::Text(text) = item {
        let mut cursor = x;
        for part in text.parts(pool) { cursor += if part.tab.is_some() { part.width(cursor) } else { part.run.advance }; }
        cursor - x
    } else {
        item.width(x, pool, atomics, edges)
    }
}
#[derive(Clone, Copy)]
struct Edges { padding: PhysicalEdges, border: PhysicalEdges, margin: PhysicalEdges, logical: LogicalEdges, border_logical: LogicalEdges, margin_logical: LogicalEdges }
#[derive(Clone, Copy)]
pub(crate) struct Plan { start: usize, end: usize, block: f32, height: f32, ascent: f32, descent: f32, band: (f32, f32), indent: f32, used: f32, trailing: f32, tail_first_end: f32, start_pad: f32, visible: bool, wrapped: bool, truncated: bool, hidden: bool, tail_split: bool, base_rtl: bool, bottom_gap: f32, own_extents: (f32, f32) }
#[derive(Clone, Copy)]
enum Visual { Text(usize, usize), Edge(usize), Atomic(usize) }
#[derive(Clone, Copy)]
struct VisualItem { level: u8, width: f32, extra: f32, trim_trailing: bool, item: Visual }
/// The font, weight bits and bidi level a piece shapes with. Text shapes across a boundary only
/// where both sides agree on all three.
type JoinFace = (Option<FontId>, u32, u8);
/// The last grapheme of the previous text item, as a `collapsed_buf` range. It exists only when
/// that item found the grapheme to interact with the first one of this item.
#[derive(Clone, Copy)]
struct JoinSpan { start: usize, len: usize, face: JoinFace }
/// What a text item may shape across to. Its last piece decides about `next` for both sides,
/// since only that piece knows its font, and leaves the next item's `before` in `carry`.
struct Joins<'a> {
    flow: &'a str,
    levels: &'a [BidiRun],
    before: Option<JoinSpan>,
    next: Option<(RawText, &'a BoxStyle, Option<&'a str>)>,
    carry: Cell<Option<JoinSpan>>,
}
struct ShapeInput<'a, 'm> {
    source: &'a str,
    node_id: Option<NodeId>,
    style: &'a BoxStyle,
    features: &'a wave_text::shape::ShapeFeatures,
    font_key: u64,
    level: u8,
    trim: usize,
    fonts: &'m wave_text::fonts::FontRegistry,
    font_choices: &'a mut FontChoices,
    font_generation: u32,
    is_vertical: bool,
    metrics_memo: &'a mut FontMetricsMemo,
    font_data_memo: &'a mut FontDataMemo<'m>,
    shaper: &'a mut wave_text::shape::Shaper,
    out: &'a mut ShapedBuffer,
    parts_pool: &'a mut Vec<Part>,
    trailing: &'a mut f32,
    advance_only: bool,
    text_base: u32,
    offset_x: f32,
    offset_y: f32,
    span_owner: Option<NodeId>,
    language: Option<&'a str>,
    base: BaselineShift,
    joins: Option<&'a Joins<'a>>,
    continues_word: bool,
    first_line: Option<BoxId>,
}
#[derive(Clone, Copy)]
struct PlanInput<'a> {
    items: &'a [Item],
    parts_pool: &'a [Part],
    atomics: &'a [Atomic],
    edges: &'a [Edge],
    advances: &'a [f32],
    flags: &'a [u8],
    clone_start: &'a [f32],
    clone_end: &'a [f32],
    fonts: &'a wave_text::fonts::FontRegistry,
    style: &'a BoxStyle,
    inline: f32,
    block_origin: f32,
    exclusion_inline_origin: f32,
    indent: f32,
    strut_height: f32,
    first_line_style: Option<&'a BoxStyle>,
    wrap: bool,
    quirks: bool,
    para_base: &'a [(u32, bool)],
    annotation_space: f32,
    track_ruby: bool,
    /// Whether a line is as tall as its annotations, so that a column break never cuts them.
    holds_annotations: bool,
    /// Items at which the lines have to end, by line, or none to fill each line.
    line_ends: &'a [usize],
    trim_start: bool,
}
struct LineRenderInput<'a> {
    plan: Plan,
    style: &'a BoxStyle,
    edges: Edges,
    container: PhysicalSize,
    height: f32,
    quirks: bool,
    retain_lines: bool,
    offset: (f32, f32),
}

/// The indent of the first line in a box. Only the first line of a block has it, so text that comes
/// after another block in there has none.
fn first_line_indent(boxes: &BoxTree, id: BoxId, style: &BoxStyle, basis: Option<f32>) -> f32 {
    let indent = style.text_indent().resolve_or_zero(basis);
    let is_ruby = matches!(
        style.display,
        DisplayMode::RubyBase | DisplayMode::RubyBaseContainer | DisplayMode::RubyText | DisplayMode::RubyTextContainer
    );
    if is_ruby || indent == 0.0 {
        return 0.0;
    }
    let anonymous = boxes.get(id).filter(|node| node.kind == BoxKind::AnonymousBlock);
    let Some(parent) = anonymous.and_then(|node| node.parent) else { return indent };
    let mut before = boxes.children(parent).take_while(|&sibling| sibling != id);
    let is_block = |sibling: BoxId| {
        let style = boxes.style(sibling);
        style.is_some_and(|style| {
            style.float == FloatSide::None && !matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        })
    };
    if before.any(is_block) { 0.0 } else { indent }
}

/// Measure an inline formatting context's min-content and max-content sizes.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn measure_inline(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
    measure_beside_floats(ctx, box_id, space, 0.0).0
}

fn style_reads_room(style: &BoxStyle) -> bool {
    let room = |value: LengthPctAuto| {
        value.has_percentage()
            || matches!(value, LengthPctAuto::Stretch | LengthPctAuto::CalcSize { .. })
    };
    style.writing_mode.is_vertical()
        || matches!(
            style.display,
            DisplayMode::RubyBase
                | DisplayMode::RubyBaseContainer
                | DisplayMode::RubyText
                | DisplayMode::RubyTextContainer
        )
        || !matches!(style.text_indent(), LengthPct::Px(_))
        || style.padding().iter().any(|value| !matches!(value, LengthPct::Px(_)))
        || style.margin.iter().any(|value| value.has_percentage())
        || room(style.width)
        || room(style.min_width())
        || room(style.max_width())
        || room(style.height)
        || room(style.min_height())
        || room(style.max_height())
}

fn atomic_reads_room(ctx: &LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace) -> bool {
    let boxes = ctx.boxes;
    let Some(node) = boxes.get(id) else { return true };
    let style = boxes.style_by_id(node.style_id);
    matches!(node.kind, BoxKind::Ruby)
        || style_reads_room(style)
        || style.position == PositionKind::Relative
        || (space.quirks_mode && crate::fc::given_height::follows_container(style))
}

/// Whether any box below `id` that the item loop does not visit can read the room.
fn subtree_reads_room(boxes: &BoxTree, id: BoxId) -> bool {
    let mut stack: SmallVec<[BoxId; 16]> = boxes.children(id).collect();
    while let Some(child) = stack.pop() {
        let Some(node) = boxes.get(child) else { continue };
        let style = boxes.style_by_id(node.style_id);
        let inline_level = matches!(node.kind, BoxKind::Inline | BoxKind::Text);
        let reads = if inline_level {
            style.writing_mode.is_vertical()
                || matches!(
                    style.display,
                    DisplayMode::RubyBase
                        | DisplayMode::RubyBaseContainer
                        | DisplayMode::RubyText
                        | DisplayMode::RubyTextContainer
                )
                || style.position == PositionKind::Relative
                || style.padding().iter().any(|value| !matches!(value, LengthPct::Px(_)))
                || style.margin.iter().any(|value| value.has_percentage())
        } else {
            matches!(node.kind, BoxKind::Ruby) || style_reads_room(style)
        };
        if reads {
            return true;
        }
        stack.extend(boxes.children(child));
    }
    false
}

/// Measure inline content on the lines of floats that are `float_run` wide. Also returns how wide
/// the floats are that boxes after it share a line with.
pub fn measure_beside_floats(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace, float_run: f32) -> (IntrinsicSizes, f32) {
    let boxes = ctx.boxes;
    let Some(style) = boxes.style(box_id) else { return (IntrinsicSizes::default(), 0.0) };
    let mut reads_room = style_reads_room(style)
        || ctx.first_line_sources.contains_key(&box_id)
        || (space.quirks_mode && crate::fc::given_height::follows_container(style))
        || subtree_reads_room(boxes, box_id);
    let root_node = boxes.get(box_id).and_then(|b| b.node_id);
    let root_plaintext = matches!(computed_unicode_bidi(ctx.doc, root_node), UnicodeBidi::Plaintext);
    let (mode, direction) = (style.writing_mode, style.direction);
    let indent = first_line_indent(boxes, box_id, style, space.pct_inline);
    let allow_wrap = style.white_space.allows_wrap();
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    // Percentages inside refer to the size that is being measured here.
    let inner_basis = 0.0;
    let mut root_edges = edges(style, basis, mode, direction);
    if let (Some(border), Some(BoxKind::TableCell)) = (space.border_override, boxes.get(box_id).map(|n| n.kind)) {
        root_edges.border = phys(border);
        recompute_logical(&mut root_edges, mode, direction);
    }
    let (pb_inline, pb_block) = extents(root_edges.logical);
    let sizing = style.box_sizing;
    let (inline_value, min_inline_value, max_inline_value) = if mode.is_vertical() {
        (style.height, style.min_height(), style.max_height())
    } else {
        (style.width, style.min_width(), style.max_width())
    };
    let mut s = ctx.inline_scratch.take().unwrap_or_else(new_inline_scratch);
    s.clear_for_pass();
    s.central_baseline = style.uses_central_baseline();
    let first_line = ctx.first_line_sources.get(&box_id).cloned();
    if first_line.is_none() {
        let key = ContentKey { mode: space.writing_mode, quirks: space.quirks_mode, plaintext: root_plaintext, base_rtl: direction == Direction::Rtl, central_baseline: s.central_baseline, ruby_keeps_space: space.ruby_keeps_space, ruby_ends_line: space.ruby_ends_line, basis: inner_basis, relative_block: None, available: None };
        prepare(ctx, box_id, space, key, &mut s);
    }
    let mut atomic_space = space.clone();
    atomic_space.ignore_preferred_inline = false;
    let mut root_style_id = None;
    if let Some(node) = boxes.get(box_id) {
        root_style_id = Some(node.style_id);
        atomic_space.pct_block = crate::fc::block::intrinsic_block_basis(node.kind, style, space, pb_block, mode);
        atomic_space.definite_block = false;
    }
    let (mut result, float_run) = match (first_line, root_style_id) {
        (Some(source), Some(root_style_id)) => {
            // As in Chrome, all of the text has the first-line style here, also after a break.
            let pseudo_style = s.push_dom_style(ctx.boxes, extract_box_style(&source.style));
            s.first_line = Some(FirstLineRun::new(source.origin, source.target, source.style.clone(), pseudo_style, source.pseudo_box, root_style_id));
            collect(ctx, box_id, &atomic_space, None, &mut s);
            shape_items(ctx, &mut s, false, Some(f32::INFINITY), root_plaintext, direction == Direction::Rtl);
            measure_items_pass(ctx, &mut s, style, space, &atomic_space, mode, indent, allow_wrap, float_run, &mut reads_room)
        }
        _ => measure_items_pass(ctx, &mut s, style, space, &atomic_space, mode, indent, allow_wrap, float_run, &mut reads_room),
    };
    result.min_content = ceil_to_layout_unit(result.min_content);
    result.max_content = ceil_to_layout_unit(result.max_content);
    if style.has_inline_size_containment() {
        let intrinsic = style.contain_intrinsic_inline(mode);
        result.min_content = intrinsic;
        result.max_content = intrinsic;
    }
    // A percentage of the size that is being measured counts as `auto`.
    let bound = |value: LengthPctAuto| if value.has_percentage() { None } else { bound_inline_height(value, space.pct_inline, pb_inline, sizing) };
    let auto_limit = |value: LengthPctAuto, auto_content: f32| {
        if value.is_auto_basis_calc() {
            Some(value.calc_size_auto(auto_content, pb_inline, sizing, space.pct_inline))
        } else {
            bound(value)
        }
    };
    let min_w = auto_limit(min_inline_value, 0.0).unwrap_or(0.0).max(0.0);
    let max_w = auto_limit(max_inline_value, f32::INFINITY).unwrap_or(f32::INFINITY).max(min_w);
    let to_content = |value: f32| match sizing { BoxSizing::BorderBox => (value.max(0.0) - pb_inline).max(0.0), BoxSizing::ContentBox => value.max(0.0) };
    let calc_bounds = (!space.ignore_preferred_inline && matches!(inline_value, LengthPctAuto::CalcSize { .. })).then(|| {
        let max_content = result.max_content.max(result.min_content);
        if inline_value.is_auto_basis_calc() {
            return Some((
                inline_value.calc_size_auto(result.min_content, pb_inline, sizing, space.pct_inline),
                inline_value.calc_size_auto(max_content, pb_inline, sizing, space.pct_inline),
            ));
        }
        let lo = inline_value.calc_size_basis(result.min_content, result.min_content, result.min_content, space.pct_inline)?;
        let hi = inline_value.calc_size_basis(result.min_content, max_content, max_content, space.pct_inline)?;
        Some((to_content(lo), to_content(hi)))
    }).flatten();
    let preferred = (!space.ignore_preferred_inline).then(|| bound(inline_value)).flatten();
    let (mut min, mut max) = match calc_bounds {
        Some((lo, hi)) => (lo, hi),
        None => match preferred {
            Some(width) => (width, width),
            None => (result.min_content, result.max_content.max(result.min_content)),
        },
    };
    min = min.max(min_w).min(max_w).max(0.0);
    max = max.max(min).max(min_w).min(max_w).max(min);
    result.min_content = min;
    result.max_content = max;
    if reads_room {
        ctx.reads_room = true;
    }
    s.trim_large();
    ctx.inline_scratch = Some(s);
    (result, float_run)
}
/// Convert the pending items of one measuring pass into atomics and measure its content.
#[inline(never)]
fn measure_items_pass(ctx: &mut LayoutCtx<'_>, s: &mut InlineScratch, style: &BoxStyle, space: &ConstraintSpace, atomic_space: &ConstraintSpace, mode: WritingMode, indent: f32, allow_wrap: bool, float_run: f32, reads_room: &mut bool) -> (IntrinsicSizes, f32) {
    *reads_room |= s.size_use.basis || s.size_use.split;
    *reads_room |= s.dom_styles.iter().any(style_reads_room);
    let (mut advance, mut seen) = (0.0f32, 0usize);
    for idx in 0..s.items.len() {
        let (id, owner, base, bidi_offset) = match s.items[idx] {
            Item::Pending(id, owner, base, bidi_offset, ..) => {
                *reads_room |= atomic_reads_room(ctx, id, space);
                (id, owner, base, bidi_offset)
            }
            Item::PendingFloat(id, ..) => {
                *reads_room |= atomic_reads_room(ctx, id, space);
                let sizes = if matches!(
                    style.display,
                    DisplayMode::RubyBase
                        | DisplayMode::RubyBaseContainer
                        | DisplayMode::RubyText
                        | DisplayMode::RubyTextContainer
                ) {
                    IntrinsicSizes::default()
                } else {
                    float_contribution(ctx, id, atomic_space, mode)
                };
                s.float_sizes.push(sizes);
                s.items[idx] = Item::Float(u32::try_from(s.float_sizes.len() - 1).unwrap_or(u32::MAX));
                s.refresh_item(idx);
                continue;
            }
            _ => continue,
        };
        advance = see_tabs(s, seen..idx, advance);
        seen = idx;
        let ruby = ruby_column_space(ctx, s, id, bidi_offset, advance, atomic_space);
        let measure_space = ruby.as_deref().unwrap_or(atomic_space);
        let mut atom = Atomic { span_owner: owner, base, ..atomic_dimensions(ctx, id, measure_space, mode, true) };
        if ruby.is_some() {
            let (start, end) = ruby_overhang(ctx, s, idx, id, measure_space, advance + atom.inline);
            atom.over_end = end;
            atom.inline = (atom.inline - start - end).max(0.0);
        }
        let at = s.push_atomic(atom);
        s.items[idx] = Item::Atomic(at);
        s.refresh_item(idx);
    }
    measure_items(&s.items, &s.parts_pool, &s.atomics_pool, &s.edges_pool, &s.item_advances, &s.item_flags, &s.clone_start, &s.clone_end, &s.float_sizes, &s.breakable, indent, allow_wrap, float_run)
}
/// Quirks mode: an auto block size on body or html fills the containing block.
fn quirks_fill_block(
    ctx: &LayoutCtx<'_>,
    node_id: Option<NodeId>,
    style: &BoxStyle,
    space: &ConstraintSpace,
    vertical: bool,
    edges: &Edges,
    pb_block: f32,
    definite_block: Option<f32>,
) -> Option<f32> {
    if !space.quirks_mode || space.used_block.is_some() || definite_block.is_some() {
        return None;
    }
    let block_style = if vertical { style.width } else { style.height };
    if !block_style.is_auto_sizing() {
        return None;
    }
    let doc = ctx.doc?;
    let elem_named = |name: &str| {
        node_id
            .and_then(|id| doc.element(id))
            .is_some_and(|el| &**doc.tag_name(el) == name)
    };
    let is_html = elem_named("html");
    let body_fill = elem_named("body")
        && style.float == FloatSide::None
        && matches!(style.display, DisplayMode::Block | DisplayMode::FlowRoot)
        && matches!(style.position, PositionKind::Static | PositionKind::Relative);
    if !is_html && !body_fill {
        return None;
    }
    let basis = space.available.block;
    Some((basis - edges.margin_logical.block_start - edges.margin_logical.block_end - pb_block).max(0.0))
}

#[cold]
#[inline(never)]
fn prepare_first_line(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    root_style_id: StyleId,
    style: &BoxStyle,
    child_space: &ConstraintSpace,
    source: &super::first_line::FirstLineSource,
    s: &mut InlineScratch,
    inline: f32,
    mode: WritingMode,
    direction: Direction,
    root_plaintext: bool,
    relative_block: Option<f32>,
    strut_quirks: bool,
) {
    let pseudo_style = s.push_dom_style(ctx.boxes, extract_box_style(&source.style));
    let base_line = FirstLineRun::new(
        source.origin,
        source.target,
        source.style.clone(),
        pseudo_style,
        source.pseudo_box,
        root_style_id,
    );
    s.first_line = Some(base_line.measuring(inline));
    collect(ctx, box_id, child_space, relative_block, s);
    shape_items(ctx, s, false, Some(inline), root_plaintext, direction == Direction::Rtl);
    for idx in 0..s.items.len() {
        match s.items[idx] {
            Item::Pending(id, owner, base, bidi_offset, (offset_x, offset_y)) => {
                let mut atom = Atomic {
                    span_owner: owner,
                    base,
                    bidi_offset,
                    level: bidi_level_at(&s.para_bidi, bidi_offset),
                    ..atomic_dimensions(ctx, id, child_space, mode, false)
                };
                atom.offset_x += offset_x;
                atom.offset_y += offset_y;
                let at = s.push_atomic(atom);
                s.items[idx] = Item::Atomic(at);
                s.refresh_item(idx);
            }
            Item::PendingFloat(id, offset_x, offset_y) => {
                let mut atom = atomic_dimensions(ctx, id, child_space, mode, false);
                atom.offset_x += offset_x;
                atom.offset_y += offset_y;
                let float_style = ctx.boxes.style(id).unwrap_or(style);
                let size = LogicalSize { inline: atom.inline, block: atom.block };
                let margin = LogicalEdges {
                    inline_start: atom.margin_start,
                    inline_end: atom.margin_end,
                    block_start: atom.margin_before,
                    block_end: atom.margin_after,
                };
                s.items[idx] = Item::Float(u32::try_from(s.floats.len()).unwrap_or(u32::MAX));
                s.floats.push(LineFloat::new(size, margin, float_style, direction));
                s.float_atoms.push(atom);
                s.refresh_item(idx);
            }
            _ => {}
        }
    }
    let indent = first_line_indent(ctx.boxes, box_id, style, Some(inline));
    let strut_height = strut_line_height(style, &ctx.text.fonts);
    let mut measuring_exclusions = ExclusionSpace::new();
    make_plans(
        PlanInput {
            items: &s.items,
            parts_pool: &s.parts_pool,
            atomics: &s.atomics_pool,
            edges: &s.edges_pool,
            advances: &s.item_advances,
            flags: &s.item_flags,
            clone_start: &s.clone_start,
            clone_end: &s.clone_end,
            fonts: &ctx.text.fonts,
            style,
            inline,
            block_origin: 0.0,
            exclusion_inline_origin: 0.0,
            indent,
            strut_height,
            first_line_style: None,
            wrap: style.white_space.allows_wrap(),
            quirks: strut_quirks,
            para_base: &s.para_base,
            annotation_space: 0.0,
            track_ruby: false,
            holds_annotations: false,
            line_ends: &[],
            trim_start: false,
        },
        &mut s.alignment,
        &mut s.floats,
        &mut measuring_exclusions,
        &mut s.plans,
    );
    let cutoff = s
        .plans
        .iter()
        .find(|plan| plan.visible && !plan.hidden)
        .map_or(0, |plan| first_line_cutoff(s, plan.start, plan.end));
    let cutoff = if cutoff == 0 {
        0
    } else if cutoff < s.collapsed_buf.len() as u32 {
        cutoff
    } else {
        u32::MAX
    };
    s.clear_for_pass();
    s.first_line_break_inserted = cutoff == 0;
    let pseudo_style = s.push_dom_style(ctx.boxes, extract_box_style(&source.style));
    s.first_line = Some(FirstLineRun {
        pseudo_style,
        cutoff,
        ..base_line
    });
    collect(ctx, box_id, child_space, relative_block, s);
    shape_items(ctx, s, false, Some(inline), root_plaintext, direction == Direction::Rtl);
}
/// Lay out an inline formatting context into line fragments.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn layout_inline(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace, exclusions: &mut ExclusionSpace) -> FragmentId {
    let boxes = ctx.boxes;
    let Some(root) = boxes.get(box_id) else { return ctx.layout_child(box_id, space, exclusions) };
    let node_id = root.node_id;
    let root_plaintext = matches!(computed_unicode_bidi(ctx.doc, node_id), UnicodeBidi::Plaintext);
    let base_style = boxes.style_by_id(root.style_id);
    let content_sized = space.content_sized_box(box_id, base_style);
    let (base_style, space) = content_sized.as_deref().map_or((base_style, space), |own| (&own.0, &own.1));
    let limited = ctx.own_limits(box_id, base_style, space);
    let base_style = limited.as_deref().unwrap_or(base_style);
    let (mode, direction) = root_effective_mode_dir(ctx, box_id, base_style);
    let effective_style;
    let style = if mode != base_style.writing_mode || direction != base_style.direction {
        effective_style = { let mut s = base_style.clone(); s.writing_mode = mode; s.direction = direction; s };
        &effective_style
    } else {
        base_style
    };
    let is_root_box = ctx.boxes.root() == Some(box_id)
        || root.parent.is_none()
        || is_element(ctx, node_id, "html");
    let cb_direction = if is_root_box { direction } else { space.direction };
    let mut local_space;
    let space = if space.writing_mode != mode || space.direction != direction {
        local_space = reproject_space(space, mode, direction);
        if is_root_box {
            local_space.orthogonal = false;
        }
        &local_space
    } else {
        space
    };
    let vertical = mode.is_vertical();
    let establishes_bfc = establishes_inline_bfc(style);
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let available = space.fixed_inline.unwrap_or(space.available.inline).max(0.0);
    let mut raw_edges = edges(style, basis, mode, direction);
    if let (Some(border), BoxKind::TableCell) = (space.border_override, root.kind) {
        raw_edges.border = phys(border);
        recompute_logical(&mut raw_edges, mode, direction);
    }
    let (pb_inline, pb_block) = extents(raw_edges.logical);
    let inline_value = if vertical { style.height } else { style.width };
    let inline_intrinsic = inline_value.is_intrinsic_size();
    let shrink_inline = space.orthogonal
        || style.float != FloatSide::None
        || matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        || crate::fc::block::fits_content(ctx, box_id, space);
    let measured_inline = (inline_intrinsic || (shrink_inline && inline_value.is_auto_sizing()))
        .then(|| ctx.measure_for_width(box_id, space, inline_value));
    let (mut inline, mut margin_a, mut margin_b) = if let Some(used) = space.used_inline {
        let m = style.margin.map(|v| v.resolve(Some(basis)));
        if vertical { (used.max(0.0), m[0].unwrap_or(0.0), m[2].unwrap_or(0.0)) } else { (used.max(0.0), m[3].unwrap_or(0.0), m[1].unwrap_or(0.0)) }
    } else {
        root_inline_plan(style, available, basis, pb_inline, cb_direction, measured_inline, shrink_inline)
    };
    let block_basis = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block };
    let block_sizing = cell_block_sizing(root.kind, style, space);
    let height_limit = |value: LengthPctAuto, auto_content: f32| {
        bound_inline_height(value, block_basis, pb_block, block_sizing)
            .or_else(|| value.is_auto_basis_calc().then(|| value.calc_size_auto(auto_content, pb_block, block_sizing, block_basis)))
    };
    let (min_h_style, max_h_style) = if vertical { (style.min_width(), style.max_width()) } else { (style.min_height(), style.max_height()) };
    let min_h = height_limit(min_h_style, 0.0).unwrap_or(0.0).max(0.0);
    let max_h = height_limit(max_h_style, f32::INFINITY).unwrap_or(f32::INFINITY).max(min_h);
    // Limits on the height of a table cell do nothing.
    let (min_h, max_h) = if root.kind == BoxKind::TableCell { (0.0, f32::INFINITY) } else { (min_h, max_h) };
    let (min_inline_style, max_inline_style) = if vertical { (style.min_height(), style.max_height()) } else { (style.min_width(), style.max_width()) };
    let inline_min = bound_inline_height(min_inline_style, Some(basis), pb_inline, style.box_sizing)
        .or_else(|| min_inline_style.is_auto_basis_calc().then(|| min_inline_style.calc_size_auto(0.0, pb_inline, style.box_sizing, Some(basis)))).unwrap_or(0.0).max(0.0);
    let inline_max = bound_inline_height(max_inline_style, Some(basis), pb_inline, style.box_sizing)
        .or_else(|| max_inline_style.is_auto_basis_calc().then(|| max_inline_style.calc_size_auto(f32::INFINITY, pb_inline, style.box_sizing, Some(basis)))).unwrap_or(f32::INFINITY).max(inline_min);
    let inline_definite = space.used_inline.is_some() || inline_intrinsic || inline_value.resolve(Some(basis)).filter(|v| v.is_finite()).is_some();
    let grown = space.grown_box == Some(box_id);
    let mut definite_block = (!grown).then(|| root_definite_block(style, space, pb_block, mode, block_sizing)).flatten().map(|value| value.max(min_h).min(max_h).max(0.0));
    if style.height.is_auto_basis_calc() {
        definite_block = None;
    }
    let mut ratio_derived_block = None;
    if let Some(ratio) = style.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0) {
        let border_box = ratio_border_box(style);
        let derives_inline = matches!(style.display, DisplayMode::Block | DisplayMode::ListItem | DisplayMode::FlowRoot | DisplayMode::TableCell | DisplayMode::InlineBlock);
        if definite_block.is_some() && !inline_definite && derives_inline {
            let mut derived = ratio_inline_from_block(ratio, definite_block.unwrap_or(0.0), pb_inline, pb_block, vertical, border_box);
            let inline_overflow = if vertical { style.overflow_y } else { style.overflow_x };
            let inline_min_style = if vertical { style.min_height() } else { style.min_width() };
            if inline_min_style.is_auto_sizing() && matches!(inline_overflow, OverflowMode::Visible | OverflowMode::Clip) {
                derived = derived.max(ctx.measure_intrinsic(box_id, space).min_content);
            }
            inline = derived.max(inline_min).min(inline_max).max(0.0);
            let (first, second) = root_margins(style, available, basis, inline, pb_inline, cb_direction);
            margin_a = first;
            margin_b = second;
        } else if definite_block.is_none() && (inline_definite || !matches!(style.display, DisplayMode::InlineBlock | DisplayMode::InlineFlex | DisplayMode::InlineGrid | DisplayMode::InlineTable)) {
            let inline_auto = matches!(inline_value, LengthPctAuto::Auto | LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent | LengthPctAuto::CalcSize { .. });
            if inline_auto {
                let (min_inline, max_inline) = transfer_ratio_bounds(ratio, min_h, max_h, pb_inline, pb_block, vertical, border_box);
                let clamped = inline.min(max_inline).max(min_inline).max(inline_min).min(inline_max).max(0.0);
                if clamped != inline {
                    inline = clamped;
                    let (first, second) = root_margins(style, available, basis, inline, pb_inline, cb_direction);
                    margin_a = first;
                    margin_b = second;
                }
            }
            let derived = ratio_block_from_inline(ratio, inline, pb_inline, pb_block, vertical, border_box);
            ratio_derived_block = Some(derived);
            definite_block = Some(derived.max(min_h).min(max_h).max(0.0));
        }
    }
    let mut edges = raw_edges;
    if vertical {
        edges.margin.top = margin_a;
        edges.margin.bottom = margin_b;
    } else {
        edges.margin.left = margin_a;
        edges.margin.right = margin_b;
    }
    recompute_logical(&mut edges, mode, direction);
    let border_inline = inline + pb_inline;
    let mut child_space = space.clone();
    child_space.writing_mode = mode;
    child_space.direction = direction;
    child_space.orthogonal = false;
    child_space.set_grown_box(None);
    child_space.ignore_preferred_inline = false;
    child_space.available = LogicalSize { inline, block: definite_block.unwrap_or(space.available.block) };
    child_space.pct_inline = Some(inline);
    child_space.fixed_inline = Some(inline);
    let quirks_block = if space.quirks_mode && !space.pct_block_from_cell {
        space.pct_block.or(space.fixed_block)
    } else {
        None
    };
    // The height of a cell ends at its children, and an anonymous block is not one of them.
    let cell_block = space.pct_block.filter(|_| space.pct_block_from_cell && root.kind == BoxKind::AnonymousBlock);
    child_space.pct_block = definite_block.or(cell_block).or(quirks_block);
    child_space.fixed_block = child_space.pct_block;
    child_space.pct_block_from_cell = false;
    if !matches!(root.kind, BoxKind::TableCell | BoxKind::AnonymousBlock) {
        child_space.set_replaced_block(None);
    }
    child_space.used_inline = None;
    child_space.used_block = None;
    child_space.definite_block = false;
    if establishes_bfc {
        child_space.bfc_inline_offset = 0.0;
        child_space.bfc_container_inline = inline;
        child_space.set_fragmentainer_offset(0.0);
    }
    let mut local_exclusions = ExclusionSpace::new();
    let exclusions: &mut ExclusionSpace = if establishes_bfc { &mut local_exclusions } else { exclusions };
    let strut_quirks = space.quirks_mode
        || ctx.doc.is_some_and(|d| d.quirks_mode() != style::context::QuirksMode::NoQuirks);
    if !ctx.text_sizes.is_empty() {
        let replay = ReplayInline { style, space, exclusions: &*exclusions, mode, direction, inline, pb_inline, pb_block, is_root_box, definite_block, establishes_bfc, edges: &edges };
        if let Some(fragment) = replay_inline(ctx, box_id, node_id, replay) { return fragment; }
    }
    let mut s = ctx.inline_scratch.take().unwrap_or_else(new_inline_scratch);
    s.clear_for_pass();
    s.central_baseline = style.uses_central_baseline();
    // An anonymous block is no containing block: percentages look through it.
    let relative_block = if root.kind == BoxKind::AnonymousBlock { space.pct_block } else { definite_block };
    if let Some(source) = ctx.first_line_sources.get(&box_id).cloned() {
        prepare_first_line(
            ctx, box_id, root.style_id, style, &child_space, &source, &mut s, inline, mode, direction,
            root_plaintext, relative_block, strut_quirks,
        );
    } else {
        let key = ContentKey { mode, quirks: child_space.quirks_mode, plaintext: root_plaintext, base_rtl: direction == Direction::Rtl, central_baseline: s.central_baseline, ruby_keeps_space: child_space.ruby_keeps_space, ruby_ends_line: child_space.ruby_ends_line, basis: inline.max(0.0), relative_block, available: Some(inline) };
        prepare(ctx, box_id, &child_space, key, &mut s);
    }
    let (mut advance, mut advance_end) = (0.0f32, 0usize);
    let mut has_atomic_or_oof = false;
    for idx in 0..s.items.len() {
        let item = s.items[idx];
        if matches!(item, Item::Atomic(_) | Item::Oof(..) | Item::OofBlock(..) | Item::Float(_)) {
            has_atomic_or_oof = true;
            continue;
        }
        let (id, owner, base, bidi_offset, (offset_x, offset_y), is_float) = match item {
            Item::Pending(id, owner, base, bidi_offset, offset) => { has_atomic_or_oof = true; (id, owner, base, bidi_offset, offset, false) }
            Item::PendingFloat(id, x, y) => { has_atomic_or_oof = true; (id, None, BaselineShift::default(), 0, (x, y), true) }
            _ => continue,
        };
        advance = see_tabs(&mut s, advance_end..idx, advance);
        advance_end = idx;
        let ruby = ruby_column_space(ctx, &mut s, id, bidi_offset, advance, &child_space);
        let measure_space = ruby.as_deref().unwrap_or(&child_space);
        let mut atom = Atomic { span_owner: owner, base, bidi_offset, level: bidi_level_at(&s.para_bidi, bidi_offset), ..atomic_dimensions(ctx, id, measure_space, mode, false) };
        if let Some(ruby_node) = ctx.boxes.get(id).filter(|node| node.kind == BoxKind::Ruby) {
            let ruby_style = ctx.boxes.style_by_id(ruby_node.style_id);
            atom.break_after = ruby_break_after(&s, ruby_mark(&s, atom.bidi_offset), LineBreakConfig {
                word_break: ruby_style.word_break,
                overflow_wrap: ruby_style.overflow_wrap,
                line_break: ruby_style.line_break,
                white_space: ruby_style.white_space,
                ja_zh_locale: lang_is_ja_zh(ctx.doc, ruby_node.node_id),
            });
        }
        let (child_block_auto, kind, overflow_visible, child_vertical, child_mode, child_dir) = ctx.boxes.get(id).map_or((true, BoxKind::Block, true, false, mode, direction), |node| {
            let st = ctx.boxes.style_by_id(node.style_id);
            let vertical = st.writing_mode.is_vertical();
            let (block_size, basis) = if vertical { (st.width, child_space.pct_inline) } else { (st.height, if child_space.quirks_mode { child_space.pct_block.or(child_space.fixed_block) } else { child_space.pct_block }) };
            let block_auto = block_size.fits_content() || (block_size.has_percentage() && basis.is_none());
            let clips = |mode: OverflowMode| !matches!(mode, OverflowMode::Visible | OverflowMode::Clip);
            (block_auto, node.kind, !clips(st.overflow_x) && !clips(st.overflow_y), vertical, st.writing_mode, st.direction)
        });
        let is_replaced = kind == BoxKind::Replaced;
        let child_edges = phys_extent(atom.padding, atom.border, child_mode, child_dir);
        let pb_inline_child = child_edges.inline_start + child_edges.inline_end;
        let pb_block_child = child_edges.block_start + child_edges.block_end;
        let child_size = atom.size.to_logical(child_mode);
        let content_inline_child = (child_size.inline - pb_inline_child).max(0.0);
        let content_block_child = (child_size.block - pb_block_child).max(0.0);
        let block_definite = is_replaced || !child_block_auto;
        let mut atom_space = if child_mode != mode || child_dir != direction {
            reproject_space(&child_space, child_mode, child_dir)
        } else {
            child_space.clone()
        };
        atom_space.writing_mode = child_mode;
        atom_space.direction = child_dir;
        // The box's own percentages resolve against the block that holds the line.
        atom_space.pct_inline = if kind == BoxKind::Ruby { Some(content_inline_child) } else { atom_space.pct_inline };
        atom_space.fixed_inline = Some(content_inline_child);
        atom_space.fixed_block = None;
        atom_space.available = LogicalSize { inline: content_inline_child, block: if block_definite { content_block_child } else { 0.0 } };
        atom_space.used_inline = Some(content_inline_child);
        atom_space.used_block = if block_definite { Some(content_block_child) } else { None };
        atom_space.pct_block = child_space.pct_block;
        atom_space.definite_block = block_definite;
        if !is_replaced {
            atom_space.set_replaced_block(None);
        }
        atom_space.set_annotation_space(0.0);
        atom_space.set_trim_start(false);
        atom_space.set_trim_end(false);
        if let Some(ruby) = &ruby {
            atom_space.set_tab_origin(ruby.tab_origin);
            atom_space.set_ruby_keeps_space(ruby.ruby_keeps_space);
            atom_space.set_ruby_under(ruby.ruby_under);
            atom_space.set_ruby_ends_line(ruby.ruby_ends_line);
        }
        let fragment = ctx.layout_child(id, &atom_space, exclusions);
        ctx.fragments.set_inline_level(fragment, !is_float);
        atom.fragment = Some(fragment);
        if let Some(child) = ctx.fragments.get(fragment) {
            let laid = PhysicalSize { width: child.border_rect.width, height: child.border_rect.height };
            if laid.width > 0.0 || laid.height > 0.0 {
                atom.size = laid;
                let logical = laid.to_logical(mode);
                atom.inline = logical.inline;
                atom.block = logical.block;
            }
        }
        if kind == BoxKind::Ruby {
            let (start, end) = ruby_overhang(ctx, &mut s, idx, id, &atom_space, advance + atom.inline);
            atom.over_end = end;
            apply_ruby_overhang(ctx, fragment, &mut atom, start, end, mode.is_vertical());
            atom.ruby = ctx.fragments.ruby_extents(fragment);
        }
        let probed = ctx.measure_fragment(fragment);
        let contained = ctx.boxes.style(id).is_some_and(BoxStyle::hides_baselines);
        let first_baseline = probed.block_baseline(mode, false);
        let last_baseline = probed.block_baseline(mode, true);
        let under_margin_edge = block_baseline(mode, atom.block + atom.margin_after, -atom.margin_before);
        let center_baseline = (atom.block + atom.margin_after - atom.margin_before) * 0.5;
        let orthogonal = child_vertical != mode.is_vertical();
        let line_central = style.uses_central_baseline();
        let fallback = if line_central { center_baseline } else { under_margin_edge };
        let is_control = ctx.boxes.get(id).is_some_and(|node| {
            ctx.boxes.meta_of(id, node).is_form_control
                || node.node_id.is_some_and(|n| is_element(ctx, Some(n), "button"))
        });
        // Of the controls with layout containment, only buttons sit on their content box.
        let is_control = is_control && !(contained && is_image_button(ctx, id));
        let block_end = phys_extent(atom.padding, atom.border, mode, style.direction).block_end;
        let content_bottom = atom.block - block_end;
        let empty_control = is_control && !is_replaced && kind == BoxKind::InlineBlock;
        let baseline = if is_replaced {
            let control_style = ctx.boxes.style(id).unwrap_or(style);
            let content_height = (child_size.block - pb_block_child).max(0.0);
            text_input_baseline(ctx, id, atom.border.top + atom.padding.top, content_height, control_style)
                .unwrap_or(fallback)
        } else if kind == BoxKind::Table {
            first_baseline.or(last_baseline).unwrap_or(fallback)
        } else if kind == BoxKind::InlineBlock {
            if orthogonal || !overflow_visible {
                fallback
            } else {
                let default = if empty_control { content_bottom } else { fallback };
                let inside = match ctx.fragments.get(fragment) {
                    Some(f) if !contained && f.baseline_in_children() => {
                        let own = last_baseline.filter(|_| is_control);
                        inline_block_baseline(ctx, fragment).or(own)
                    }
                    _ => last_baseline.or(first_baseline),
                };
                inside.unwrap_or(default)
            }
        } else {
            let own = if is_control { content_bottom } else { fallback };
            first_baseline.or(last_baseline).unwrap_or(own)
        };
        // Items may overflow a grid or a flex container, and their baseline with them.
        atom.baseline = if mode.is_vertical() { baseline } else { baseline.max(0.0) };
        ctx.fragments.set_padding(fragment, atom.padding);
        ctx.fragments.set_border(fragment, atom.border);
        ctx.fragments.set_margin(fragment, atom.margin);
        atom.offset_x += offset_x;
        atom.offset_y += offset_y;
        if is_float {
            if let Some(child) = ctx.fragments.get_mut(fragment) { child.set_float(true); }
            let float_style = ctx.boxes.style(id).unwrap_or(style);
            s.items[idx] = Item::Float(u32::try_from(s.floats.len()).unwrap_or(u32::MAX));
            s.refresh_item(idx);
            let size = LogicalSize { inline: atom.inline, block: atom.block };
            let margin = LogicalEdges { inline_start: atom.margin_start, inline_end: atom.margin_end, block_start: atom.margin_before, block_end: atom.margin_after };
            s.floats.push(LineFloat::new(size, margin, float_style, direction));
            s.float_atoms.push(atom);
            continue;
        }
        let at = s.push_atomic(atom);
        s.items[idx] = Item::Atomic(at);
        s.refresh_item(idx);
    }
    assign_edge_levels(&mut s.items, &mut s.edges_pool, &s.parts_pool, &s.atomics_pool, &mut s.edge_stack, &mut s.edge_pairs);
    s.refresh_pass_flags(direction == Direction::Rtl);
    let indent = first_line_indent(ctx.boxes, box_id, style, Some(inline));
    let strut_height = strut_line_height(style, &ctx.text.fonts);
    let first_line_style = s.first_line.as_ref().map(|line| {
        style_by_id(ctx.boxes, &s.dom_styles, line.pseudo_style).clone()
    });
    let exclusion_block_origin = if establishes_bfc { 0.0 } else { space.fragmentainer_offset + edges.logical.block_start };
    let exclusion_inline_origin = if establishes_bfc { 0.0 } else { space.bfc_inline_offset + edges.logical.inline_start };
    let (mut trim_start, mut trim_end) = crate::fc::text_box::asks(style, space);
    if crate::fc::text_box::ignores(ctx, box_id)
        || crate::fc::text_box::placeholder_line(ctx.boxes, box_id)
    {
        trim_start = false;
        trim_end = false;
    }
    let plan_input = PlanInput {
        items: &s.items,
        parts_pool: &s.parts_pool,
        atomics: &s.atomics_pool,
        edges: &s.edges_pool,
        advances: &s.item_advances,
        flags: &s.item_flags,
        clone_start: &s.clone_start,
        clone_end: &s.clone_end,
        fonts: &ctx.text.fonts,
        style,
        inline,
        block_origin: exclusion_block_origin,
        exclusion_inline_origin,
        indent,
        strut_height,
        first_line_style: first_line_style.as_ref(),
        wrap: style.white_space.allows_wrap(),
        quirks: strut_quirks,
        para_base: &s.para_base,
        // The padding above the first line is free for its annotations wherever the box is.
        annotation_space: space.annotation_space.max(edges.logical.block_start - edges.border_logical.block_start),
        track_ruby: ctx.boxes.has_ruby(),
        holds_annotations: space.fragmentainer_block_size.is_some() || space.span_inline.is_some(),
        line_ends: &[],
        trim_start,
    };
    let mut cleared_block = make_plans(
        plan_input,
        &mut s.alignment,
        &mut s.floats,
        exclusions,
        &mut s.plans,
    );
    wrap_style::apply(
        plan_input,
        &mut s.alignment,
        &mut s.floats,
        exclusions,
        &mut s.plans,
    );
    spacing_trim::restore_line_breaks(&mut s);
    if !s.rubies.is_empty() {
        ruby_lines::finish_ruby_lines(ctx, &mut s, style, &child_space);
    }
    if clamp(&mut s.plans, style.line_clamp()) {
        cleared_block = 0.0;
    }
    let mut end_trim = 0.0;
    if trim_end {
        if let Some((index, plan)) = s.plans.iter().enumerate().rev()
            .find(|(_, plan)| plan.visible && !plan.hidden)
        {
            let is_first = s.plans[..index].iter().all(|plan| !(plan.visible && !plan.hidden));
            let holder = if is_first { first_line_style.as_ref().unwrap_or(style) } else { style };
            end_trim = crate::fc::text_box::line_trim(
                &ctx.text.fonts, holder, plan.ascent, plan.descent, false, true,
            );
        }
    }
    let mut marker_block = make_room_for_marker(ctx, box_id, &mut s, style);
    let marker_only = marker_block > 0.0;
    if marker_only {
        if let Some(marker) = ctx.line_marker(box_id) {
            let (start, end) = crate::fc::text_box::marker_line_trims(
                ctx, marker, style, trim_start, trim_end,
            );
            marker_block -= start + end;
        }
    }
    let marker_block = if marker_only { marker_block } else { marker_block - end_trim };
    let padding_end = edges.logical.block_end - edges.border_logical.block_end;
    let raw_lines_end = lines_end(&s.plans, padding_end);
    let cleared_block = if cleared_block > raw_lines_end + 1e-4 { cleared_block } else { 0.0 };
    let lines_extent = (raw_lines_end - end_trim)
        .max(marker_block)
        .max(cleared_block);
    let auto_content = lines_extent.max(root_block_size(style, space, pb_block, mode, block_sizing));
    let ratio_auto_min = if style.min_height().is_auto_sizing() && matches!(style.overflow_y, OverflowMode::Visible | OverflowMode::Clip) { auto_content } else { 0.0 };
    let auto_content = if establishes_bfc && !s.floats.is_empty() { auto_content.max(exclusions.max_float_block_end()) } else { auto_content };
    let calc_auto_height = |content: f32| style.height.calc_size_auto(content, pb_block, block_sizing, block_basis);
    let mut content_block = if style.height.is_auto_sizing() {
        ratio_derived_block.map_or_else(
            || {
                let auto = calc_auto_height(auto_content);
                let content_block = space.used_block.map_or(auto.max(min_h).min(max_h).max(0.0), |used| used.max(0.0));
                definite_block.map_or(content_block, |block| block.max(0.0))
            },
            |derived| calc_auto_height(derived.max(ratio_auto_min)).max(min_h).min(max_h).max(0.0),
        )
    } else {
        let content_block = space.used_block.map_or(auto_content.max(min_h).min(max_h).max(0.0), |used| used.max(0.0));
        let content_block = definite_block.map_or(content_block, |block| block.max(0.0));
        // The height of a cell never cuts its content.
        if root.kind == BoxKind::TableCell && space.used_block.is_none() { content_block.max(lines_extent).min(max_h) } else { content_block }
    };
    if style.has_size_containment() && style.height.is_auto_sizing() {
        content_block = style
            .contain_intrinsic_block(mode)
            .max(min_h)
            .min(max_h)
            .max(0.0);
    }
    if let Some(fill) = quirks_fill_block(ctx, node_id, style, space, vertical, &edges, pb_block, definite_block) {
        content_block = content_block.max(fill);
    }
    let border_block = content_block + pb_block;
    // `align-content` moves the lines and floats together. Only their positions use this edge.
    let own_floats = if establishes_bfc && !s.floats.is_empty() { exclusions.max_float_block_end() } else { 0.0 };
    edges.logical.block_start += align_content_shift(style, content_block - lines_extent.max(own_floats));
    let size = LogicalSize { inline: border_inline, block: border_block }.to_physical(mode);
    style.resolve_deferred_transform(size.width, size.height);
    let container = PhysicalSize { width: size.width, height: size.height };
    let own_band = (exclusion_inline_origin, exclusion_inline_origin + inline);
    let float_band = exclusions.available_band(exclusion_block_origin, border_block, own_band);
    let has_float_exclusion = float_band.0 > own_band.0 + FIT_SLACK || float_band.1 < own_band.1 - FIT_SLACK;
    // A floated letter stays shaped wherever it is, as the text beside its exclusion does.
    // Reshaping either one alone would lose the width that the float shrank to.
    let is_floated_letter = s.text_pieces.iter().any(|piece| piece.letter_box == Some(box_id));
    let needs_float = has_float_exclusion || is_floated_letter || !s.floats.is_empty();
    // A positioned box in an element that blocks split is placed by the lines of its pieces.
    let is_split_piece = ctx.boxes.has_split_inlines() && s.items.iter().any(|item| {
        matches!(item, Item::Edge(index) if s.edges_pool.get(*index as usize).is_some_and(|edge| edge.node_id.is_some_and(|node| ctx.boxes.is_split_inline(node))))
    });
    let needs_lines = needs_float || is_split_piece;
    let retain_lines = needs_lines || space.keeps_inline_block(space.abs_block_y, border_block);
    let synthetic_offset = if root.node_id.is_none() {
        style.rare.as_ref().and_then(|rare| rare.transform).map_or((0.0, 0.0), |m| {
            if m[0] == 1.0 && m[1] == 0.0 && m[2] == 0.0 && m[3] == 1.0 { (m[4], m[5]) } else { (0.0, 0.0) }
        })
    } else {
        (0.0, 0.0)
    };
    let mut scroll = container;
    let mut ink = PhysicalRect { x: 0.0, y: 0.0, width: size.width, height: size.height };
    let mut first_baseline = None;
    let mut last_baseline = None;
    let mut visible_line_count = 0u32;
    let mut evicted_pieces: Vec<FragmentId> = Vec::new();
    let (has_inline_edge, has_stand_in_edge) = (s.has_inline_edges, s.has_stand_in_edge);
    if !retain_lines && !has_atomic_or_oof {
        let (mut first_plan, mut last_plan) = (None, None);
        for plan in &s.plans {
            if plan.hidden { continue; }
            if plan.visible || has_inline_edge { extend_scroll_for_plan(&mut scroll, *plan, style, edges, container, plan.height); }
            if !plan.visible { continue; }
            visible_line_count = visible_line_count.saturating_add(1);
            if first_plan.is_none() { first_plan = Some(*plan); }
            last_plan = Some(*plan);
            let line_direction = if plan.base_rtl { Direction::Rtl } else { Direction::Ltr };
            let rect = logical_rect(edges.logical.inline_start + plan.band.0, edges.logical.block_start + plan.block + synthetic_offset.1, plan.band.1 - plan.band.0, plan.height, container, style.writing_mode, line_direction);
            ink = union_rect(ink, rect);
        }
        if let Some(first) = first_plan {
            let first_value = plan_baseline(style, edges, first);
            first_baseline = Some(first_value);
            let last = last_plan.expect("last visible plan exists with first");
            let same = last.start == first.start && last.end == first.end && last.block == first.block;
            last_baseline = Some(if same {
                first_value
            } else {
                plan_baseline(style, edges, last)
            });
        }
        let render = if has_stand_in_edge { stand_in_plans(&s) } else { Vec::new() };
        if has_inline_edge { note_plain_spans(&mut s, style.writing_mode, &render); }
        for pi in 0..s.plans.len() {
            if !render.get(pi).copied().unwrap_or(false) { continue; }
            let plan = s.plans[pi];
            let line = render_line(
                ctx,
                &mut s,
                LineRenderInput {
                    plan,
                    style,
                    edges,
                    container,
                    height: plan.height,
                    quirks: strut_quirks,
                    retain_lines: false,
                    offset: synthetic_offset,
                },
                &mut scroll,
            );
            if line.is_some() {
                keep_inline_pieces(ctx, box_id, &s.line_items, &mut evicted_pieces);
            }
        }
    } else {
        let plan_count = s.plans.len();
        for pi in 0..plan_count {
            let plan = s.plans[pi];
            let line = render_line(
                ctx,
                &mut s,
                LineRenderInput {
                    plan,
                    style,
                    edges,
                    container,
                    height: plan.height,
                    quirks: strut_quirks,
                    retain_lines,
                    offset: synthetic_offset,
                },
                &mut scroll,
            );
            if let Some(line) = line {
                if !plan.hidden {
                    ink = union_rect(ink, line.rect);
                    let block_ascent = block_baseline(style.writing_mode, line.ascent, line.descent);
                    let bl = edges.logical.block_start + plan.block + synthetic_offset.1 + block_ascent;
                    first_baseline = first_baseline.or(Some(bl));
                    last_baseline = Some(bl);
                    visible_line_count = visible_line_count.saturating_add(1);
                }
                if retain_lines {
                    s.lines.push(line);
                } else {
                    keep_inline_pieces(ctx, box_id, &s.line_items, &mut evicted_pieces);
                }
            }
        }
    }
    place_line_floats(ctx, &mut s, style, edges, container, &mut scroll);
    for &child in &s.children {
        let Some(child_frag) = ctx.fragments.get(child) else { continue };
        let border = child_frag.border_rect;
        let local = child_frag.ink_overflow(ctx.fragments);
        let ink_parent = if local == border {
            border
        } else {
            PhysicalRect { x: border.x + local.x, y: border.y + local.y, width: local.width, height: local.height }
        };
        ink = union_rect(ink, ink_parent);
    }
    if !retain_lines {
        // No line names these texts, and an edit or a caret still has to find where they are.
        for index in 0..s.parts_pool.len() {
            if let Some(node) = s.parts_pool[index].node_id {
                mark_seen(&mut s, node);
            }
        }
    }
    let payload = if retain_lines {
        let (start, len) = ctx.fragments.push_lines(s.lines.iter().copied());
        FragmentPayload::LineRange { start, len }
    } else {
        FragmentPayload::EvictedInline { line_count: visible_line_count }
    };
    let mut rect = PhysicalRect { x: 0.0, y: 0.0, width: size.width, height: size.height };
    if is_root_box {
        let containing = if space.writing_mode.is_vertical() {
            PhysicalSize { width: space.available.block, height: space.available.inline }
        } else {
            PhysicalSize { width: space.available.inline, height: space.available.block }
        };
        let margins = edges.margin_logical;
        let placed = logical_place(containing, (0.0, 0.0), mode, direction,
            margins.inline_start, margins.block_start, border_inline, border_block);
        rect.x = placed.x;
        rect.y = placed.y;
    }
    let stacking = ctx.creates_stacking_context(box_id);
    let fragment = ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, node_id, rect)
            .padding(edges.padding)
            .border(edges.border)
            .margin(edges.margin)
            .scroll_overflow(scroll)
            .baselines(first_baseline, last_baseline)
            .z_index(style.z_index())
            .stacking_context(stacking)
            .positioned(style.position != PositionKind::Static)
            .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !oof(style))
            .ink_overflow(ink)
            .clips_overflow(crate::fc::clips_own_overflow(ctx, box_id, style) || style.clips_paint_contain())
            .payload(payload),
    );
    // Text with lines can lose them later, once it is far from the screen. Who asks for all rows
    // needs the lines wherever they are, and so does text that a float narrows.
    let can_lose_lines = !needs_lines && space.keep_inline_band.0 > f32::NEG_INFINITY;
    if can_lose_lines {
        let ends = s.plans.iter().filter(|plan| plan.visible && !plan.hidden).map(|plan| plan.block + plan.height);
        let content_end = edges.logical.block_start + ends.fold(0.0, f32::max) - end_trim;
        let lines_end = if retain_lines { 0.0 } else { content_end };
        ctx.fragments.keep_evicted_layout(fragment, space, lines_end);
        if !retain_lines && (ctx.columns_depth > 0 || ctx.column_trial.is_some()) {
            let top = edges.logical.block_start + synthetic_offset.1;
            let lines = s.plans.iter().filter(|plan| plan.visible && !plan.hidden).map(|plan| {
                let block = top + plan.block;
                let height = (plan.ascent + plan.descent).max(plan.height);
                let rect = logical_rect(edges.logical.inline_start, block, 0.0, height, container, style.writing_mode, Direction::Ltr);
                let (start, size) = if style.writing_mode.is_vertical() { (rect.x, rect.width) } else { (rect.y, rect.height) };
                let baseline = start + block_baseline(style.writing_mode, plan.ascent, plan.descent);
                EvictedLine { start, end: start + size, baseline }
            }).collect();
            ctx.fragments.set_evicted_lines(fragment, lines);
        }
    }
    ctx.fragments.set_children(fragment, &s.children);
    for &piece in &evicted_pieces {
        if let Some(piece_fragment) = ctx.fragments.get_mut(piece) {
            piece_fragment.parent = Some(fragment);
        }
    }
    if ctx.boxes.has_ruby() {
        if let Some(gap) = s.plans.iter().rev().find(|plan| plan.visible && !plan.hidden).map(|plan| plan.bottom_gap) {
            ctx.fragments.set_inline_bottom_gap(fragment, gap.max(0.0));
        }
    }
    for node in s.seen_nodes.iter().copied() {
        if is_floated_letter { ctx.fragments.register_letter_node(node, fragment); } else { ctx.fragments.register_inline_node(node, fragment); }
        if ctx.boxes.is_split_inline(node) { ctx.fragments.register_split_part(node, fragment); }
    }
    ctx.fragments.note_wide_spans(&s.wide_spans);
    let cb = ctx.fragments.get(fragment).map_or(rect, |f| { let b = f.border(ctx.fragments); let p = f.padding_rect(ctx.fragments); PhysicalRect { x: b.left, y: b.top, width: p.width, height: p.height } });
    let viewport = ctx.doc.map_or(
        PhysicalSize { width: space.available.inline, height: space.available.block },
        |d| { let v = d.viewport(); PhysicalSize { width: v.width, height: v.height } },
    );
    let mut local_oofs = Vec::new();
    for &(id, static_pos, fixed, owner) in &s.oofs {
        let candidate = OofCandidate::new(id, static_pos, fixed);
        // Blocks split that element, so the block around its pieces resolves this box.
        let owner = owner.filter(|&owner| !ctx.boxes.is_split_inline(owner));
        let span_rect = owner.and_then(|owner| relative_cb_rect(s.relative_owners.get(&owner)?, direction, mode));
        let Some(span_rect) = span_rect else {
            ctx.oof_candidates.push(candidate);
            continue;
        };
        local_oofs.push(OofCandidate { is_fixed: false, ..candidate.with_containing_rect(box_id, span_rect) });
    }
    if !local_oofs.is_empty() {
        crate::fc::replaced_oof::layout_oof_candidates(ctx, fragment, cb, viewport, local_oofs);
    }
    if style.position == PositionKind::Sticky {
        let cb_frag = ctx.ancestor_fragment(box_id);
        let scroll_frag = ctx.scroll_container_fragment(box_id);
        crate::fc::replaced_oof::record_sticky_constraint_in(ctx, fragment, style, cb, cb_frag, scroll_frag);
    }
    s.trim_large();
    ctx.inline_scratch = Some(s);
    fragment
}

#[derive(Clone, Copy)]
struct ReplayInline<'a> { style: &'a BoxStyle, space: &'a ConstraintSpace, exclusions: &'a ExclusionSpace, mode: WritingMode, direction: Direction, inline: f32, pb_inline: f32, pb_block: f32, is_root_box: bool, definite_block: Option<f32>, establishes_bfc: bool, edges: &'a Edges }
/// Lay out a text from the sizes that freeing its block recorded, without shaping it.
#[inline(never)]
fn replay_inline(ctx: &mut LayoutCtx<'_>, box_id: BoxId, node_id: Option<NodeId>, input: ReplayInline<'_>) -> Option<FragmentId> {
    let ReplayInline { style, space, exclusions, mode, direction, inline, pb_inline, pb_block, is_root_box, definite_block, establishes_bfc, edges } = input;
    let record = crate::fc::text_sizes::lookup(&ctx.text_sizes, box_id)?;
    if node_id.is_none() || ctx.columns_depth > 0 || ctx.column_trial.is_some() || mode.is_vertical() || style.writing_mode.is_vertical() { return None; }
    if ctx.doc.is_none() || space.quirks_mode || ctx.doc.is_some_and(|doc| doc.quirks_mode() != style::context::QuirksMode::NoQuirks) { return None; }
    if style.line_clamp().is_some() || style.anchor_rare().is_some() || ctx.first_line_sources.contains_key(&box_id) || ctx.line_marker(box_id).is_some() { return None; }
    let (trim_start, trim_end) = crate::fc::text_box::asks(style, space);
    if trim_start || trim_end || !style.height.is_auto() || !style.min_height().is_auto() || !style.max_height().is_auto() { return None; }
    if style.has_size_containment() || style.aspect_ratio().is_some_and(|ratio| ratio.is_finite() && ratio > 0.0) { return None; }
    if space.used_block.is_some() || definite_block.is_some() || space.span_inline.is_some() || space.fragmentainer_block_size.is_some() { return None; }
    let (border_inline, border_block) = (inline + pb_inline, record.height);
    let block_origin = if establishes_bfc { 0.0 } else { space.fragmentainer_offset + edges.logical.block_start };
    let inline_origin = if establishes_bfc { 0.0 } else { space.bfc_inline_offset + edges.logical.inline_start };
    let own_band = (inline_origin, inline_origin + inline);
    let band = exclusions.available_band(block_origin, border_block, own_band);
    if band.0 > own_band.0 + FIT_SLACK || band.1 < own_band.1 - FIT_SLACK { return None; }
    let mut seen: SmallVec<[NodeId; 8]> = SmallVec::new(); let root = ctx.boxes.get(box_id).copied()?;
    if root.kind == BoxKind::Text { let nid = root.node_id?; if !has_text_content(ctx.box_text(box_id), style.white_space) { return None; } seen.push(nid); }
    else if root.is_inline_dom_direct() { let root_space = ctx.boxes.style_by_id(root.style_id).white_space; let doc = ctx.doc?; replay_dom_nodes(ctx, doc, node_id?, root_space, &mut seen)?; }
    else { replay_box_nodes(ctx, box_id, &mut seen)?; }
    let mut rect = PhysicalRect { x: 0.0, y: 0.0, width: border_inline, height: border_block };
    if is_root_box { let placed = logical_place(PhysicalSize { width: space.available.inline, height: space.available.block }, (0.0, 0.0), mode, direction, edges.margin_logical.inline_start, edges.margin_logical.block_start, border_inline, border_block); rect.x = placed.x; rect.y = placed.y; }
    let baseline = |value: f32| (!value.is_nan()).then_some(value);
    let border = PhysicalRect { x: 0.0, y: 0.0, width: border_inline, height: border_block };
    let stacking = ctx.creates_stacking_context(box_id);
    let fragment = ctx.fragments.alloc_fragment(FragmentInit::new(box_id, node_id, rect)
        .padding(edges.padding).border(edges.border).margin(edges.margin).scroll_overflow(PhysicalSize { width: border_inline, height: border_block })
        .baselines(baseline(record.first_baseline), baseline(record.last_baseline)).z_index(style.z_index()).stacking_context(stacking)
        .positioned(style.position != PositionKind::Static).float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !oof(style))
        .ink_overflow(border).clips_overflow(crate::fc::clips_own_overflow(ctx, box_id, style) || style.clips_paint_contain())
        .payload(FragmentPayload::EvictedInline { line_count: record.line_count }));
    if space.keep_inline_band.0 > f32::NEG_INFINITY { ctx.fragments.keep_evicted_layout(fragment, space, border_block - edges.logical.block_end); }
    if ctx.boxes.has_ruby() { ctx.fragments.set_inline_bottom_gap(fragment, 0.0); } for node in seen { ctx.fragments.register_inline_node(node, fragment); }
    Some(fragment)
}

fn has_text_content(text: &str, white_space: WhiteSpaceMode) -> bool { text.chars().any(|c| !is_collapsible_space(c) && !is_bidi_control_char(c)) || (!white_space.collapses_spaces() && text.chars().any(|c| !is_bidi_control_char(c))) }

fn replay_box_nodes(ctx: &mut LayoutCtx<'_>, box_id: BoxId, seen: &mut SmallVec<[NodeId; 8]>) -> Option<()> {
    let mut stack: SmallVec<[BoxId; 8]> = ctx.boxes.children(box_id).collect();
    let (mut inline_pieces, mut brs): (bool, SmallVec<[NodeId; 4]>) = (false, SmallVec::new());
    while let Some(id) = stack.pop() {
        let node = ctx.boxes.get(id).copied()?; let style = ctx.boxes.style_by_id(node.style_id);
        if ctx.boxes.split_block_node(id).is_some() || ctx.boxes.made_by(id).is_some_and(|p| p.is_first_letter() || p == style::selector_parser::PseudoElement::FirstLine) || node.node_id.is_some_and(|n| ctx.boxes.first_line_box(n).is_some()) { return None; }
        match node.kind {
            BoxKind::Text => if let Some(nid) = node.node_id { if !has_text_content(ctx.box_text(id), style.white_space) { return None; } seen.push(nid); },
            BoxKind::Inline => {
                if matches!(style.position, PositionKind::Sticky | PositionKind::Absolute | PositionKind::Fixed) || style.float != FloatSide::None || style.display.is_ruby_part() || style.display == DisplayMode::BlockRuby { return None; }
                if node.node_id.is_some_and(|n| is_element(ctx, Some(n), "br")) { brs.extend(node.node_id); continue; }
                if node.node_id.is_some_and(|n| is_element(ctx, Some(n), "wbr")) { continue; }
                if let Some(nid) = node.node_id { let plain = inline_is_plain(ctx, Some(nid), style); if inline_needs_stand_in(ctx, Some(nid), style, plain) { return None; } inline_pieces = true; seen.push(nid); }
                stack.extend(ctx.boxes.children(id));
            }
            _ => return None,
        }
    }
    if inline_pieces { seen.extend(brs); } Some(())
}

fn replay_dom_nodes(ctx: &mut LayoutCtx<'_>, doc: &wave_dom::Document, root: NodeId, white_space: WhiteSpaceMode, seen: &mut SmallVec<[NodeId; 8]>) -> Option<()> {
    let mut stack: SmallVec<[(NodeId, WhiteSpaceMode); 8]> = SmallVec::new();
    for_each_flat_child(doc, root, |child| stack.push((child, white_space)));
    while let Some((nid, white_space)) = stack.pop() {
        let links = doc.links(nid)?;
        match links.kind {
            NodeKind::Text => { let Some(text) = doc.text(nid) else { continue }; if !has_text_content(text, white_space) { return None; } seen.push(nid); }
            NodeKind::Element => {
                let el = doc.element(nid)?; let tag = &**doc.tag_name(el);
                if tag == "wbr" { continue; }
                if tag == "br" { seen.push(nid); continue; }
                let style = doc.with_computed_style(nid, extract_box_style)?;
                if style.display == DisplayMode::None || crate::box_builder::is_unused_embed(doc, nid, el) { continue; }
                if style.display != DisplayMode::Inline || style.position != PositionKind::Static || style.float != FloatSide::None { return None; }
                let plain = inline_is_plain(ctx, Some(nid), &style); if inline_needs_stand_in(ctx, Some(nid), &style, plain) { return None; }
                seen.push(nid); for_each_flat_child(doc, nid, |child| stack.push((child, style.white_space)));
            }
            NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => {}
            NodeKind::Document | NodeKind::ShadowRoot => return None,
        }
    }
    Some(())
}

#[inline]
pub(crate) fn computed_unicode_bidi(doc: Option<&wave_dom::Document>, node: Option<NodeId>) -> UnicodeBidi {
    let (Some(doc), Some(node)) = (doc, node) else { return UnicodeBidi::Normal };
    doc.with_computed_style(node, |cv| *cv.get_unicode_bidi()).unwrap_or(UnicodeBidi::Normal)
}

fn bidi_wrap_chars(ub: UnicodeBidi, rtl: bool) -> (&'static str, &'static str) {
    match ub {
        UnicodeBidi::Isolate => (if rtl { "\u{2067}" } else { "\u{2066}" }, "\u{2069}"),
        UnicodeBidi::Plaintext => ("\u{2068}", "\u{2069}"),
        UnicodeBidi::IsolateOverride => {
            if rtl { ("\u{2067}\u{202E}", "\u{202C}\u{2069}") } else { ("\u{2066}\u{202D}", "\u{202C}\u{2069}") }
        }
        UnicodeBidi::Embed => (if rtl { "\u{202B}" } else { "\u{202A}" }, "\u{202C}"),
        UnicodeBidi::BidiOverride => (if rtl { "\u{202E}" } else { "\u{202D}" }, "\u{202C}"),
        UnicodeBidi::Normal => ("", ""),
    }
}

/// The bidi controls that wrap an element whose computed `unicode-bidi` is `ub`.
pub(super) fn bidi_wrap(ub: UnicodeBidi, direction: Direction) -> (&'static str, &'static str) {
    if matches!(ub, UnicodeBidi::Normal) { return ("", "") }
    bidi_wrap_chars(ub, direction == Direction::Rtl)
}

fn inline_bidi_wrap(doc: Option<&wave_dom::Document>, node: Option<NodeId>, direction: Direction) -> (&'static str, &'static str) {
    bidi_wrap(computed_unicode_bidi(doc, node), direction)
}

/// Whether an inline element reports only its own padding, border and font box. Nothing of its
/// own paints, moves or stacks, so its rect may take in the border boxes of its children.
fn inline_is_plain(ctx: &LayoutCtx<'_>, node_id: Option<NodeId>, style: &BoxStyle) -> bool {
    if !style.joins_children() {
        return false;
    }
    let (Some(doc), Some(node_id)) = (ctx.doc, node_id) else { return false };
    doc.with_computed_style(node_id, |cv| !crate::style_extract::paints_own_box(cv)).unwrap_or(false)
}

/// Whether an inline element keeps a stand-in fragment when its line is not kept. A plain element
/// has no box of its own, so a reader gets its rect from the lines it is on. A ruby part's
/// stand-in carries the space its annotation takes, which those lines alone do not.
fn inline_needs_stand_in(ctx: &LayoutCtx<'_>, node_id: Option<NodeId>, style: &BoxStyle, plain: bool) -> bool {
    let Some(node_id) = node_id else { return true };
    if style.display.is_ruby_part() || style.display == DisplayMode::BlockRuby {
        return true;
    }
    if !plain || style.anchor_rare().is_some() || ctx.boxes.is_split_inline(node_id) {
        return true;
    }
    // Print reads the rect of evicted text for `break-*` intents, which only a stand-in holds.
    let is_auto = |value: crate::style_extract::BreakValue| value == crate::style_extract::BreakValue::Auto;
    let has_auto_breaks = is_auto(style.break_before()) && is_auto(style.break_after()) && is_auto(style.break_inside());
    !has_auto_breaks
}
/// Whether each plan holds an item of an element that keeps a stand-in, so only those lines render.
fn stand_in_plans(s: &InlineScratch) -> Vec<bool> {
    let (mut flags, mut open) = (vec![false; s.plans.len()], 0u32);
    for (pi, plan) in s.plans.iter().enumerate() {
        let mut flagged = open > 0;
        for i in plan.start..plan.end {
            let Some(Item::Edge(index)) = s.items.get(i).copied() else { continue };
            let Some(edge) = s.edges_pool.get(index as usize).copied() else { continue };
            if edge.node_id.is_none() || !edge.stand_in { continue; }
            flagged = true;
            if edge.start { open += 1; } else { open = open.saturating_sub(1); }
        }
        flags[pi] = flagged;
    }
    flags
}
/// Mark the edge nodes and wide spans of the lines `render_line` skips. Every span here is plain
/// and needs no stand-in, so its rect on the line is never read; only its node and wide flag stay.
#[inline(never)]
fn note_plain_spans(s: &mut InlineScratch, mode: WritingMode, render: &[bool]) {
    let InlineScratch { items, edges_pool, plans, wide_spans, seen_nodes, span_stack: spans, .. } = s;
    spans.clear();
    for (pi, plan) in plans.iter().enumerate() {
        let note = !render.get(pi).copied().unwrap_or(false);
        for span in spans.iter_mut() { (span.top, span.bottom) = span_own_range(span, 0.0, 0.0, 0.0, mode); span.union_ok = true; }
        for i in plan.start..plan.end {
            let Some(Item::Edge(index)) = items.get(i).copied() else { continue };
            let Some(edge) = edges_pool.get(index as usize).copied() else { continue };
            if edge.start {
                let mut span = ActiveSpan { node: edge.node_id, generated_by: edge.generated_by, min_x: 0.0, max_x: 1.0, opacity: edge.opacity, offset_x: edge.offset_x, offset_y: edge.offset_y, ascent: edge.ascent, descent: edge.descent, base: edge.base, shift: 0.0, cut_start: edge.cut_start, clone: edge.clone, clone_start: edge.width, clone_end: edge.other_width, carried_start: 0.0, carried_end: 0.0, carried: false, before: 0.0, plain: edge.plain, stand_in: edge.stand_in, counts_up: edge.counts_up, has_margin: edge.has_margin, union_ok: true, top: 0.0, bottom: 0.0 };
                (span.top, span.bottom) = span_own_range(&span, 0.0, 0.0, 0.0, mode);
                spans.push(span);
            } else {
                let is_own = |span: &ActiveSpan| span.node == edge.node_id && span.generated_by == edge.generated_by;
                let Some(pos) = spans.iter().rposition(is_own) else { continue };
                let span = spans.remove(pos);
                let range = span_report_range(&mut *wide_spans, &span, 0.0, 0.0, 0.0, mode);
                if note { if let Some(node) = span.node { if seen_nodes.last() != Some(&node) { seen_nodes.push(node); } } }
                push_span_up(spans, pos, &span, range);
            }
        }
        if plan.start == plan.end { continue; }
        for index in (0..spans.len()).rev() {
            let span = spans[index];
            let range = span_report_range(&mut *wide_spans, &span, 0.0, 0.0, 0.0, mode);
            if note { if let Some(node) = span.node { if seen_nodes.last() != Some(&node) { seen_nodes.push(node); } } }
            push_span_up(spans, index, &span, range);
        }
    }
}

/// Whether a direct inline child element's border box joins its parent's rect on a line: it is an
/// element on the baseline that, outside quirks mode, shares its parent's font ascent and descent.
fn child_counts_up(fonts: &wave_text::fonts::FontRegistry, node_id: Option<NodeId>, style: &BoxStyle, parent: Option<&BoxStyle>, quirks: bool) -> bool {
    if node_id.is_none() || !matches!(style.vertical_align, VerticalAlign::Baseline) || style.has_margin() {
        return false;
    }
    let Some(parent) = parent else { return false };
    quirks || same_font_box(fonts, style, parent)
}

fn same_font_box(fonts: &wave_text::fonts::FontRegistry, a: &BoxStyle, b: &BoxStyle) -> bool {
    let alike = a.font_size == b.font_size
        && a.font_weight == b.font_weight
        && a.font_style == b.font_style
        && a.font_stretch() == b.font_stretch()
        && a.generic_family == b.generic_family
        && a.font_families == b.font_families;
    alike || style_font_box(fonts, a) == style_font_box(fonts, b)
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
fn collect(ctx: &mut LayoutCtx<'_>, root: BoxId, space: &ConstraintSpace, relative_block: Option<f32>, s: &mut InlineScratch) {
    let style_id = ctx.boxes.get(root).map(|box_node| box_node.style_id);
    let (open, close) = root_bidi_wrap(ctx, root);
    if let Some(style_id) = style_id {
        push_bidi_open(s, open, style_id);
    }
    collect_root(ctx, root, space, relative_block, s);
    if let Some(style_id) = style_id {
        push_bidi_close(s, close, style_id);
    }
}

// The paragraph root's own override wraps its whole inline content. Isolate adds nothing to a
// paragraph that is already its own, and plaintext picks a base direction per paragraph instead.
fn root_bidi_wrap(ctx: &LayoutCtx<'_>, root: BoxId) -> (&'static str, &'static str) {
    let Some(node) = ctx.boxes.get(root).and_then(|box_node| box_node.node_id) else { return ("", "") };
    let Some(style) = ctx.boxes.style(root) else { return ("", "") };
    let ub = computed_unicode_bidi(ctx.doc, Some(node));
    if !matches!(ub, UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride | UnicodeBidi::Embed) {
        return ("", "");
    }
    bidi_wrap_chars(ub, style.direction == Direction::Rtl)
}

fn collect_root(ctx: &mut LayoutCtx<'_>, root: BoxId, space: &ConstraintSpace, relative_block: Option<f32>, s: &mut InlineScratch) {
    let boxes = ctx.boxes;
    let quirks = space.quirks_mode || ctx.doc.is_some_and(|doc| doc.quirks_mode() != style::context::QuirksMode::NoQuirks);
    if let (Some(root_box), Some(doc)) = (boxes.get(root), ctx.doc) {
        if root_box.is_inline_dom_direct() {
            if let Some(root_node) = root_box.node_id {
                let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
                let block_basis = space.pct_block.or(space.fixed_block);
                push_dom_children_rev(doc, root_node, root_box.style_id, 0.0, 0.0, BaselineShift::default(), s);
                collect_direct_dom(ctx, doc, basis, block_basis, space.writing_mode, quirks, s);
                return;
            }
        }
    }
    let root_node_id = boxes.get(root).and_then(|b| b.node_id);
    if let Some(root_node) = boxes.get(root) {
        if root_node.kind == BoxKind::Text {
            if root_node.is_placeholder_line() {
                push_break(s, root_node.style_id, None);
                return;
            }
            let original = root_node.style_id;
            let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
            first_line_break_before(s, offset);
            let style_id = first_line_style_at(ctx, s, root_node.node_id, original, offset);
            let white_space = style_by_id(boxes, &s.dom_styles, style_id).white_space;
            let first_line = first_line_marker(s, offset);
            let start = s.collapsed_buf.len();
            let (mut seen, mut prior_space) = (false, false);
            push_collapsed_text(s, ctx.box_text(root), root_node.node_id, Some(root), style_id, white_space, &mut seen, &mut prior_space, 0.0, 0.0, None, BaselineShift::default(), first_line, boxes.is_symbol_marker_text(root));
            note_text_piece(ctx, s, root, root_node, ctx.box_text(root), start);
            split_first_line_text(s, original, start);
            return;
        }
    }
    s.child_buf.clear();
    s.child_buf.extend(boxes.children(root));
    for &id in s.child_buf.iter().rev() { s.visit_stack.push(Visit::Enter(id, 0.0, 0.0, BaselineShift::default())); }
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let root_display = boxes.style(root).map(|style| style.display);
    let ruby_base = root_display == Some(DisplayMode::RubyBaseContainer);
    let ruby_part = ruby_base || root_display == Some(DisplayMode::RubyText);
    let (mut seen, mut prior_space) = (ruby_base && space.ruby_keeps_space, false);
    let is_ruby = |id: StyleId| matches!(boxes.style_by_id(id).display, DisplayMode::Ruby | DisplayMode::BlockRuby);
    let mut open_rubies = 0usize;
    while let Some(visit) = s.visit_stack.pop() {
        let (id, off_x, off_y, base) = match visit {
            Visit::Exit(edge, close, style_id) => {
                push_bidi_close(s, close, style_id);
                s.raw.push(Raw::Edge(edge, false));
                open_rubies -= usize::from(is_ruby(style_id));
                continue;
            }
            Visit::Enter(id, x, y, base) => (id, x, y, base),
        };
        let Some(node) = boxes.get(id) else { continue };
        let is_break = node.kind == BoxKind::Inline && is_br_node(ctx, node.node_id);
        if !is_break {
            first_line_break_before(s, u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX));
        }
        let node_style = boxes.style_by_id(node.style_id);
        if oof(node_style) {
            if node.is_outside_marker() { continue; }
            let fixed = node_style.position == PositionKind::Fixed;
            let owner = inline_cb_owner(ctx, node.node_id, root_node_id, fixed, s);
            if node_style.original_inline_level() { s.raw.push(Raw::Oof(id, fixed, owner, (off_x, off_y))); }
            else { s.raw.push(Raw::OofBlock(id, fixed, owner, (off_x, off_y))); }
            continue;
        }
        match node.kind {
            BoxKind::Text => {
                if node.is_placeholder_line() {
                    push_break(s, node.style_id, None);
                    seen = false;
                    prior_space = false;
                    continue;
                }
                let owner = inline_cb_owner(ctx, node.node_id, root_node_id, false, s);
                let original = node.style_id;
                let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
                let style_id = first_line_style_at(ctx, s, node.node_id, original, offset);
                let white_space = style_by_id(boxes, &s.dom_styles, style_id).white_space;
                let first_line = first_line_marker(s, offset);
                let start = s.collapsed_buf.len();
                push_collapsed_text(s, ctx.box_text(id), node.node_id, Some(id), style_id, white_space, &mut seen, &mut prior_space, off_x, off_y, owner, base, first_line, boxes.is_symbol_marker_text(id));
                // Nothing breaks the line inside a ruby.
                if (ruby_part || open_rubies > 0) && white_space.preserves_newlines() && s.collapsed_buf[start..].contains('\n') {
                    let text = s.collapsed_buf.split_off(start).replace('\n', " ");
                    s.collapsed_buf.push_str(&text);
                }
                note_text_piece(ctx, s, id, node, ctx.box_text(id), start);
                split_first_line_text(s, original, start);
            }
            BoxKind::Inline => {
                if is_break && (ruby_part || open_rubies > 0) {
                    push_collapsed_text(s, " ", node.node_id, Some(id), node.style_id, WhiteSpaceMode::Pre, &mut seen, &mut prior_space, off_x, off_y, None, base, None, false);
                    continue;
                }
                if is_br_node(ctx, node.node_id) {
                    first_line_note_break(s, u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX));
                    push_break(s, node.style_id, node.node_id);
                    seen = false;
                    prior_space = false;
                    continue;
                }
                if is_element(ctx, node.node_id, "wbr") {
                    push_break_chance(s);
                    continue;
                }
                let original_style = node.style_id;
                let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
                let style_id = first_line_style_at(ctx, s, node.node_id, original_style, offset);
                let effective_style = (style_id != original_style).then(|| style_by_id(boxes, &s.dom_styles, style_id).clone());
                let node_style = effective_style.as_ref().unwrap_or(node_style);
                s.size_use.basis |= uses_basis(node_style);
                let (rx, ry) = relative_inline_offset(node_style, basis, relative_block);
                let (rx, ry) = if space.writing_mode.is_vertical() { (ry, rx) } else { (rx, ry) };
                let (cur_x, cur_y) = (off_x + rx, off_y + ry);
                let metrics = style_font_metrics(&ctx.text.fonts, node_style);
                let mut extents = leading_extents(&metrics, node_style);
                if s.central_baseline {
                    let (over, under) = central_split(extents.over, extents.under);
                    extents.over = over;
                    extents.under = under;
                }
                let base = s.alignment.child(base, node_style.vertical_align, extents, || {
                    let parent = node.parent.and_then(|parent| boxes.get(parent)).map_or(node.style_id, |parent| parent.style_id);
                    parent_metrics(&ctx.text.fonts, boxes.style_by_id(parent))
                });
                let generated_by = node.node_id.is_none().then_some(id);
                let central = s.central_baseline;
                let piece_cut_start = boxes.get(id).is_some_and(BoxNode::is_piece_cut_start);
                let piece_cut_end = boxes.get(id).is_some_and(BoxNode::is_piece_cut_end);
                // An alt-text image is a line box: its height follows line-height.
                let line_box_height = node.node_id.is_some_and(|nid| {
                    ctx.doc.is_some_and(|doc| {
                        doc.element(nid)
                            .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "img")
                    })
                });
                let trimmed = crate::fc::text_box::inline_box_metrics(&ctx.text.fonts, node_style);
                let (edge_ascent, edge_descent) = if line_box_height {
                    (extents.over, extents.under)
                } else if let Some((over, under)) = trimmed {
                    (over, under)
                } else {
                    (metrics.ascent, metrics.descent)
                };
                let edge_central = central && trimmed.is_none();
                let plain = inline_is_plain(ctx, node.node_id, node_style);
                let stand_in = inline_needs_stand_in(ctx, node.node_id, node_style, plain);
                let counts_up = child_counts_up(&ctx.text.fonts, node.node_id, node_style, node.parent.and_then(|parent| boxes.get(parent)).map(|parent| boxes.style_by_id(parent.style_id)), quirks);
                let (start, end) = inline_edges(node.node_id, node_style, basis, cur_x, cur_y, edge_ascent, edge_descent, edge_central);
                let is_ruby_edge = is_ruby(node.style_id);
                let start = Edge { is_ruby: is_ruby_edge, generated_by, extents, base, plain, stand_in, counts_up, cut_start: piece_cut_start, ..start };
                let end = Edge { is_ruby: is_ruby_edge, generated_by, extents, base, plain, stand_in, counts_up, cut_end: piece_cut_end, ..end };
                let (open, close) = inline_bidi_wrap(ctx.doc, node.node_id, node_style.direction);
                s.raw.push(Raw::Edge(start, true));
                s.visit_stack.push(Visit::Exit(end, close, node.style_id));
                open_rubies += usize::from(is_ruby(node.style_id));
                push_bidi_open(s, open, node.style_id);
                s.child_buf.clear();
                s.child_buf.extend(boxes.children(id));
                for &cid in s.child_buf.iter().rev() { s.visit_stack.push(Visit::Enter(cid, cur_x, cur_y, base)); }
            }
            _ if node_style.float != FloatSide::None => s.raw.push(Raw::Float(id, off_x, off_y)),
            BoxKind::Ruby => {
                let owner = inline_cb_owner(ctx, node.node_id, root_node_id, false, s);
                let keeps_space = seen && !prior_space;
                let space_after = push_ruby(ctx, s, id, owner, base, keeps_space);
                // The annotation's text stands between the base and what follows.
                if s.rubies.last().is_some_and(|mark| mark.has_annotation) { prior_space = false; }
                else if let Some(space_after) = space_after { prior_space = space_after; }
                seen = true;
            }
            _ if is_inline_level_box(node.kind, node_style.display) => {
                let owner = inline_cb_owner(ctx, node.node_id, root_node_id, false, s);
                let base = s.alignment.atomic(base, node_style.vertical_align);
                push_atomic(s, id, owner, base, (off_x, off_y));
                seen = true;
                prior_space = false;
            }
            _ => {}
        }
    }
    if !s.rubies.is_empty() { mark_line_ends(s, ruby_base && !space.ruby_ends_line); }
    if ruby_base && prior_space && !space.ruby_ends_line { keep_last_space(s); }
}

/// Find the ruby columns with nothing but white space and annotations behind them on the line.
fn mark_line_ends(s: &mut InlineScratch, mut has_content: bool) {
    let mut column = s.rubies.len();
    // A space with no text at all between it and the end of the paragraph is not there.
    let mut at_end = !has_content;
    for item in s.raw.iter().rev() {
        match item {
            Raw::Text(text) => {
                let range = text.start as usize..(text.start + text.len) as usize;
                let text = s.collapsed_buf.get(range).unwrap_or_default();
                let is_visible = text.chars().any(|ch| ch != ' ' && !is_bidi_control_char(ch));
                has_content |= is_visible || (!at_end && text.contains(' '));
                at_end &= !is_visible;
            }
            Raw::Break(..) => (has_content, at_end) = (false, true),
            Raw::Atomic(..) => (has_content, at_end) = (true, false),
            Raw::Ruby(..) => {
                let Some(mark) = column.checked_sub(1).and_then(|index| s.rubies.get_mut(index)) else { return };
                column -= 1;
                mark.ends_line = !has_content;
                at_end &= !mark.has_annotation;
                has_content |= mark.content == BaseContent::Visible || (mark.content == BaseContent::Spaces && !at_end);
                at_end &= mark.content != BaseContent::Visible;
            }
            _ => {}
        }
    }
}

/// The last space of a ruby base stays when the text after the column is on the same line, so
/// it must not hang as it would at the end of an ordinary line.
fn keep_last_space(s: &mut InlineScratch) {
    let Some(Raw::Text(text)) = s.raw.iter_mut().rev().find(|item| matches!(item, Raw::Text(_))) else { return };
    let end = (text.start + text.len) as usize;
    if end != s.collapsed_buf.len() || !s.collapsed_buf.ends_with(' ') { return; }
    s.collapsed_buf.pop();
    s.collapsed_buf.push('\u{A0}');
    text.len += 1;
    text.is_ascii = false;
}

/// Record the boxes of a line's inline elements when the line itself is not kept.
fn keep_inline_pieces(ctx: &mut LayoutCtx<'_>, box_id: BoxId, line: &[LineItem], pieces: &mut Vec<FragmentId>) {
    for item in line {
        if !needs_stand_in(item) {
            continue;
        }
        if let LineItem::InlineBoxDecoration { node_id: Some(node), rect, .. } = item {
            pieces.push(ctx.fragments.alloc_fragment(FragmentInit::new(box_id, Some(*node), *rect)));
        }
    }
}

fn is_br_node(ctx: &LayoutCtx<'_>, node_id: Option<NodeId>) -> bool {
    is_element(ctx, node_id, "br")
}

fn is_element(ctx: &LayoutCtx<'_>, node_id: Option<NodeId>, name: &str) -> bool {
    let Some(doc) = ctx.doc else { return false };
    node_id
        .and_then(|id| doc.element(id))
        .is_some_and(|el| &**doc.tag_name(el) == name)
}

fn inline_cb_owner(ctx: &mut LayoutCtx<'_>, node_id: Option<NodeId>, root_node: Option<NodeId>, fixed: bool, s: &mut InlineScratch) -> Option<NodeId> {
    let doc = ctx.doc?;
    let mut current = node_id.and_then(|id| flat_parent(doc, id));
    while let Some(anc) = current {
        if Some(anc) == root_node { break; }
        current = flat_parent(doc, anc);
        if doc.element(anc).is_none() { continue; }
        // A filter establishes a containing block even when its pixels are unchanged.
        // Relative positioning alone only captures absolutely positioned descendants.
        let owns = doc.with_computed_style(anc, |cv| {
            is_filtered_inline(cv) || (!fixed && is_relative_inline(cv))
        });
        if owns != Some(true) { continue; }
        if !s.relative_owners.contains_key(&anc) {
            let sid = resolve_dom_style(ctx, s, anc)?;
            s.relative_owners.insert(anc, RelativeOwner::new(sid));
        }
        return Some(anc);
    }
    None
}

fn uses_basis(style: &BoxStyle) -> bool {
    style.position == PositionKind::Relative
        || style.margin.iter().any(|value| value.has_percentage())
        || style.padding().iter().any(|value| !matches!(value, LengthPct::Px(_)))
}
fn relative_inline_offset(style: &BoxStyle, basis: f32, block_basis: Option<f32>) -> (f32, f32) {
    if style.position != PositionKind::Relative { return (0.0, 0.0); }
    let [top, right, bottom, left] = style.inset();
    let (left, right) = (left.resolve(Some(basis)), right.resolve(Some(basis)));
    let (top, bottom) = (top.resolve(block_basis), bottom.resolve(block_basis));
    let x = match style.direction { Direction::Ltr => left.or(right.map(|value| -value)), Direction::Rtl => right.map(|value| -value).or(left) }.unwrap_or(0.0);
    let y = top.or(bottom.map(|value| -value)).unwrap_or(0.0);
    (x, y)
}

fn push_bidi_marker(s: &mut InlineScratch, text: &str, style_id: StyleId) {
    if text.is_empty() {
        return;
    }
    let start = s.collapsed_buf.len();
    s.collapsed_buf.push_str(text);
    let len = s.collapsed_buf.len() - start;
    s.raw.push(Raw::Bidi {
        start: u32::try_from(start).unwrap_or(u32::MAX),
        len: u32::try_from(len).unwrap_or(u32::MAX),
        style_id,
    });
}

fn push_bidi_open(s: &mut InlineScratch, open: &'static str, style_id: StyleId) {
    if !open.is_empty() { s.bidi_open.push(open); }
    push_bidi_marker(s, open, style_id);
}

fn push_bidi_close(s: &mut InlineScratch, close: &'static str, style_id: StyleId) {
    if !close.is_empty() { s.bidi_open.pop(); }
    push_bidi_marker(s, close, style_id);
}

fn push_atomic(s: &mut InlineScratch, id: BoxId, owner: Option<NodeId>, base: BaselineShift, shift: (f32, f32)) {
    let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
    s.collapsed_buf.push(ATOMIC_PLACEHOLDER);
    s.raw.push(Raw::Atomic(id, owner, base, offset, shift));
}

/// Reports whether the base ends in a space, if it has any text.
fn push_ruby(ctx: &LayoutCtx<'_>, s: &mut InlineScratch, id: BoxId, owner: Option<NodeId>, base: BaselineShift, keeps_space: bool) -> Option<bool> {
    let ends = crate::fc::ruby::base_text_ends(ctx, id, keeps_space);
    let start = s.collapsed_buf.len();
    s.collapsed_buf.push(ends.first);
    if !ends.single { s.collapsed_buf.push(ends.last); }
    let as_u32 = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    let mark = RubyMark { start: as_u32(start), len: as_u32(s.collapsed_buf.len() - start), keeps_space, content: ends.content, has_annotation: crate::fc::ruby::has_annotation(ctx, id), ends_line: false };
    s.rubies.push(mark);
    s.raw.push(Raw::Ruby(id, owner, base, mark));
    (ends.content != BaseContent::Nothing).then_some(ends.space_after)
}

// A forced break ends the bidi paragraph, and with it every open embedding, override and isolate.
// CSS reopens those after the break, or the rest of the inline box would lose its own direction.
fn push_break(s: &mut InlineScratch, style_id: StyleId, node: Option<NodeId>) {
    s.collapsed_buf.push('\n');
    for open in &s.bidi_open { s.collapsed_buf.push_str(open); }
    s.raw.push(Raw::Break(style_id, node));
}

/// A `<wbr>`: a place where the line may break whatever `white-space` says. It ends the shaping of
/// the text before it, takes no room and has no box.
fn push_break_chance(s: &mut InlineScratch) {
    s.collapsed_buf.push('\u{200B}');
    s.raw.push(Raw::BreakChance);
}

fn note_text_piece(ctx: &LayoutCtx<'_>, s: &mut InlineScratch, id: BoxId, text_box: &BoxNode, raw_text: &str, start: usize) {
    let (Some(node), Some(slice)) = (text_box.node_id, ctx.boxes.text_slice(id, text_box)) else { return };
    let is_spaced = |text: &str| text.starts_with(|ch: char| ch.is_ascii_whitespace());
    // Text after a floated letter starts its line, so its leading space collapses away there.
    // The space still ends the letter's word.
    let lost_space = is_spaced(raw_text) && !is_spaced(&s.collapsed_buf[start..]);
    let is_empty = s.collapsed_buf.len() == start;
    let start = u32::try_from(start).unwrap_or(u32::MAX);
    if !is_empty { s.add_source_offset(start, slice.collapsed_start); }
    s.text_pieces.push(TextPiece {
        node,
        start,
        letter_box: ctx.boxes.first_letter_box(text_box),
        continues_word: slice.continues_word && !lost_space,
    });
}

/// Whether collapsing `text` after a space, or at the start of a line, drops the space it starts
/// with. One before a kept newline goes either way.
fn loses_leading_space(text: &str, white_space: WhiteSpaceMode) -> bool {
    let is_kept = |ch: char| white_space.preserves_newlines() && matches!(ch, '\n' | '\r');
    let rest = text.trim_start_matches(|ch: char| is_collapsible_space(ch) && !is_kept(ch));
    white_space.collapses_spaces() && rest.len() < text.len() && !rest.starts_with(is_kept)
}

#[allow(clippy::too_many_arguments)]
fn push_collapsed_text(
    s: &mut InlineScratch,
    raw_text: &str,
    node_id: Option<NodeId>,
    box_id: Option<BoxId>,
    style_id: StyleId,
    white_space: WhiteSpaceMode,
    seen: &mut bool,
    prior_space: &mut bool,
    offset_x: f32,
    offset_y: f32,
    span_owner: Option<NodeId>,
    base: BaselineShift,
    first_line: Option<BoxId>,
    symbol_marker: bool,
) {
    let start = s.collapsed_buf.len();
    let trims = !*seen || *prior_space;
    let (bidi_only, is_ascii) = collapse_whitespace_into_ascii_flag(
        raw_text,
        white_space,
        trims,
        &mut s.collapsed_buf,
    );
    let end = s.collapsed_buf.len();
    let len = end - start;
    if len > 0 {
        *prior_space = white_space.collapses_spaces() && s.collapsed_buf[start..end].ends_with(' ');
        *seen = true;
        if trims && node_id.is_some() && loses_leading_space(raw_text, white_space) {
            s.add_source_offset(u32::try_from(start).unwrap_or(u32::MAX), 1);
        }
    }
    if len > 0 && !bidi_only {
        if let (None, Some(id)) = (node_id, box_id) {
            s.generated_texts.push((u32::try_from(start).unwrap_or(u32::MAX), id));
        }
        s.raw.push(Raw::Text(RawText {
            node_id,
            start: u32::try_from(start).unwrap_or(u32::MAX),
            len: u32::try_from(len).unwrap_or(u32::MAX),
            style_id,
            is_ascii,
            offset_x,
            offset_y,
            span_owner,
            base,
            first_line,
            symbol_marker,
        }));
    } else if len > 0 {
        s.raw.push(Raw::Bidi {
            start: u32::try_from(start).unwrap_or(u32::MAX),
            len: u32::try_from(len).unwrap_or(u32::MAX),
            style_id,
        });
    } else {
        s.collapsed_buf.truncate(start);
    }
}

/// Collect the nodes on `dom_stack` and all that is in them.
fn collect_direct_dom(
    ctx: &mut LayoutCtx<'_>,
    doc: &wave_dom::Document,
    basis: f32,
    block_basis: Option<f32>,
    mode: WritingMode,
    quirks: bool,
    s: &mut InlineScratch,
) {
    let boxes = ctx.boxes;
    let (mut seen, mut prior_space) = (false, false);
    while let Some(visit) = s.dom_stack.pop() {
        let (nid, parent_style, off_x, off_y, base) = match visit {
            DomVisit::Exit(edge, close, style_id) => {
                push_bidi_close(s, close, style_id);
                s.raw.push(Raw::Edge(edge, false));
                continue;
            }
            DomVisit::Enter(nid, parent, x, y, base) => (nid, parent, x, y, base),
        };
        let Some(links) = doc.links(nid) else { continue };
        let el = (links.kind == NodeKind::Element).then(|| doc.element(nid)).flatten();
        let tag = el.map(|el| doc.tag_name(el));
        let is_break = tag.is_some_and(|tag| &**tag == "br");
        if !is_break {
            first_line_break_before(s, u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX));
        }
        match links.kind {
            NodeKind::Text => {
                if let Some(raw_text) = doc.text(nid) {
                    let original_style = dom_inline_text_style(boxes, s, parent_style);
                    let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
                    let text_style = first_line_style_at(ctx, s, Some(nid), original_style, offset);
                    let white_space = style_by_id(boxes, &s.dom_styles, text_style).white_space;
                    let first_line = first_line_marker(s, offset);
                    let start = s.collapsed_buf.len();
                    push_collapsed_text(s, raw_text, Some(nid), None, text_style, white_space, &mut seen, &mut prior_space, off_x, off_y, None, base, first_line, false);
                    split_first_line_text(s, original_style, start);
                }
            }
            NodeKind::Element => {
                let sid = resolve_dom_style(ctx, s, nid).unwrap_or(parent_style);
                if tag.is_some_and(|tag| &**tag == "br") {
                    first_line_note_break(s, u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX));
                    push_break(s, sid, Some(nid));
                    seen = false;
                    prior_space = false;
                    continue;
                }
                let st = style_by_id(boxes, &s.dom_styles, sid);
                let display = st.display;
                if display == DisplayMode::None || el.is_some_and(|el| crate::box_builder::is_unused_embed(doc, nid, el)) {
                    continue;
                }
                if matches!(st.position, PositionKind::Absolute | PositionKind::Fixed) {
                    continue;
                }
                if tag.is_some_and(|tag| &**tag == "wbr") {
                    push_break_chance(s);
                    continue;
                }
                let offset = u32::try_from(s.collapsed_buf.len()).unwrap_or(u32::MAX);
                let sid = if display == DisplayMode::Inline {
                    first_line_style_at(ctx, s, Some(nid), sid, offset)
                } else {
                    sid
                };
                s.size_use.basis |= uses_basis(style_by_id(boxes, &s.dom_styles, sid));
                let is_li = tag.is_some_and(|tag| &**tag == "li");
                let (display, direction, rx, ry, base, start, end, skip_edges) = {
                    let st = style_by_id(boxes, &s.dom_styles, sid);
                    let metrics = style_font_metrics(&ctx.text.fonts, st);
                    let (rx, ry) = relative_inline_offset(st, basis, block_basis);
                    let (rx, ry) = if mode.is_vertical() { (ry, rx) } else { (rx, ry) };
                    let (cur_x, cur_y) = (off_x + rx, off_y + ry);
                    let skip = is_li && !st.has_inline_edges();
                    let mut extents = leading_extents(&metrics, st);
                    if s.central_baseline {
                        let (over, under) = central_split(extents.over, extents.under);
                        extents.over = over;
                        extents.under = under;
                    }
                    let base = s.alignment.child(base, st.vertical_align, extents, || parent_metrics(&ctx.text.fonts, style_by_id(boxes, &s.dom_styles, parent_style)));
                    let central = s.central_baseline;
                    // An alt-text image is a line box: its height follows line-height.
                    let line_box_height = el.is_some_and(|el| el.ns().is_html()) && tag.is_some_and(|tag| &**tag == "img");
                    let trimmed = crate::fc::text_box::inline_box_metrics(&ctx.text.fonts, st);
                    let (edge_ascent, edge_descent) = if line_box_height {
                        (extents.over, extents.under)
                    } else if let Some((over, under)) = trimmed {
                        (over, under)
                    } else {
                        (metrics.ascent, metrics.descent)
                    };
                    let edge_central = central && trimmed.is_none();
                    let plain = inline_is_plain(ctx, Some(nid), st);
                    let stand_in = inline_needs_stand_in(ctx, Some(nid), st, plain);
                    let counts_up = child_counts_up(&ctx.text.fonts, Some(nid), st, Some(style_by_id(boxes, &s.dom_styles, parent_style)), quirks);
                    let (start, end) = inline_edges(Some(nid), st, basis, cur_x, cur_y, edge_ascent, edge_descent, edge_central);
                    let start = Edge { extents, base, plain, stand_in, counts_up, ..start };
                    let end = Edge { extents, base, plain, stand_in, counts_up, ..end };
                    (st.display, st.direction, rx, ry, base, start, end, skip)
                };
                let _ = display;
                let (cur_x, cur_y) = (off_x + rx, off_y + ry);
                if !skip_edges {
                    let (open, close) = inline_bidi_wrap(Some(doc), Some(nid), direction);
                    s.raw.push(Raw::Edge(start, true));
                    s.dom_stack.push(DomVisit::Exit(end, close, sid));
                    push_bidi_open(s, open, sid);
                }
                push_dom_children_rev(doc, nid, sid, cur_x, cur_y, base, s);
            }
            NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => {}
            NodeKind::Document | NodeKind::ShadowRoot => {}
        }
    }
}

fn resolve_dom_style(ctx: &mut LayoutCtx<'_>, s: &mut InlineScratch, nid: NodeId) -> Option<StyleId> {
    let doc = ctx.doc?;
    let boxes = ctx.boxes;
    let prepared = &mut ctx.cache.prepared;
    doc.with_computed_style(nid, |cv| {
        let key = cv as *const _ as usize;
        if let Some(id) = prepared.computed_style(key) {
            return Some(id);
        }
        if let Some(&id) = s.dom_styles_by_computed.get(&key) {
            return Some(id);
        }
        let style = extract_box_style(cv);
        if let Some(id) = boxes.style_id_for_computed(key) {
            if boxes.style_by_id(id) == &style {
                prepared.remember_computed_style(key, id);
                s.dom_styles_by_computed.insert(key, id);
                return Some(id);
            }
        }
        let id = s.push_dom_style(boxes, style);
        s.dom_styles_by_computed.insert(key, id);
        Some(id)
    })
    .flatten()
}

fn dom_inline_text_style(boxes: &BoxTree, s: &mut InlineScratch, base_style: StyleId) -> StyleId {
    let base = style_by_id(boxes, &s.dom_styles, base_style);
    if base.display == DisplayMode::Inline && base.position == PositionKind::Static && base.float == FloatSide::None {
        return base_style;
    }
    if let Some((_, id)) = s.dom_text_styles.iter().find(|(base, _)| *base == base_style) {
        return *id;
    }
    let mut cloned = base.clone();
    cloned.display = DisplayMode::Inline;
    cloned.position = PositionKind::Static;
    cloned.float = FloatSide::None;
    cloned.vertical_align = VerticalAlign::Baseline;
    let text_box = cloned.text_box().without_trim();
    cloned.keep_inherited_rare();
    cloned.set_text_box(text_box);
    let id = s.push_dom_style(boxes, cloned);
    s.dom_text_styles.push((base_style, id));
    id
}

fn push_dom_children_rev(doc: &wave_dom::Document, parent: NodeId, style: StyleId, off_x: f32, off_y: f32, base: BaselineShift, s: &mut InlineScratch) {
    s.dom_child_buf.clear();
    for_each_flat_child(doc, parent, |child| s.dom_child_buf.push(child));
    for &cid in s.dom_child_buf.iter().rev() {
        s.dom_stack.push(DomVisit::Enter(cid, style, off_x, off_y, base));
    }
}
fn is_bidi_paragraph_sep(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}' | '\u{0085}' | '\u{001C}'..='\u{001E}')
}

fn is_rtl_letter(ch: char) -> bool {
    let code = ch as u32;
    matches!(code, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
        && ch.is_alphabetic()
}

fn first_strong_is_rtl(text: &str) -> Option<bool> {
    let mut isolates = 0usize;
    for ch in text.chars() {
        match ch {
            '\u{2066}'..='\u{2068}' => isolates += 1,
            '\u{2069}' => isolates = isolates.saturating_sub(1),
            _ if isolates > 0 => {}
            '\u{200E}' => return Some(false),
            '\u{061C}' | '\u{200F}' => return Some(true),
            _ if is_rtl_letter(ch) => return Some(true),
            _ if ch.is_alphabetic() => return Some(false),
            _ => {}
        }
    }
    None
}

fn resolve_bidi_paragraph(text: &str, base: u32, tmp: &mut Vec<BidiRun>, out: &mut Vec<BidiRun>) -> bool {
    let rtl = first_strong_is_rtl(text).unwrap_or(false);
    resolve_bidi_runs_known_ascii(text, rtl, text.is_ascii(), tmp);
    for run in tmp.iter().copied() {
        out.push(BidiRun {
            start: run.start.saturating_add(base),
            end: run.end.saturating_add(base),
            level: run.level,
        });
    }
    rtl
}

// A plaintext paragraph's base direction also decides where `text-align: start` puts its lines,
// so each paragraph's start offset and direction are kept for the line plans.
fn resolve_paragraph_bidi(s: &mut InlineScratch, plaintext: bool, base_rtl: bool) {
    let InlineScratch { collapsed_buf, para_bidi, bidi_tmp, para_base, .. } = s;
    para_bidi.clear();
    para_base.clear();
    if collapsed_buf.is_empty() { return; }
    if !plaintext {
        para_base.push((0, base_rtl));
        resolve_bidi_runs_known_ascii(collapsed_buf.as_str(), base_rtl, collapsed_buf.is_ascii(), para_bidi);
        return;
    }
    let (mut start, mut index) = (0usize, 0usize);
    while index < collapsed_buf.len() {
        let Some(ch) = collapsed_buf[index..].chars().next() else { break };
        index += ch.len_utf8();
        if !is_bidi_paragraph_sep(ch) { continue; }
        if ch == '\r' && collapsed_buf[index..].starts_with('\n') { index += 1; }
        let base = u32::try_from(start).unwrap_or(u32::MAX);
        let rtl = resolve_bidi_paragraph(&collapsed_buf[start..index], base, bidi_tmp, para_bidi);
        para_base.push((base, rtl));
        start = index;
    }
    if start < collapsed_buf.len() {
        let base = u32::try_from(start).unwrap_or(u32::MAX);
        let rtl = resolve_bidi_paragraph(&collapsed_buf[start..], base, bidi_tmp, para_bidi);
        para_base.push((base, rtl));
    }
}

fn clip_bidi_runs(global: &[BidiRun], start: usize, end: usize, out: &mut Vec<BidiRun>) {
    out.clear();
    if start >= end { return; }
    if let [run] = global {
        let (rs, re) = (run.start as usize, run.end as usize);
        if rs <= start && end <= re {
            out.push(BidiRun { start: 0, end: u32::try_from(end - start).unwrap_or(u32::MAX), level: run.level });
            return;
        }
    }
    // Runs are in text order and a text item overlaps few of them. Every item of a paragraph asks,
    // so starting from the first run would cost items times runs in mixed-direction text.
    let first = global.partition_point(|run| run.end as usize <= start);
    for run in &global[first..] {
        #[cfg(test)]
        crate::lookup_steps::record();
        let (rs, re) = (run.start as usize, run.end as usize);
        if rs >= end { break; }
        let (a, b) = (rs.max(start) - start, re.min(end) - start);
        if a < b {
            out.push(BidiRun {
                start: u32::try_from(a).unwrap_or(u32::MAX),
                end: u32::try_from(b).unwrap_or(u32::MAX),
                level: run.level,
            });
        }
    }
}

fn bidi_level_at(runs: &[BidiRun], offset: u32) -> u8 {
    let index = runs.partition_point(|run| run.end <= offset);
    runs.get(index).map_or(0, |run| run.level)
}

fn push_bidi_marker_parts(s: &mut InlineScratch, start: u32, len: u32, is_vertical: bool) -> u32 {
    let part_start = u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX);
    let InlineScratch { para_bidi, bidi, parts_pool, .. } = s;
    let end = (start as usize).saturating_add(len as usize);
    clip_bidi_runs(para_bidi.as_slice(), start as usize, end, bidi);
    if bidi.is_empty() {
        parts_pool.push(bidi_part(0, len, 0, is_vertical, start, 0.0, 0.0));
    } else {
        for run in bidi.iter().copied() {
            parts_pool.push(bidi_part(run.start, run.end, run.level, is_vertical, start, 0.0, 0.0));
        }
    }
    part_start
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
fn shape_items(ctx: &mut LayoutCtx<'_>, s: &mut InlineScratch, advance_only: bool, available: Option<f32>, root_plaintext: bool, base_rtl: bool) {
    let boxes = ctx.boxes;
    let doc = ctx.doc;
    let fonts = &ctx.text.fonts;
    resolve_paragraph_bidi(s, root_plaintext, base_rtl);
    // One run per byte at most, so the paragraph's text bounds the glyph buffer: reserve it
    // once instead of growing and copying it run by run.
    s.shaped.glyphs.reserve(s.collapsed_buf.len());
    let choices = &mut ctx.text.font_choices;
    choices.sync(fonts);
    let shaper = &mut ctx.text.shaper;
    let lang = markup5ever::LocalName::from("lang");
    let mut language_cache = LanguageCache::new();
    let (mut carried, mut next_language) = (None, None);
    let mut open_inset = 0.0f32;
    let mut markers = false;
    s.open_edges.clear();
    let raw_len = s.raw.len();
    s.next_break_text.clear();
    s.next_break_text.resize(raw_len, u32::MAX);
    s.prev_break_text.clear();
    s.prev_break_text.resize(raw_len, u32::MAX);
    let (mut prev, mut gap_start) = (u32::MAX, 0usize);
    for index in 0..raw_len {
        s.prev_break_text[index] = prev;
        if takes_part_in_breaking(&s.raw[index]) {
            let at = u32::try_from(index).unwrap_or(u32::MAX);
            s.next_break_text[gap_start..index].fill(at);
            gap_start = index;
            prev = at;
        }
    }
    let mut metrics_memo: FontMetricsMemo = None;
    for ri in 0..s.raw.len() {
        let Some(raw) = s.raw.get(ri).copied() else { continue };
        match raw {
            Raw::Text(text) => {
                markers |= text.symbol_marker;
                let style_index = text.style_id.0 as usize;
                let fallback = if style_index >= boxes.style_count() {
                    s.dom_styles.get(style_index - boxes.style_count()).cloned()
                } else {
                    None
                };
                let style = fallback.as_ref().unwrap_or_else(|| boxes.style_by_id(text.style_id));
                let language = next_language
                    .take()
                    .unwrap_or_else(|| find_language(doc, text.node_id, &lang, &mut language_cache));
                let ja_zh_locale = lang_is_ja_zh_text(language);
                let cfg = LineBreakConfig {
                    word_break: style.word_break,
                    overflow_wrap: style.overflow_wrap,
                    line_break: style.line_break,
                    white_space: style.white_space,
                    ja_zh_locale,
                };
                let boundary_break = if text.symbol_marker {
                    marker_ends_with_break(boxes, s, ri)
                } else {
                    boundary_break_after(s, ri, cfg)
                };
                let next = if boundary_break { None } else { joinable_text(boxes, s, ri) };
                let next = next.map(|next| {
                    let language = find_language(doc, next.node_id, &lang, &mut language_cache);
                    (next, language)
                });
                next_language = next.map(|(_, language)| language);
                let room = available.map(|a| (a - open_inset).max(0.0));
                carried = shape_text(text, style, boxes, fonts, choices, shaper, s, advance_only, room, open_inset, ja_zh_locale, language, boundary_break, carried, next, &mut metrics_memo);
            }
            Raw::Bidi { start, len, style_id } => {
                let is_vertical = style_by_id(boxes, &s.dom_styles, style_id).writing_mode.is_vertical();
                let part_start = push_bidi_marker_parts(s, start, len, is_vertical);
                let part_end = u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX);
                push_text_split(&mut s.items, &mut s.item_advances, &mut s.item_flags, &s.parts_pool, TextAtom {
                    part_start: 0,
                    part_len: 0,
                    trailing_width: 0.0,
                    trailing_space: 0.0,
                    kept_space: 0.0,
                    starts_space: false,
                    visible: false,
                    break_after: false,
                    is_cut: false,
                    mandatory: false,
                    forced_break: false,
                    conditional_hyphen: false,
                    clear: ClearSide::None,
                    break_metrics: (0.0, 0.0),
                    newline: None,
                }, part_start, part_end);
            }
            Raw::Edge(edge, start) => {
                if !edge.is_ruby {
                    if start {
                        let total = edge.width + edge.other_width;
                        s.open_edges.push(total);
                        open_inset += total;
                    } else if let Some(total) = s.open_edges.pop() {
                        open_inset -= total;
                    }
                }
                let index = s.push_edge(edge);
                s.push_item(Item::Edge(index));
                if let Some(owner) = edge.node_id.filter(|_| start).and_then(|node| s.relative_owners.get_mut(&node)) {
                    (owner.offset_y, owner.base) = (edge.offset_y, edge.base);
                }
            }
            Raw::Atomic(id, owner, base, bidi_offset, shift) => s.push_item(Item::Pending(id, owner, base, bidi_offset, shift)),
            Raw::Ruby(id, owner, base, mark) => s.push_item(Item::Pending(id, owner, base, mark.start, (0.0, 0.0))),
            Raw::Float(id, offset_x, offset_y) => s.push_item(Item::PendingFloat(id, offset_x, offset_y)),
            Raw::Oof(id, fixed, owner, offset) => s.push_item(Item::Oof(id, fixed, owner, offset)),
            Raw::OofBlock(id, fixed, owner, offset) => s.push_item(Item::OofBlock(id, fixed, owner, offset)),
            Raw::BreakChance => s.push_item(Item::Text(TextAtom {
                part_start: u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX),
                part_len: 0,
                trailing_width: 0.0,
                trailing_space: 0.0,
                kept_space: 0.0,
                starts_space: false,
                visible: true,
                break_after: true,
                is_cut: false,
                mandatory: false,
                forced_break: false,
                conditional_hyphen: false,
                clear: ClearSide::None,
                break_metrics: (0.0, 0.0),
                newline: None,
            })),
            Raw::Break(style_id, _) | Raw::FirstLineBreak(style_id) => {
                let forced_break = matches!(raw, Raw::FirstLineBreak(_));
                let node = if let Raw::Break(_, node) = raw { node } else { None };
                let part_start = u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX);
                let (ba, bd, clear) = {
                    let st = style_by_id(boxes, &s.dom_styles, style_id);
                    let (a, d, _) = style_metrics(fonts, st);
                    (a, d, st.clear)
                };
                s.push_item(Item::Text(TextAtom {
                    part_start,
                    part_len: 0,
                    trailing_width: 0.0,
                    trailing_space: 0.0,
                    kept_space: 0.0,
                    starts_space: false,
                    visible: false,
                    break_after: false,
                    is_cut: false,
                    mandatory: true,
                    forced_break,
                    conditional_hyphen: false,
                    clear,
                    break_metrics: (ba, bd),
                    newline: node.map(|node| (node, 0)),
                }));
            }
        }
    }
    let trimmed = spacing_trim::apply(s);
    if trimmed || markers {
        s.sync_item_soa();
    }
    s.refresh_pass_flags(base_rtl);
    if s.has_clone { s.refresh_clone_widths(); }
}
pub(crate) fn node_language(
    doc: Option<&wave_dom::Document>,
    node_id: Option<NodeId>,
) -> Option<&str> {
    let mut cache = LanguageCache::new();
    find_language(doc, node_id, &markup5ever::LocalName::from("lang"), &mut cache)
}
/// Answers of the `lang` walk, by the element the walk starts from. Direct-mapped slots
/// that live only for one call of `shape_items`, so a DOM change cannot make them stale.
struct LanguageCache<'a> {
    slots: [Option<(NodeId, Option<&'a str>)>; 8],
    last: Option<(NodeId, Option<&'a str>)>,
}
impl<'a> LanguageCache<'a> {
    fn new() -> Self {
        Self { slots: [None; 8], last: None }
    }
    #[inline]
    fn get(&self, node: NodeId) -> Option<Option<&'a str>> {
        if let Some((last, answer)) = self.last.filter(|(last, _)| *last == node) {
            return Some(answer);
        }
        let (last, answer) = self.slots[node.index() as usize & 7]?;
        (last == node).then_some(answer)
    }
    #[inline]
    fn put(&mut self, node: NodeId, answer: Option<&'a str>) {
        self.last = Some((node, answer));
        self.slots[node.index() as usize & 7] = Some((node, answer));
    }
}
/// The language of `node_id`. Every element the walk passes through gets the same answer.
fn find_language<'a>(
    doc: Option<&'a wave_dom::Document>,
    node_id: Option<NodeId>,
    lang: &markup5ever::LocalName,
    cache: &mut LanguageCache<'a>,
) -> Option<&'a str> {
    let (Some(doc), Some(node)) = (doc, node_id) else { return None };
    let start = if doc.element(node).is_some() {
        node
    } else {
        flat_parent(doc, node)?
    };
    let mut walked = [None; 4];
    let mut count = 0usize;
    let mut node = start;
    let answer = loop {
        if let Some(known) = cache.get(node) {
            break known;
        }
        if let Some(slot) = walked.get_mut(count) {
            *slot = Some(node);
            count += 1;
        }
        if let Some(value) = doc.attr(node, lang) {
            let trimmed = value.trim();
            break (!trimmed.is_empty()).then_some(trimmed);
        }
        match flat_parent(doc, node) {
            Some(parent) => node = parent,
            None => break None,
        }
    };
    // The nearest nodes go in last: the next text is most likely to share one of them.
    for visited in walked.iter().take(count).rev().flatten() {
        cache.put(*visited, answer);
    }
    answer
}
fn lang_is_ja_zh_text(language: Option<&str>) -> bool {
    language.is_some_and(|lang| {
        let bytes = lang.as_bytes();
        bytes.len() >= 2
            && (bytes[..2].eq_ignore_ascii_case(b"ja") || bytes[..2].eq_ignore_ascii_case(b"zh"))
    })
}
fn lang_is_ja_zh(doc: Option<&wave_dom::Document>, node_id: Option<NodeId>) -> bool {
    lang_is_ja_zh_text(node_language(doc, node_id))
}

fn ruby_raw_text(mark: RubyMark) -> RawText {
    RawText {
        node_id: None,
        start: mark.start,
        len: mark.len,
        style_id: StyleId(0),
        is_ascii: false,
        offset_x: 0.0,
        offset_y: 0.0,
        span_owner: None,
        base: BaselineShift::default(),
        first_line: None,
        symbol_marker: false,
    }
}
/// Edges, bidi controls and out-of-flow boxes neither allow nor prevent a break around them.
fn takes_part_in_breaking(item: &Raw) -> bool {
    !matches!(item, Raw::Edge(..) | Raw::Bidi { .. } | Raw::Float(..) | Raw::Oof(..) | Raw::OofBlock(..))
}
fn breaking_text(item: Option<&Raw>) -> Option<RawText> {
    match *item? {
        Raw::Text(text) => Some(text),
        Raw::Ruby(_, _, _, mark) => Some(ruby_raw_text(mark)),
        _ => None,
    }
}
/// The next text item if this one may shape across to it: CSS Text allows that over box edges
/// with no margin, border or padding. White space on either side rules it out before any scan.
fn joinable_text(boxes: &BoxTree, s: &InlineScratch, ri: usize) -> Option<RawText> {
    let Raw::Text(own) = s.raw[ri] else { return None };
    let end = own.start as usize + own.len as usize;
    let (left, right) = (s.collapsed_buf.get(..end)?, s.collapsed_buf.get(end..)?);
    if !left.chars().next_back().is_some_and(joins_across) || !right.chars().next().is_some_and(joins_across) { return None; }
    let opaque = |item: &&Raw| match item {
        Raw::Edge(edge, _) => edge.width != 0.0 || edge.margin != 0.0,
        Raw::Float(..) => false,
        _ => true,
    };
    let Raw::Text(next) = *s.raw[ri + 1..].iter().find(opaque)? else { return None };
    let style = |text: RawText| style_by_id(boxes, &s.dom_styles, text.style_id);
    (next.start as usize == end && shapes_alike(style(own), style(next))).then_some(next)
}
fn shapes_alike(a: &BoxStyle, b: &BoxStyle) -> bool {
    let plain = |s: &BoxStyle| !(s.text_transform_uppercase() || s.text_transform_lowercase() || s.text_transform_capitalize());
    plain(a) && plain(b)
        && a.font_size.to_bits() == b.font_size.to_bits()
        && a.font_style == b.font_style
        && a.letter_spacing().to_bits() == b.letter_spacing().to_bits()
        && a.word_spacing().to_bits() == b.word_spacing().to_bits()
        && (a.font_kerning(), a.font_ligatures(), a.writing_mode) == (b.font_kerning(), b.font_ligatures(), b.writing_mode)
        && a.font_variant_caps() == b.font_variant_caps()
        && a.font_feature_settings() == b.font_feature_settings()
}
fn joins_across(ch: char) -> bool { !ch.is_whitespace() && !is_bidi_control_char(ch) && ch != '\u{00AD}' }
fn piece_context<'a>(input: &mut ShapeInput<'a, '_>, joins: &'a Joins<'a>, params: ShapeRunParams<'_>, font: Option<FontId>) -> ShapeContext<'a> {
    let start = params.source_offset as usize;
    let face = (font, params.options.weight.to_bits(), input.level);
    let before = joins.before
        .filter(|join| start == 0 && join.face == face)
        .and_then(|join| joins.flow.get(join.start..join.start + join.len));
    let at_end = start + params.text.len() == input.source.len();
    let after = if at_end { next_context(input, joins, params, face) } else { None };
    ShapeContext { before: before.unwrap_or(""), after: after.unwrap_or("") }
}
/// The next item's first grapheme, if it interacts with the last one here. The cached verdict
/// comes first, so a pair that does not interact needs no font resolution or bidi search.
fn next_context<'a>(input: &mut ShapeInput<'a, '_>, joins: &'a Joins<'a>, params: ShapeRunParams<'_>, face: JoinFace) -> Option<&'a str> {
    let (next, style, language) = joins.next?;
    let own = edge_grapheme(input.source, false);
    let next_start = next.start as usize;
    let other = edge_grapheme(joins.flow.get(next_start..next_start + next.len as usize)?, true);
    if !input.shaper.graphemes_interact(params, own, other) { return None; }
    let resolved = choose_font(input.font_choices, input.fonts, style.font_choice_key(), style, other, language);
    let (font, weight) = resolved.map_or((None, style.font_weight), |(font, weight)| (Some(font), weight));
    let run = joins.levels.partition_point(|run| run.end <= next.start);
    let level = joins.levels.get(run).map_or(0, |run| run.level);
    if (font, weight.to_bits(), level) != face { return None; }
    let start = input.text_base as usize + input.source.len() - own.len();
    joins.carry.set(Some(JoinSpan { start, len: own.len(), face }));
    Some(other)
}
fn ruby_mark(s: &InlineScratch, start: u32) -> Option<RubyMark> {
    s.rubies.binary_search_by_key(&start, |mark| mark.start).ok().map(|index| s.rubies[index])
}
/// The space a ruby column is laid out in: its line's tab origin and its leading space.
#[inline(never)]
fn ruby_column_space(ctx: &LayoutCtx<'_>, s: &mut InlineScratch, id: BoxId, start: u32, advance: f32, space: &ConstraintSpace) -> Option<Box<ConstraintSpace>> {
    let node = ctx.boxes.get(id).filter(|node| node.kind == BoxKind::Ruby)?;
    let mut space = Box::new(space.clone());
    space.set_tab_origin(space.tab_origin + advance);
    let mark = ruby_mark(s, start);
    space.set_ruby_keeps_space(mark.is_some_and(|mark| mark.keeps_space));
    space.set_ruby_ends_line(mark.is_some_and(|mark| mark.ends_line));
    if let Some(mark) = mark {
        // The column has no element, so it takes the first-line style of the ruby around it.
        let element = node.parent.and_then(|parent| ctx.boxes.get(parent)?.node_id);
        let line_style = first_line_style_at(ctx, s, element, node.style_id, mark.start);
        if line_style != node.style_id {
            let under = style_by_id(ctx.boxes, &s.dom_styles, line_style).ruby_under();
            space.set_ruby_under(Some(under));
        }
    }
    Some(space)
}
/// How far the annotation of column `idx` reaches over the text before and after it. Only text
/// in a font no larger than the base's gives way, and only by its own width.
#[inline(never)]
fn ruby_overhang(ctx: &mut LayoutCtx<'_>, s: &mut InlineScratch, idx: usize, id: BoxId, space: &ConstraintSpace, column_end: f32) -> (f32, f32) {
    let font_size = ctx.boxes.style(id).map_or(0.0, |style| style.font_size);
    let is_text = |item: &Item, pool: &[Part]| matches!(item, Item::Text(text) if text.mandatory || text.parts(pool).iter().any(|part| !part.bidi_only));
    let opaque = |item: &Item, pool: &[Part]| match item {
        Item::Edge(_) | Item::Float(_) | Item::PendingFloat(..) => false,
        Item::Text(_) => is_text(item, pool),
        _ => true,
    };
    let before = ruby_neighbour(s, s.items[..idx].iter().rev().filter(|item| opaque(item, &s.parts_pool)), font_size, true);
    let (start, _) = crate::fc::ruby::overhang(ctx, id, space, before, crate::fc::ruby::Neighbour::default());
    let tabs_end = s.items[idx + 1..].iter().position(|item| matches!(item, Item::Atomic(_) | Item::Pending(..))).map_or(s.items.len(), |at| idx + 1 + at);
    see_tabs(s, idx + 1..tabs_end, column_end - start);
    let mut after = ruby_neighbour(s, s.items[idx + 1..].iter().filter(|item| opaque(item, &s.parts_pool)), font_size, false);
    let mut following = s.items[idx + 1..].iter().filter(|item| opaque(item, &s.parts_pool));
    let next = following.next();
    // A space at the end of the line is not there to reach over.
    if let (Some(Item::Text(text)), true) = (next, following.next().is_none_or(Item::mandatory)) {
        after.run = (after.run - text.trailing_width).max(0.0);
        after.blank = after.blank.min(after.run);
    }
    if before.run <= 0.0 && after.run <= 0.0 { return (0.0, 0.0); }
    let (start, end) = crate::fc::ruby::overhang(ctx, id, space, before, after);
    if end > 0.0 { fix_tabs(s, idx + 1..tabs_end); }
    (start, end)
}
/// Move `advance` past the items in `range` and note the width each tab has there.
fn see_tabs(s: &mut InlineScratch, range: std::ops::Range<usize>, mut advance: f32) -> f32 {
    for item in &s.items[range] {
        let Item::Text(text) = item else {
            advance += item.width(advance, &s.parts_pool, &s.atomics_pool, &s.edges_pool);
            continue;
        };
        let parts = text.part_start as usize..text.part_start as usize + text.part_len as usize;
        for part in &mut s.parts_pool[parts] {
            let width = part.width(advance);
            if let Some(tab) = &mut part.tab { tab.seen = width; }
            advance += width;
        }
    }
    advance
}
fn fix_tabs(s: &mut InlineScratch, range: std::ops::Range<usize>) {
    for item in &s.items[range] {
        let Item::Text(text) = item else { continue };
        let parts = text.part_start as usize..text.part_start as usize + text.part_len as usize;
        for tab in s.parts_pool[parts].iter_mut().filter_map(|part| part.tab.as_mut()) { tab.fixed = true; }
    }
}
/// The text next to a ruby column. `items` runs outwards from the column and starts with the
/// item beside it. Text in a font larger than the base's never gives way.
fn ruby_neighbour<'a>(s: &InlineScratch, items: impl Iterator<Item = &'a Item>, font_size: f32, before: bool) -> crate::fc::ruby::Neighbour {
    let mut found = crate::fc::ruby::Neighbour::default();
    let mut blank_open = true;
    for item in items {
        let text = match item {
            Item::Text(text) => text,
            // The annotation of the column before may already reach over the same room.
            Item::Atomic(index) if before && blank_open => {
                if let Some(atom) = s.atomics_pool.get(*index as usize) {
                    found.blank = (found.blank - atom.over_end).max(0.0);
                }
                break;
            }
            _ => break,
        };
        let parts = text.parts(&s.parts_pool);
        let mut parts: Vec<&Part> = parts.iter().filter(|part| !part.bidi_only).collect();
        if before { parts.reverse(); }
        if parts.first().is_none_or(|part| part.run.font_size_px > font_size) { break; }
        found.run += text.width(0.0, &s.parts_pool);
        for part in parts {
            if !blank_open { break; }
            blank_open = add_blank_room(s, part, before, &mut found.blank);
        }
    }
    found
}
/// Add the blank room at the end of `part` that faces the column, and report whether more text
/// behind it can add to it: spaces do, and the blank half of a fullwidth bracket is the last.
fn add_blank_room(s: &InlineScratch, part: &Part, before: bool, blank: &mut f32) -> bool {
    let glyphs = s.shaped.glyphs_for_run(&part.run);
    let mut index = 0;
    while index < glyphs.len() {
        let glyph = &glyphs[if before != part.run.is_rtl { glyphs.len() - 1 - index } else { index }];
        let at = (part.text_base as usize).saturating_add(glyph.cluster as usize);
        let ch = s.collapsed_buf.get(at..).and_then(|rest| rest.chars().next()).unwrap_or('\u{FFFC}');
        let advance = match part.tab {
            Some(tab) => tab.seen,
            None if part.run.is_vertical => glyph.y_advance.abs(),
            None => glyph.x_advance,
        };
        if !ch.is_whitespace() {
            let em = part.run.font_size_px;
            if is_fullwidth_bracket(ch, before) && advance > em * 0.75 {
                *blank += advance * 0.5;
            } else if matches!(ch, '\u{B7}' | '\u{30FB}') {
                *blank += em * 0.25;
            }
            return false;
        }
        *blank += advance;
        index += 1;
    }
    true
}
/// Fullwidth brackets whose blank half is on the side after them (`closing`) or before them.
fn is_fullwidth_bracket(ch: char, closing: bool) -> bool {
    match ch {
        '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301B}' => (u32::from(ch) % 2 == 1) == closing,
        '\u{FF08}' | '\u{FF3B}' | '\u{FF5B}' | '\u{FF5F}' | '\u{301D}' => !closing,
        '\u{FF09}' | '\u{FF3D}' | '\u{FF5D}' | '\u{FF60}' | '\u{301E}' | '\u{301F}' => closing,
        _ => false,
    }
}
#[inline(never)]
fn apply_ruby_overhang(ctx: &mut LayoutCtx<'_>, fragment: FragmentId, atom: &mut Atomic, start: f32, end: f32, vertical: bool) {
    let total = start + end;
    if total <= 0.0 { return; }
    if let Some(column) = ctx.fragments.get_mut(fragment) {
        let inline = if vertical { &mut column.border_rect.height } else { &mut column.border_rect.width };
        *inline = (*inline - total).max(0.0);
    }
    let children: Vec<FragmentId> = ctx.fragments.children(fragment).collect();
    for child in children {
        let Some(child) = ctx.fragments.get_mut(child) else { continue };
        if vertical { child.border_rect.y -= start; } else { child.border_rect.x -= start; }
    }
    atom.inline = (atom.inline - total).max(0.0);
    let inline = if vertical { &mut atom.size.height } else { &mut atom.size.width };
    *inline = (*inline - total).max(0.0);
}
fn ruby_break_after(s: &InlineScratch, mark: Option<RubyMark>, cfg: LineBreakConfig) -> bool {
    if !cfg.white_space.allows_wrap() {
        return false;
    }
    let Some(mark) = mark else { return false };
    let end = (mark.start + mark.len) as usize;
    let (Some(base), Some(rest)) = (s.collapsed_buf.get(mark.start as usize..end), s.collapsed_buf.get(end..)) else {
        return false;
    };
    let is_empty = |mark: RubyMark| mark.content == BaseContent::Nothing;
    let first = if is_empty(mark) { Some(AFTER_EMPTY_BASE) } else { base.chars().next_back() };
    let Some(first) = first else {
        return false;
    };
    let mut probe = String::with_capacity(16);
    probe.push(first);
    let mut following = rest.char_indices().filter(|&(_, ch)| !is_bidi_control_char(ch)).take(2);
    if let Some((at, ch)) = following.next() {
        let next = u32::try_from(end + at).ok().and_then(|start| ruby_mark(s, start));
        probe.push(if next.is_some_and(is_empty) { BEFORE_EMPTY_BASE } else { ch });
    }
    probe.extend(following.map(|(_, ch)| ch));
    let boundary = first.len_utf8();
    let mut breaks = Vec::new();
    line_break_opportunities_configured(&probe, probe.is_ascii(), cfg, &mut breaks);
    breaks
        .iter()
        .any(|b| b.byte_offset as usize == boundary && !b.mandatory && !b.soft_hyphen)
}
/// Stand-ins for a ruby base without content: a line breaks before it as before an opening mark,
/// and never right after it.
const BEFORE_EMPTY_BASE: char = '(';
const AFTER_EMPTY_BASE: char = '\u{2060}';
/// Whether the text at `ri` is all that a ruby holds after its last annotation.
fn is_ruby_tail(raw: &[Raw], ri: usize) -> bool {
    let ends_ruby = raw[ri + 1..]
        .iter()
        .take_while(|item| !takes_part_in_breaking(item))
        .any(|item| matches!(item, Raw::Edge(edge, false) if edge.is_ruby));
    let starts_ruby = |item: &&Raw| matches!(item, Raw::Edge(edge, true) if edge.is_ruby);
    let before = raw[..ri].iter().rev().find(|item| takes_part_in_breaking(item) || starts_ruby(item));
    ends_ruby && matches!(before, Some(Raw::Ruby(..) | Raw::Edge(..)))
}
/// A symbol marker inside the item is a box of its own, so the line may break after it. Its own
/// style never wraps, so the content behind it says whether lines do.
fn marker_ends_with_break(boxes: &BoxTree, s: &InlineScratch, marker: usize) -> bool {
    let next = s.raw[marker + 1..].iter().find(|item| takes_part_in_breaking(item));
    let Some(Raw::Text(text)) = next else { return true };
    style_by_id(boxes, &s.dom_styles, text.style_id).white_space.allows_wrap()
}
fn boundary_break_after(s: &mut InlineScratch, ri: usize, cfg: LineBreakConfig) -> bool {
    let InlineScratch {
        raw,
        collapsed_buf,
        next_break_text,
        prev_break_text,
        probe,
        probe_breaks,
        ..
    } = s;
    if !cfg.white_space.allows_wrap() { return false; }
    let Some(Raw::Text(text)) = raw.get(ri).copied() else { return false };
    let start = text.start as usize;
    let end = start.saturating_add(text.len as usize).min(collapsed_buf.len());
    let source = &collapsed_buf[start..end];
    if source.is_empty() { return false; }
    // A line may break before a box on it whatever character comes first, even a no-break space.
    let after_at = next_break_text.get(ri).copied().unwrap_or(u32::MAX);
    let after = usize::try_from(after_at).ok().and_then(|index| raw.get(index));
    if matches!(after, Some(Raw::Atomic(..))) { return true; }
    let Some(next) = breaking_text(after) else {
        return source.chars().next_back().is_some_and(|c| matches!(c, ' ' | '\t'));
    };
    let next_start = next.start as usize;
    let next_end = next_start.saturating_add(next.len as usize).min(collapsed_buf.len());
    let next_source = &collapsed_buf[next_start..next_end];
    if next_source.is_empty() {
        return source.chars().next_back().is_some_and(|c| matches!(c, ' ' | '\t'));
    }
    probe.clear();
    let mut tail_chars = source.chars().rev();
    let last_ch = tail_chars.next();
    let prev_ch = tail_chars.next().or_else(|| {
        let prev_at = prev_break_text.get(ri).copied().unwrap_or(u32::MAX);
        let prev = usize::try_from(prev_at).ok().and_then(|index| raw.get(index));
        let prev = breaking_text(prev)?;
        let ps = prev.start as usize;
        let pe = ps.saturating_add(prev.len as usize).min(collapsed_buf.len());
        collapsed_buf[ps..pe].chars().next_back()
    });
    if let Some(ch) = prev_ch { probe.push(ch); }
    // White space alone at the end of a ruby breaks like a letter.
    let is_tail = source.chars().all(|ch| ch == ' ') && is_ruby_tail(raw.as_slice(), ri);
    if let Some(ch) = last_ch { probe.push(if is_tail { 'a' } else { ch }); }
    let boundary = probe.len();
    if matches!(after, Some(Raw::Ruby(_, _, _, mark)) if mark.content == BaseContent::Nothing) {
        probe.push(BEFORE_EMPTY_BASE);
    } else {
        probe.extend(next_source.chars().take(2));
    }
    probe_breaks.clear();
    let ascii = probe.is_ascii();
    line_break_opportunities_configured(probe.as_str(), ascii, cfg, probe_breaks);
    probe_breaks.iter().any(|b| b.byte_offset as usize == boundary && !b.mandatory && !b.soft_hyphen)
}

/// Advance of an inside disclosure triangle, which only the font size sets.
const DISCLOSURE_ADVANCE: f32 = 1.06;

/// Advance of an inside `disc`, `circle` or `square` marker, which no font's glyphs set: the
/// glyph sits at the start of a box sized from the font ascent and the font size.
fn symbol_marker_advance(ascent: f32, font_size: f32) -> f32 {
    let ascent = ascent.round() as i32;
    let symbol = (ascent * 2 / 3 + 1) / 2 + 2;
    (symbol - 1) as f32 + font_size
}

/// Give a symbol marker text run that advance. The whitespace after the glyph, which is the last
/// glyph of a left-to-right run and the first of a right-to-left one, takes up the difference.
fn apply_symbol_marker_advance(parts: &mut [Part], glyphs: &mut [ShapedGlyph], advance: f32) {
    let total: f32 = parts.iter().map(|part| part.run.advance).sum();
    let delta = advance - total;
    let Some(part) = parts.last_mut() else { return };
    part.run.advance += delta;
    let start = part.run.glyph_start as usize;
    let end = start.saturating_add(part.run.glyph_len as usize);
    let Some(span) = glyphs.get_mut(start..end) else { return };
    let index = if part.run.is_rtl { 0 } else { span.len().saturating_sub(1) };
    if let Some(glyph) = span.get_mut(index) {
        if part.run.is_vertical {
            glyph.y_advance += delta;
        } else {
            glyph.x_advance += delta;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn shape_text(
    text: RawText,
    style: &BoxStyle,
    boxes: &BoxTree,
    fonts: &wave_text::fonts::FontRegistry,
    choices: &mut FontChoices,
    shaper: &mut wave_text::shape::Shaper,
    s: &mut InlineScratch,
    advance_only: bool,
    available: Option<f32>,
    open_inset: f32,
    ja_zh_locale: bool,
    language: Option<&str>,
    boundary_break: bool,
    before: Option<JoinSpan>,
    next: Option<(RawText, Option<&str>)>,
    metrics_memo: &mut FontMetricsMemo,
) -> Option<JoinSpan> {
    let source_start = text.start as usize;
    let source_end = source_start + text.len as usize;
    let font_generation = fonts.generation();
    let font_key = style.font_choice_key();
    let is_vertical = style.writing_mode.is_vertical();
    let continues_word = s.text_piece(text.node_id, text.start).is_some_and(|piece| piece.continues_word);
    let source_offset = s.source_offset(text.start);
    let features = shape_features_for(style);
    let mut font_data_memo: FontDataMemo<'_> = None;
    let InlineScratch { collapsed_buf, bidi, para_bidi, breaks, parts_pool, shaped, items, item_advances, item_flags, dom_styles, size_use, breakable, .. } = s;
    let source = collapsed_buf.get(source_start..source_end).unwrap_or("");
    clip_bidi_runs(para_bidi.as_slice(), source_start, source_end, bidi);
    let joins = if before.is_some() || next.is_some() {
        let next = next.map(|(item, language)| (item, style_by_id(boxes, dom_styles.as_slice(), item.style_id), language));
        Some(Joins { flow: collapsed_buf.as_str(), levels: para_bidi.as_slice(), before, next, carry: Cell::new(None) })
    } else {
        None
    };
    let cfg = LineBreakConfig {
        word_break: style.word_break,
        overflow_wrap: style.overflow_wrap,
        line_break: style.line_break,
        white_space: style.white_space,
        ja_zh_locale,
    };
    line_break_opportunities_configured(source, text.is_ascii, cfg, breaks);
    if style.hyphens_none() && !text.is_ascii {
        breaks.retain(|found| !found.soft_hyphen);
    }
    let final_mandatory = source.as_bytes().last().is_some_and(|&b| b == b'\n')
        || (!text.is_ascii && source.chars().next_back().is_some_and(mandatory_char));
    breaks.push(BreakOpportunity::new(
        u32::try_from(source.len()).unwrap_or(u32::MAX),
        final_mandatory,
    ));
    let last_break_index = breaks.len() - 1;
    let mut start = 0usize;
    let mut bidi_idx = 0usize;
    let single_level = match bidi.as_slice() {
        [only] => Some(only.level),
        _ => None,
    };
    let base_level = if style.direction == Direction::Rtl { 1u8 } else { 0u8 };
    for (br_idx, br) in breaks.iter().copied().enumerate() {
        let is_sentinel = br_idx == last_break_index;
        let text_break_after = if is_sentinel {
            (style.white_space.allows_wrap() || text.symbol_marker) && !br.mandatory && boundary_break
        } else {
            style.white_space.allows_wrap() && !br.mandatory && !br.soft_hyphen
        };
        let end = usize::try_from(br.byte_offset).unwrap_or(source.len());
        if end < start { continue; }
        let Some(head) = source.get(..end) else { continue };
        let mut visible_end = end;
        if br.mandatory {
            visible_end = head.char_indices().next_back().map_or(end, |(offset, _)| offset);
        }
        let soft_hyphen = br.soft_hyphen
            && visible_end >= 2
            && head.as_bytes().get(visible_end - 2..visible_end) == Some(&b"\xC2\xAD"[..]);
        if soft_hyphen {
            visible_end -= 2;
        }
        let trim = if style.white_space.collapses_spaces()
            || (style.white_space.allows_wrap()
                && (style.white_space != WhiteSpaceMode::BreakSpaces || !advance_only))
        {
            trim_end_ws_len(head.get(..visible_end).unwrap_or(head))
        } else {
            visible_end
        };
        let is_kept = style.white_space == WhiteSpaceMode::PreWrap;
        // Kept spaces before a newline are part of the line, unless its word was cut.
        let mut hangs = !(is_kept && br.mandatory);
        let mut part_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
        let shaped_runs_mark = shaped.runs.len();
        let mut trailing = 0.0;
        macro_rules! make_input {
            ($level:expr) => {
                ShapeInput {
                    source,
                    node_id: text.node_id,
                    style,
                    features: &features,
                    font_key,
                    level: $level,
                    trim,
                    fonts,
                    font_choices: &mut *choices,
                    font_generation,
                    is_vertical,
                    metrics_memo: &mut *metrics_memo,
                    font_data_memo: &mut font_data_memo,
                    shaper: &mut *shaper,
                    out: &mut *shaped,
                    parts_pool: &mut *parts_pool,
                    trailing: &mut trailing,
                    advance_only,
                    text_base: text.start,
                    offset_x: text.offset_x,
                    offset_y: text.offset_y,
                    span_owner: text.span_owner,
                    language,
                    base: text.base,
                    joins: joins.as_ref(),
                    continues_word,
                    first_line: text.first_line,
                }
            };
        }
        if let Some(level) = single_level {
            if start < visible_end {
                let mut input = make_input!(level);
                shape_range_with_bidi(&mut input, start, visible_end);
            }
        } else {
            while let Some(run) = bidi.get(bidi_idx) {
                if usize::try_from(run.end).unwrap_or(source.len()) > start { break; }
                bidi_idx += 1;
            }
            let mut cur = bidi_idx;
            while let Some(&run) = bidi.get(cur) {
                let run_start = usize::try_from(run.start).unwrap_or(0);
                if run_start >= visible_end { break; }
                let a = run_start.max(start);
                let b = usize::try_from(run.end).unwrap_or(source.len()).min(visible_end);
                if a < b {
                    let mut input = make_input!(run.level);
                    shape_range_with_bidi(&mut input, a, b);
                }
                cur += 1;
            }
        }
        let mut segment = head.get(start..visible_end).unwrap_or("");
        let segment_chars = if style.overflow_wrap == OverflowWrap::Normal { 0 } else { segment.chars().count() };
        let produced = parts_pool.get(part_start as usize..).unwrap_or(&[]);
        let total_advance: f32 = produced.iter().map(|part| part.run.advance).sum();
        // A collapsible space at the end of a line takes no advance, so the word before it is
        // measured without that space.
        let word_end = trim.max(start);
        let word_advance = (total_advance - trailing).max(0.0);
        let split_overflow = match style.overflow_wrap {
            OverflowWrap::Anywhere => available.map_or(advance_only, |avail| word_advance > avail),
            OverflowWrap::BreakWord => available.is_some_and(|avail| word_advance > avail),
            OverflowWrap::Normal => false,
        };
        if style.overflow_wrap != OverflowWrap::Normal && segment_chars > 1 {
            size_use.widest_word = size_use.widest_word.max(word_advance + open_inset);
            size_use.split |= split_overflow;
            if style.overflow_wrap == OverflowWrap::Anywhere && !split_overflow && style.white_space.allows_wrap() {
                let clusters = Clusters::of(produced, &shaped.glyphs);
                breakable.push((u32::try_from(items.len()).unwrap_or(u32::MAX), clusters));
            }
        }
        if split_overflow
            && segment_chars > 1
            && !segment.chars().all(char::is_whitespace)
        {
            let mut pieces = WordPieces::new(if advance_only { Vec::new() } else { produced.to_vec() });
            parts_pool.truncate(part_start as usize);
            shaped.runs.truncate(shaped_runs_mark);
            let mut run_idx = 0usize;
            let boundaries = grapheme_boundaries(head.get(start..word_end).unwrap_or(""));
            let last_piece = boundaries.len().saturating_sub(2);
            for (piece_index, window) in boundaries.windows(2).enumerate() {
                let char_start = start + window[0] as usize;
                let char_end = start + window[1] as usize;
                let attach_trailing = piece_index == last_piece && !br.mandatory;
                let slice_end = if attach_trailing { visible_end } else { char_end };
                let level = if let Some(level) = single_level {
                    level
                } else {
                    run_level_at(bidi, &mut run_idx, char_start, source.len(), base_level)
                };
                let piece_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
                let mut piece_trailing = 0.0f32;
                let piece_trim = if attach_trailing { trim } else { slice_end };
                if advance_only {
                    let mut input = make_input!(level);
                    input.trim = piece_trim;
                    input.trailing = &mut piece_trailing;
                    shape_range_with_bidi(&mut input, char_start, slice_end);
                } else {
                    let piece = word_pieces::Piece { start: char_start, word_end: char_end, trim: piece_trim, end: slice_end };
                    piece_trailing = pieces.push(piece, &shaped.glyphs, parts_pool);
                }
                let piece_end = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
                let piece_text = head.get(char_start..char_end).unwrap_or("");
                let visible = content(piece_text, style.white_space);
                let breaks_after_word = !br.mandatory && (!is_sentinel || boundary_break);
                push_text_split(items, item_advances, item_flags, parts_pool.as_slice(), TextAtom {
                    part_start: 0,
                    part_len: 0,
                    trailing_width: if attach_trailing && hangs && style.white_space != WhiteSpaceMode::BreakSpaces { piece_trailing } else { 0.0 },
                    trailing_space: if attach_trailing { piece_trailing } else { 0.0 },
                    kept_space: if attach_trailing && is_kept { piece_trailing } else { 0.0 },
                    starts_space: piece_text.chars().next().is_some_and(is_collapsible_space),
                    visible,
                    break_after: style.white_space.allows_wrap() && (char_end < word_end || breaks_after_word),
                    is_cut: char_end < word_end || !breaks_after_word,
                    mandatory: false,
                    forced_break: false,
                    conditional_hyphen: false,
                    clear: ClearSide::None,
                    break_metrics: (0.0, 0.0),
                    newline: None,
                }, piece_start, piece_end);
            }
            if !br.mandatory {
                start = end;
                continue;
            }
            // The newline after the word still needs its own item. Without one the text behind it
            // would go on in the same line.
            hangs = true;
            start = word_end;
            segment = head.get(start..visible_end).unwrap_or("");
            part_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
            trailing = 0.0;
            if word_end < visible_end {
                let level = single_level.unwrap_or_else(|| run_level_at(bidi, &mut run_idx, word_end, source.len(), base_level));
                let mut input = make_input!(level);
                input.trim = word_end;
                shape_range_with_bidi(&mut input, word_end, visible_end);
            }
        }
        if text.symbol_marker {
            let is_disclosure = matches!(style.list_style_type(), ListStyleType::DisclosureOpen | ListStyleType::DisclosureClosed);
            let advance = if is_disclosure {
                style.font_size * DISCLOSURE_ADVANCE
            } else {
                symbol_marker_advance(style_font_box(fonts, style).0, style.font_size)
            };
            if let Some(marked) = parts_pool.get_mut(part_start as usize..) {
                apply_symbol_marker_advance(marked, &mut shaped.glyphs, advance);
            }
            // A symbol marker's line box comes from its own font, never the fallback that draws it.
            let (ascent, descent, line_height) = style_metrics(fonts, style);
            if let Some(marked) = parts_pool.get_mut(part_start as usize..) {
                for part in marked {
                    part.ascent = ascent;
                    part.descent = descent;
                    part.line_height = line_height;
                }
            }
        }
        if visible_end > start || br.mandatory {
            let visible = visible_end > start
                && content(segment, style.white_space);
            let break_metrics = if br.mandatory {
                let (a, d, _) = style_metrics(fonts, style);
                (a, d)
            } else {
                (0.0, 0.0)
            };
            let break_spaces = style.white_space == WhiteSpaceMode::BreakSpaces;
            let part_end = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
            push_text_split(items, item_advances, item_flags, parts_pool.as_slice(), TextAtom {
                part_start: 0,
                part_len: 0,
                trailing_width: if hangs && !break_spaces { trailing } else { 0.0 },
                trailing_space: trailing,
                kept_space: if is_kept { trailing } else { 0.0 },
                starts_space: segment.chars().next().is_some_and(is_collapsible_space),
                visible,
                break_after: text_break_after,
                is_cut: false,
                mandatory: br.mandatory,
                forced_break: false,
                conditional_hyphen: false,
                clear: ClearSide::None,
                break_metrics,
                newline: text.node_id.filter(|_| br.mandatory).map(|node| (node, source_offset.saturating_add(u32::try_from(visible_end).unwrap_or(u32::MAX)))),
            }, part_start, part_end);
        }
        if soft_hyphen {
            let hyphen_part_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
            let level = single_level.unwrap_or(base_level);
            if let Some((font, weight)) = choose_font(choices, fonts, font_key, style, "-", language) {
                let (bytes, face) = fonts.font_data(font).unwrap_or((&[], 0));
                let params = ShapeRunParams {
                    font_id: FontId::index(font),
                    font_generation,
                    font_bytes: bytes,
                    font_blob: fonts.font_blob(font).map(|(blob, _)| blob),
                    face_index: face,
                    font_size_px: style.font_size,
                    text: "-",
                    source_offset: u32::try_from(visible_end).unwrap_or(0),
                    is_rtl: level & 1 == 1,
                    is_vertical,
                    letter_spacing: style.letter_spacing(),
                    word_spacing: style.word_spacing(),
                    options: shape_options(style, weight),
                };
                let run = shaper.shape_hyphen_with_features(params, &features, shaped);
                let (ascent, descent, line_height) = part_metrics_memo(fonts, Some(font), style, metrics_memo);
                parts_pool.push(Part {
                    run,
                    node_id: text.node_id,
                    level,
                    tab: None,
                    trailing_start: u16::MAX,
                    trailing_len: 0,
                    trailing_width: 0.0,
                    line_height,
                    ascent,
                    descent,
                    base: text.base,
                    offset_x: text.offset_x,
                    offset_y: text.offset_y,
                    soft_hyphen: true,
                    text_base: text.start,
                    span_owner: text.span_owner,
                    bidi_only: false,
                    hidden: style.visibility_hidden(),
                    first_line: text.first_line,
                    spacing_trim: false,
                    trim_leading: 0.0,
                    trim_trailing: 0.0,
                });
            }
            let hyphen_part_end = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
            push_text_split(items, item_advances, item_flags, parts_pool.as_slice(), TextAtom {
                part_start: 0,
                part_len: 0,
                trailing_width: 0.0,
                trailing_space: 0.0,
                kept_space: 0.0,
                starts_space: false,
                visible: false,
                break_after: style.white_space.allows_wrap() && !br.mandatory,
                is_cut: false,
                mandatory: false,
                forced_break: false,
                conditional_hyphen: true,
                clear: ClearSide::None,
                break_metrics: (0.0, 0.0),
                newline: None,
            }, hyphen_part_start, hyphen_part_end);
        }
        start = end;
    }
    joins.and_then(|joins| joins.carry.get())
}
#[inline]
fn run_level_at(bidi: &[BidiRun], run_idx: &mut usize, offset: usize, source_len: usize, base_level: u8) -> u8 {
    while let Some(run) = bidi.get(*run_idx) {
        if *run_idx + 1 >= bidi.len() || usize::try_from(run.end).unwrap_or(source_len) > offset { break; }
        *run_idx += 1;
    }
    bidi.get(*run_idx).map_or(base_level, |run| run.level)
}
fn shape_options(style: &BoxStyle, weight: f32) -> ShapeRunOptions {
    ShapeRunOptions {
        weight,
        optical_size: true,
        kerning: style.font_kerning(),
        ligatures: style.font_ligatures(),
    }
}
fn part_metrics(
    fonts: &wave_text::fonts::FontRegistry,
    font: Option<FontId>,
    style: &BoxStyle,
) -> (f32, f32, f32) {
    let BoxExtents { over, under, line_height } = leading_extents(&rounded_metrics(fonts, font, style.font_size), style);
    (over, under, line_height)
}
/// The font, size and line height of the last metrics asked for in one `shape_items` call,
/// with the extents they give that style.
type FontMetricsMemo = Option<(u32, u32, u32, f32, f32, f32)>;
/// The font the last piece of one `shape_text` call shaped with, as the font fields of its
/// shaping parameters.
type FontDataMemo<'a> = Option<(Option<FontId>, ShapeRunParams<'a>)>;
/// `part_metrics` of a word, with the font metrics remembered for the rest of the call.
#[inline]
fn part_metrics_memo(
    fonts: &wave_text::fonts::FontRegistry,
    font: Option<FontId>,
    style: &BoxStyle,
    memo: &mut FontMetricsMemo,
) -> (f32, f32, f32) {
    let key = (font.map_or(u32::MAX, FontId::index), style.font_size.to_bits(), style.line_height.map_or(u32::MAX, f32::to_bits));
    if let Some((id, size, height, over, under, line_height)) = *memo {
        if (id, size, height) == key {
            return (over, under, line_height);
        }
    }
    let metrics = rounded_metrics(fonts, font, style.font_size);
    let BoxExtents { over, under, line_height } = leading_extents(&metrics, style);
    *memo = Some((key.0, key.1, key.2, over, under, line_height));
    (over, under, line_height)
}
pub(crate) fn leading_extents(metrics: &wave_text::fonts::FontMetrics, style: &BoxStyle) -> BoxExtents {
    let (ascent, descent) = (metrics.ascent, metrics.descent);
    let normal = (ascent + descent + metrics.line_gap.round()).max(0.0);
    let line_height = style.line_height.unwrap_or(normal);
    let lead = ((line_height - (ascent + descent)) * 0.5).floor();
    let over = ascent + lead;
    BoxExtents { over, under: line_height - over, line_height }
}
/// The characters CSS collapses. NBSP and the other Unicode spaces are ordinary glyphs.
fn is_collapsible_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{000C}')
}
#[inline]
fn trim_end_ws_len(s: &str) -> usize {
    s.trim_end_matches(is_collapsible_space).len()
}
fn shape_range_with_bidi(input: &mut ShapeInput<'_, '_>, start: usize, end: usize) {
    let has_control = input
        .source
        .get(start..end)
        .is_some_and(|slice| !slice.is_ascii() && slice.chars().any(is_bidi_control_char));
    if !has_control {
        shape_range(input, start, end);
        return;
    }
    let mut cursor = start;
    while cursor < end {
        let Some(ch) = input.source.get(cursor..end).and_then(|rest| rest.chars().next()) else {
            break;
        };
        if is_bidi_control_char(ch) {
            let seg_end = cursor + ch.len_utf8();
            let part = bidi_part(
                u32::try_from(cursor).unwrap_or(u32::MAX),
                u32::try_from(seg_end).unwrap_or(u32::MAX),
                input.level,
                input.is_vertical,
                input.text_base,
                input.offset_x,
                input.offset_y,
            );
            input.parts_pool.push(part);
            cursor = seg_end;
            continue;
        }
        let mut next = cursor + ch.len_utf8();
        while next < end {
            let Some(next_ch) = input.source.get(next..end).and_then(|rest| rest.chars().next()) else {
                break;
            };
            if is_bidi_control_char(next_ch) {
                break;
            }
            next += next_ch.len_utf8();
        }
        shape_range(input, cursor, next);
        cursor = next;
    }
}

fn shape_range(input: &mut ShapeInput<'_, '_>, start: usize, end: usize) {
    if input.style.white_space.collapses_spaces() {
        shape_piece(input, start, end, None);
        return;
    }
    let mut cursor = start;
    while cursor < end {
        let Some(rest) = input.source.get(cursor..end) else { break };
        if let Some(tab) = rest.find('\t') {
            let stop = cursor + tab;
            if stop > cursor {
                shape_piece(input, cursor, stop, None);
            }
            let count = input.parts_pool.len();
            shape_piece(
                input,
                stop,
                stop + 1,
                Some(Tab {
                    space: 0.0,
                    size: input.style.tab_size(),
                    length: input.style.tab_size_is_length(),
                    seen: 0.0,
                    fixed: false,
                }),
            );
            if input.parts_pool.len() > count {
                set_tab_space(input.parts_pool, count);
            }
            cursor = stop + 1;
        } else {
            shape_piece(input, cursor, end, None);
            break;
        }
    }
}
fn set_tab_space(parts: &mut [Part], index: usize) { if let Some(part) = parts.get_mut(index) { if let Some(tab) = part.tab.as_mut() { tab.space = part.run.advance; } } }
fn previous_is_word_boundary(input: &ShapeInput<'_, '_>, start: usize) -> bool {
    let bytes = input.source.as_bytes();
    if start > bytes.len() { return !input.continues_word; }
    match start.checked_sub(1).and_then(|at| bytes.get(at)) {
        None => !input.continues_word,
        Some(&byte) if byte < 0x80 => !byte.is_ascii_alphanumeric(),
        Some(_) => input.source.get(..start).and_then(|prefix| prefix.chars().next_back()).is_some_and(|ch| !ch.is_alphanumeric()),
    }
}
#[inline]
fn transform_text_for_style(text: &str, style: &BoxStyle, word_start: bool) -> Option<(String, Option<Vec<(u32, u32)>>)> {
    let uppercase = style.text_transform_uppercase();
    let lowercase = style.text_transform_lowercase();
    let capitalize = style.text_transform_capitalize();
    if !uppercase && !lowercase && !capitalize {
        return None;
    }
    transform_text_cold(text, uppercase, lowercase, capitalize, word_start)
}
#[cold]
#[inline(never)]
fn transform_text_cold(text: &str, uppercase: bool, lowercase: bool, capitalize: bool, word_start: bool) -> Option<(String, Option<Vec<(u32, u32)>>)> {
    let mut out = String::with_capacity(text.len());
    let mut map = Vec::with_capacity(text.len() + 1);
    let mut same_offsets = true;
    let mut next_word_start = word_start;
    for (orig_off, ch) in text.char_indices() {
        let transformed_start = out.len();
        if transformed_start != orig_off {
            same_offsets = false;
        }
        map.push((transformed_start as u32, orig_off as u32));
        let use_upper = uppercase || (capitalize && next_word_start);
        if use_upper {
            out.extend(ch.to_uppercase());
        } else if lowercase {
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
        // One letter can become two that are together as long as it was.
        let is_one_letter = out[transformed_start..].chars().nth(1).is_none();
        if !is_one_letter || out.len() - transformed_start != ch.len_utf8() {
            same_offsets = false;
        }
        next_word_start = !ch.is_alphanumeric();
    }
    if out.len() != text.len() {
        same_offsets = false;
    }
    map.push((out.len() as u32, text.len() as u32));
    Some((out, (!same_offsets).then_some(map)))
}
fn map_transformed_to_original(map: &[(u32, u32)], transformed: u32) -> u32 {
    let index = map.partition_point(|(start, _)| *start <= transformed);
    if index == 0 { 0 } else { map[index - 1].1 }
}
fn map_original_to_transformed(map: Option<&[(u32, u32)]>, original: usize, fallback_len: usize) -> usize {
    let Some(map) = map else { return original };
    let target = u32::try_from(original).unwrap_or(u32::MAX);
    map.iter()
        .find(|(_, orig)| *orig == target)
        .map(|(transformed, _)| *transformed as usize)
        .or_else(|| map.iter().rev().find(|(_, orig)| *orig <= target).map(|(transformed, _)| *transformed as usize))
        .unwrap_or(fallback_len)
}
fn remap_glyph_clusters(glyphs: &mut [ShapedGlyph], source_offset: u32, map: &[(u32, u32)]) {
    for glyph in glyphs {
        let local = glyph.cluster.saturating_sub(source_offset);
        let original = map_transformed_to_original(map, local);
        glyph.cluster = source_offset.saturating_add(original);
    }
}
fn resolve_piece_font(
    input: &mut ShapeInput<'_, '_>,
    text: &str,
    word_start: bool,
) -> (Option<FontId>, f32) {
    let transformed = transform_text_for_style(text, input.style, word_start);
    let resolve_text = transformed.as_ref().map_or(text, |(value, _)| value.as_str());
    let resolved = choose_font(input.font_choices, input.fonts, input.font_key, input.style, resolve_text, input.language);
    (
        resolved.map(|(font, _)| font),
        resolved.map_or(input.style.font_weight, |(_, weight)| weight),
    )
}
#[inline]
fn shape_piece(input: &mut ShapeInput<'_, '_>, start: usize, end: usize, tab: Option<Tab>) {
    let source = input.source;
    let is_ascii = source.get(start..end).is_some_and(str::is_ascii);
    if tab.is_some() || input.fonts.is_empty() || input.fonts.len() == 1 || is_ascii {
        let base = if tab.is_some() {
            " "
        } else {
            source
                .get(start..end)
                .and_then(|value| value.chars().next())
                .map(|ch| &source[start..start + ch.len_utf8()])
                .unwrap_or("")
        };
        let word_start = previous_is_word_boundary(input, start);
        let (font, weight) = resolve_piece_font(input, base, word_start);
        let covers = !(is_ascii && tab.is_none() && input.fonts.len() > 1)
            || font.is_some_and(|id| {
                source
                    .get(start..end)
                    .is_some_and(|text| input.fonts.covers_ascii_text(id, text))
            });
        if covers {
            shape_piece_with_font(input, start, end, tab, font, weight, word_start);
            return;
        }
    }
    let Some(slice) = source.get(start..end) else { return };
    let boundaries = grapheme_boundaries(slice);
    let mut run: Option<(usize, usize, Option<FontId>, f32)> = None;
    for window in boundaries.windows(2) {
        let cluster_start = start + window[0] as usize;
        let cluster_end = start + window[1] as usize;
        let cluster = &slice[window[0] as usize..window[1] as usize];
        let word_start = previous_is_word_boundary(input, cluster_start);
        let (font, weight) = resolve_piece_font(input, cluster, word_start);
        match run {
            Some((run_start, _, prev_font, prev_weight))
                if prev_font == font && prev_weight.to_bits() == weight.to_bits() =>
            {
                run = Some((run_start, cluster_end, prev_font, prev_weight));
            }
            Some((run_start, run_end, prev_font, prev_weight)) => {
                let word_start = previous_is_word_boundary(input, run_start);
                shape_piece_with_font(input, run_start, run_end, None, prev_font, prev_weight, word_start);
                run = Some((cluster_start, cluster_end, font, weight));
            }
            None => run = Some((cluster_start, cluster_end, font, weight)),
        }
    }
    if let Some((run_start, run_end, font, weight)) = run {
        let word_start = previous_is_word_boundary(input, run_start);
        shape_piece_with_font(input, run_start, run_end, None, font, weight, word_start);
    }
}
fn shape_features_for(style: &BoxStyle) -> wave_text::shape::ShapeFeatures {
    use wave_text::shape::{CapsMode, ShapeFeatures};
    let caps = match style.font_variant_caps() {
        FontVariantCapsMode::Normal => CapsMode::Normal,
        FontVariantCapsMode::SmallCaps => CapsMode::SmallCaps,
        FontVariantCapsMode::AllSmallCaps => CapsMode::AllSmallCaps,
        FontVariantCapsMode::PetiteCaps => CapsMode::PetiteCaps,
        FontVariantCapsMode::AllPetiteCaps => CapsMode::AllPetiteCaps,
        FontVariantCapsMode::Unicase => CapsMode::Unicase,
        FontVariantCapsMode::TitlingCaps => CapsMode::TitlingCaps,
    };
    let extra_features: Box<[([u8; 4], u32)]> = if style.font_feature_settings().is_empty() {
        Box::default()
    } else {
        style
            .font_feature_settings()
            .iter()
            .copied()
            .collect::<Vec<_>>()
            .into_boxed_slice()
    };
    ShapeFeatures {
        small_caps: false,
        caps,
        unicase_small_caps: false,
        synthetic_caps: false,
        extra_features,
        language: None,
    }
}
fn trailing_glyph_metrics(glyphs: &[ShapedGlyph], is_vertical: bool, trim: usize, end: usize, trailing: &mut f32) -> (u16, u16, f32) {
    let mut start = u16::MAX;
    let mut len = 0u16;
    let mut width = 0.0f32;
    for (rel_idx, glyph) in glyphs.iter().enumerate() {
        let cluster = usize::try_from(glyph.cluster).unwrap_or(usize::MAX);
        let advance = if is_vertical { glyph.y_advance } else { glyph.x_advance };
        if trim < end && cluster >= trim && cluster < end {
            let rel = u16::try_from(rel_idx).unwrap_or(u16::MAX);
            start = start.min(rel);
            len = len.saturating_add(1);
            *trailing += advance;
            width += advance;
        }
    }
    (start, len, width)
}
fn shape_piece_with_font(input: &mut ShapeInput<'_, '_>, start: usize, end: usize, tab: Option<Tab>, font: Option<FontId>, weight: f32, word_start: bool) {
    let style = input.style;
    let level = input.level;
    let source = input.source;
    let value = if tab.is_some() { " " } else { &source[start..end] };
    let Some(offset) = u32::try_from(start).ok() else { return };
    let transformed = if tab.is_none() {
        transform_text_for_style(value, style, word_start)
    } else {
        None
    };
    let (shaped_text, cluster_map): (std::borrow::Cow<'_, str>, Option<Vec<(u32, u32)>>) = match transformed {
        Some((text, map)) => (std::borrow::Cow::Owned(text), map),
        None => (std::borrow::Cow::Borrowed(value), None),
    };
    let base = match *input.font_data_memo {
        Some((id, params)) if id == font => params,
        _ => {
            let font_id = if input.fonts.is_empty() { 0 } else { font.map_or(0, FontId::index) };
            let (bytes, face) = font.and_then(|id| input.fonts.font_data(id)).unwrap_or((&[], 0));
            let font_blob = font.and_then(|id| input.fonts.font_blob(id)).map(|(blob, _)| blob);
            let params = ShapeRunParams { font_id, font_generation: input.font_generation, font_bytes: bytes, font_blob, face_index: face, font_size_px: 0.0, text: "", source_offset: 0, is_rtl: false, is_vertical: false, letter_spacing: 0.0, word_spacing: 0.0, options: shape_options(style, weight) };
            *input.font_data_memo = Some((font, params));
            params
        }
    };
    let font_id = base.font_id;
    let params = ShapeRunParams {
        font_size_px: style.font_size,
        text: shaped_text.as_ref(),
        source_offset: offset,
        is_rtl: level & 1 == 1,
        is_vertical: input.is_vertical,
        letter_spacing: style.letter_spacing(),
        word_spacing: style.word_spacing(),
        options: shape_options(style, weight),
        ..base
    };
    let context = match input.joins {
        Some(joins) => piece_context(input, joins, params, font),
        None => ShapeContext::default(),
    };
    let (ascent, descent, line_height) = part_metrics_memo(input.fonts, font, style, &mut *input.metrics_memo);
    let features = input.features;
    if input.advance_only {
        let trim_local = if tab.is_none() && input.trim < end {
            map_original_to_transformed(cluster_map.as_deref(), input.trim.saturating_sub(start), shaped_text.len())
        } else {
            shaped_text.len()
        };
        let known_single_word =
            shaped_text.is_ascii() && tab.is_none() && style.white_space.collapses_spaces();
        let (advance, trailing_width) = input.shaper
            .measure_run_advance_in_context_with_features(
                params,
                context,
                trim_local,
                known_single_word,
                features,
                input.out,
            );
        *input.trailing += trailing_width;
        let run = ShapedRun {
            font_id,
            font_size_px: style.font_size,
            glyph_start: 0,
            glyph_len: 0,
            source_start: u32::try_from(start).unwrap_or(u32::MAX),
            source_end: u32::try_from(end).unwrap_or(u32::MAX),
            advance,
            is_rtl: level & 1 == 1,
            is_vertical: input.is_vertical,
        };
        input.parts_pool.push(Part {
            run,
            node_id: input.node_id,
            level,
            tab,
            trailing_start: u16::MAX,
            trailing_len: 0,
            trailing_width,
            line_height,
            ascent,
            descent,
            base: input.base,
            offset_x: input.offset_x,
            offset_y: input.offset_y,
            soft_hyphen: false,
            text_base: input.text_base,
            span_owner: input.span_owner,
            bidi_only: false,
            hidden: style.visibility_hidden(),
            first_line: input.first_line,
            spacing_trim: style.text_spacing_trim(),
            trim_leading: 0.0,
            trim_trailing: 0.0,
        });
        return;
    }
    let run_index = input.out.runs.len();
    let glyph_start = input.out.glyphs.len();
    input.shaper.shape_run_in_context_with_features(params, context, features, input.out);
    if run_index == input.out.runs.len() { return; }
    if let Some(map) = cluster_map.as_deref() {
        remap_glyph_clusters(&mut input.out.glyphs[glyph_start..], offset, map);
    }
    let run_end = input.out.runs.len();
    let ShapedBuffer { runs, glyphs, .. } = &mut *input.out;
    let Some(records) = runs.get_mut(run_index..run_end) else { return };
    for record in records {
        let mut run = *record;
        if let Some(map) = cluster_map.as_deref() {
            let local_start = run.source_start.saturating_sub(offset);
            let local_end = run.source_end.saturating_sub(offset);
            run.source_start = offset.saturating_add(map_transformed_to_original(map, local_start));
            run.source_end = offset.saturating_add(map_transformed_to_original(map, local_end));
        }
        let mut trailing_start = u16::MAX;
        let mut trailing_len = 0u16;
        let mut trailing_width = 0.0;
        if tab.is_none() && input.trim < end {
            let run_glyph_start = run.glyph_start as usize;
            let run_glyph_end = run_glyph_start
                .saturating_add(run.glyph_len as usize)
                .min(glyphs.len());
            if let Some(slice) = glyphs.get(run_glyph_start..run_glyph_end) {
                (trailing_start, trailing_len, trailing_width) =
                    trailing_glyph_metrics(slice, input.is_vertical, input.trim, end, &mut *input.trailing);
            }
        }
        *record = run;
        input.parts_pool.push(Part {
            run,
            node_id: input.node_id,
            level,
            tab,
            trailing_start,
            trailing_len,
            trailing_width,
            line_height,
            ascent,
            descent,
            base: input.base,
            offset_x: input.offset_x,
            offset_y: input.offset_y,
            soft_hyphen: false,
            text_base: input.text_base,
            span_owner: input.span_owner,
            bidi_only: false,
            hidden: style.visibility_hidden(),
            first_line: input.first_line,
            spacing_trim: style.text_spacing_trim(),
            trim_leading: 0.0,
            trim_trailing: 0.0,
        });
    }
}
/// The size of an atomic inline in its container, whose own size may still be unknown.
fn atomic_dimensions(ctx: &mut LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace, parent_mode: WritingMode, measuring: bool) -> Atomic {
    let boxes = ctx.boxes;
    let Some(node) = boxes.get(id) else { return Atomic { saved: 0.0, fragment: None, size: PhysicalSize::default(), padding: PhysicalEdges::default(), border: PhysicalEdges::default(), margin: PhysicalEdges::default(), inline: 0.0, block: 0.0, margin_start: 0.0, margin_end: 0.0, margin_before: 0.0, margin_after: 0.0, baseline: 0.0, level: 0, bidi_offset: 0, break_after: true, valign: VerticalAlign::Baseline, line_height: 0.0, offset_x: 0.0, offset_y: 0.0, span_owner: None, parent: ParentMetrics::default(), base: BaselineShift::default(), ruby: None, over_end: 0.0, grows: false } };
    let (style, kind) = (boxes.style_by_id(node.style_id), node.kind);
    let meta = crate::fc::replaced_oof::control_metadata(ctx, id, node, space);
    let parent_style = node.parent.and_then(|parent| boxes.get(parent)).map(|parent| boxes.style_by_id(parent.style_id)).unwrap_or(style);
    let break_after = parent_style.white_space.allows_wrap();
    let parent = parent_metrics(&ctx.text.fonts, parent_style);
    let line_height = style.line_height.unwrap_or_else(|| style_metrics(&ctx.text.fonts, style).2);
    let local_space;
    let space = if measuring {
        local_space = ConstraintSpace { pct_inline: None, available: LogicalSize { inline: f32::INFINITY, ..space.available }, ..space.clone() };
        &local_space
    } else { space };
    let limited = ctx.has_keyword_limits(id, style).then(|| {
        let room = ConstraintSpace { fixed_inline: None, ..space.clone() };
        ctx.with_inline_limits(id, style, &room)
    });
    let style = limited.as_deref().unwrap_or(style);
    let percent_basis = if measuring { None } else { Some(space.pct_inline.unwrap_or(space.available.inline).max(0.0)) };
    let basis = percent_basis.unwrap_or(0.0);
    let mut least_inline = None;
    let block_basis = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block };
    let padding = padding(style, Some(basis));
    let border = phys(style.border);
    let margin = margins(style, Some(basis));
    let margin_logical = margin.to_logical(parent_mode, space.direction);
    let size = if kind == BoxKind::Replaced && measuring {
        if crate::fc::replaced_oof::has_percent_inline_size(style, parent_mode) {
            let edges = phys_extent(padding, border, parent_mode, space.direction);
            least_inline = Some(edges.inline_start + edges.inline_end);
        }
        crate::fc::replaced_oof::natural_size_in(style, &meta, space)
    } else if kind == BoxKind::Replaced {
        crate::fc::replaced_oof::resolve_replaced_size(style, &meta, space)
    } else {
        let mode = style.writing_mode;
        let vertical = mode.is_vertical();
        let (inline_value, inline_min_value, inline_max_value) = if vertical {
            (style.height, style.min_height(), style.max_height())
        } else {
            (style.width, style.min_width(), style.max_width())
        };
        let intrinsic = ctx.measure_for_width(id, space, inline_value);
        let logical = phys_extent(padding, border, mode, style.direction);
        let (pi, pb) = (logical.inline_start + logical.inline_end, logical.block_start + logical.block_end);
        let room = if measuring { f32::INFINITY } else { basis };
        let available = (room - margin_logical.inline_start - margin_logical.inline_end - pi).max(0.0);
        let shrink = if mode.is_vertical() != parent_mode.is_vertical() {
            let margin = margin.to_logical(mode, style.direction);
            let outer = pi + margin.inline_start + margin.inline_end;
            let room = if measuring { None } else { space.pct_block.or(space.fixed_block) };
            crate::fc::block::orthogonal_fit(ctx, intrinsic, vertical, room, outer)
        } else {
            intrinsic.min_content.max(intrinsic.max_content.min(available)).max(0.0)
        };
        let (block_value, block_min_value, block_max_value) = if vertical {
            (style.width, style.min_width(), style.max_width())
        } else {
            (style.height, style.min_height(), style.max_height())
        };
        let (inline_spec, mut inline_min, mut inline_max) = axis_spec(inline_value, inline_min_value, inline_max_value, percent_basis, pi, style.box_sizing);
        inline_min = inline_min.max(inline_min_value.calc_size_auto_limit(0.0, pi, style.box_sizing, percent_basis));
        inline_max = inline_max.min(inline_max_value.calc_size_auto_limit(f32::INFINITY, pi, style.box_sizing, percent_basis));
        let (block_spec, mut block_min, mut block_max) = axis_spec(block_value, block_min_value, block_max_value, block_basis, pb, style.box_sizing);
        block_min = block_min.max(block_min_value.calc_size_auto_limit(0.0, pb, style.box_sizing, block_basis));
        block_max = block_max.min(block_max_value.calc_size_auto_limit(f32::INFINITY, pb, style.box_sizing, block_basis));
        let inline_auto_or_intrinsic = inline_spec.is_none();
        let inline_intrinsic = if inline_value.has_stretch_basis() {
            room.is_finite()
                .then(|| inline_value.stretch_size(available, percent_basis))
                .flatten()
        } else if inline_value.is_auto_basis_calc() {
            Some(inline_value.calc_size_auto(shrink, pi, style.box_sizing, percent_basis))
        } else {
            match inline_value {
                LengthPctAuto::MinContent => Some(intrinsic.min_content),
                LengthPctAuto::MaxContent => Some(intrinsic.max_content),
                LengthPctAuto::FitContent => Some(shrink),
                LengthPctAuto::CalcSize { .. } => inline_value.calc_size_basis(intrinsic.min_content, intrinsic.max_content, available, percent_basis),
                _ => None,
            }
        };
        if measuring && inline_auto_or_intrinsic && inline_intrinsic.is_none() && mode.is_vertical() == parent_mode.is_vertical() {
            least_inline = Some(intrinsic.min_content.max(inline_min).min(inline_max) + pi);
        }
        let mut inline = inline_spec.or(inline_intrinsic).unwrap_or(shrink).max(inline_min).min(inline_max);
        let mut block = block_spec.unwrap_or(0.0).max(block_min).min(block_max);
        if let Some(ratio) = style.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0) {
            let border_box = ratio_border_box(style);
            if block_spec.is_none() {
                if inline_auto_or_intrinsic {
                    let (min_inline, max_inline) = transfer_ratio_bounds(ratio, block_min, block_max, pi, pb, vertical, border_box);
                    inline = inline.min(max_inline).max(min_inline).max(inline_min).min(inline_max);
                }
                block = ratio_block_from_inline(ratio, inline, pi, pb, vertical, border_box).max(block_min).min(block_max);
            } else if inline_value.is_auto_sizing() {
                let inline_overflow = if vertical { style.overflow_y } else { style.overflow_x };
                let auto_min = if inline_min_value.is_auto_sizing() && matches!(inline_overflow, OverflowMode::Visible | OverflowMode::Clip) { intrinsic.min_content } else { 0.0 };
                inline = ratio_inline_from_block(ratio, block, pi, pb, vertical, border_box).max(auto_min).max(inline_min).min(inline_max);
            }
        }
        LogicalSize { inline: inline + pi, block: block + pb }.to_physical(mode)
    };
    let logical = size.to_logical(parent_mode);
    let (rx, ry) = relative_inline_offset(style, basis, block_basis);
    let (ox, oy) = if parent_mode.is_vertical() { (ry, rx) } else { (rx, ry) };
    let baseline = logical.block + margin_logical.block_end;
    let saved = least_inline.map_or(0.0, |least| (logical.inline - least).max(0.0));
    Atomic { saved, fragment: None, size, padding, border, margin, inline: logical.inline, block: logical.block, margin_start: margin_logical.inline_start, margin_end: margin_logical.inline_end, margin_before: margin_logical.block_start, margin_after: margin_logical.block_end, baseline, level: 0, bidi_offset: 0, break_after, valign: style.vertical_align, line_height, offset_x: ox, offset_y: oy, span_owner: None, parent, base: BaselineShift::default(), ruby: None, over_end: 0.0, grows: false }
}
/// Widths of the glyph clusters of a word: the pieces it can break into.
#[derive(Clone, Copy, Default)]
struct Clusters { first: f32, last: f32, widest: f32 }
impl Clusters {
    fn of(parts: &[Part], glyphs: &[ShapedGlyph]) -> Self {
        let mut found: Option<Self> = None;
        for part in parts {
            let start = part.run.glyph_start as usize;
            let run = glyphs.get(start..start + part.run.glyph_len as usize).unwrap_or(&[]);
            for cluster in run.chunk_by(|a, b| a.cluster == b.cluster) {
                let width = cluster.iter().map(|glyph| if part.run.is_vertical { glyph.y_advance } else { glyph.x_advance }).sum::<f32>();
                let clusters = found.get_or_insert(Self { first: width, last: width, widest: width });
                clusters.last = width;
                clusters.widest = clusters.widest.max(width);
            }
        }
        found.unwrap_or_default()
    }
}
#[allow(clippy::too_many_arguments)]
fn measure_items(items: &[Item], pool: &[Part], atomics: &[Atomic], edges: &[Edge], advances: &[f32], flags: &[u8], clone_start: &[f32], clone_end: &[f32], floats: &[IntrinsicSizes], breakable: &[(u32, Clusters)], indent: f32, wrap: bool, mut float_run: f32) -> (IntrinsicSizes, f32) {
    let mut breakable = breakable.iter().peekable();
    let (mut min, mut max, mut segment, mut line, mut trailing, mut kept) =
        (0.0f32, 0.0f32, 0.0f32, indent, 0.0f32, 0.0f32);
    let mut first = true;
    for (index, item) in items.iter().enumerate() {
        if let Item::Float(index) = item {
            let Some(sizes) = floats.get(*index as usize) else { continue };
            min = min.max(sizes.min_content);
            float_run += sizes.max_content;
            continue;
        }
        let width = item_width_soa(item, line, pool, atomics, edges, index, advances, flags);
        line += width;
        if let Some((_, clusters)) = breakable.next_if(|(at, _)| *at as usize == index) {
            min = min.max(segment + clusters.first + (if first { indent } else { 0.0 })).max(clusters.widest);
            segment = clusters.last;
            first = false;
        } else {
            segment += width - if let Item::Atomic(index) = item { atomics.get(*index as usize).map_or(0.0, |atom| atom.saved) } else { 0.0 };
        }
        let flag = flags.get(index).copied().unwrap_or(0);
        if flag & ITEM_EDGE == 0 && flag & ITEM_BIDI == 0 {
            if !matches!(item, Item::Oof(..) | Item::OofBlock(..)) && !item.keeps_trailing(width) {
                trailing = item.trailing();
                // Kept spaces of one element go on in the next one.
                let before = if width > 0.0 && item.kept_space() >= width { kept } else { 0.0 };
                kept = before + item.kept_space();
                trailing = if kept > 0.0 { 0.0 } else { trailing };
            }
        }
        if (item.break_after(wrap, atomics, edges) && !meets_ruby_edge(items, edges, pool, index)) || item.mandatory() {
            let hyphen = item.hyphen_width(line, pool);
            min = min.max((segment + hyphen + (if first { indent } else { 0.0 }) - trailing - kept + clone_end.get(index + 1).copied().unwrap_or(0.0)).max(0.0));
            (segment, kept) = (clone_start.get(index + 1).copied().unwrap_or(0.0), 0.0);
            if item.mandatory() {
                max = max.max((line - trailing).max(0.0) + float_run);
                line = 0.0;
                float_run = 0.0;
                trailing = 0.0;
            }
            first = false;
        }
    }
    min = min.max((segment + (if first { indent } else { 0.0 }) - trailing - kept).max(0.0));
    let line = (line - trailing).max(0.0);
    let sizes = IntrinsicSizes { min_content: min, max_content: max.max(line + float_run).max(min) };
    (sizes, if line > 0.0 { 0.0 } else { float_run })
}
/// Whether the text at `index` ends at an edge of a ruby. The min-content size keeps the text on
/// both sides together there, unless a space ends it.
fn meets_ruby_edge(items: &[Item], edges: &[Edge], pool: &[Part], index: usize) -> bool {
    matches!(items[index], Item::Text(_)) && items[index].trailing() <= 0.0
        && items[index + 1..]
            .iter()
            .take_while(|item| matches!(item, Item::Edge(_)) || item.is_bidi_marker(pool))
            .any(|item| matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| edge.is_ruby)))
}
/// The min-content and max-content size of the margin box of a float.
fn float_contribution(ctx: &mut LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace, mode: WritingMode) -> IntrinsicSizes {
    let boxes = ctx.boxes;
    let Some(style) = boxes.style(id) else { return IntrinsicSizes::default() };
    let basis = Some(space.pct_inline.unwrap_or(space.available.inline).max(0.0));
    let margin = margins(style, basis).to_logical(mode, style.direction);
    let outer_m = margin.inline_start + margin.inline_end;
    if style.writing_mode.is_vertical() != mode.is_vertical() {
        let child_space = reproject_space(space, style.writing_mode, style.direction);
        let block = crate::fc::block::measure_orthogonal_block(ctx, id, style, &child_space) + outer_m;
        return IntrinsicSizes { min_content: block, max_content: block };
    }
    let (inner, _) = extents(phys_extent(padding(style, basis), phys(style.border), mode, style.direction));
    let outer = inner + outer_m;
    let sizes = ctx.measure_intrinsic(id, space);
    let min = sizes.min_content.max(0.0);
    IntrinsicSizes { min_content: min + outer, max_content: sizes.max_content.max(min) + outer }
}
/// A free band as offsets in the box that starts at `origin` and is `inline` wide. An end that no
/// float moved is exactly the one of the box, or a rounding error would move text aligned to it.
pub(super) fn local_band(band: (f32, f32), origin: f32, inline: f32) -> (f32, f32) {
    let start = (band.0 - origin).clamp(0.0, inline);
    let end = if band.1 < origin + inline { (band.1 - origin).clamp(start, inline) } else { inline };
    (start, end)
}
/// The part of a box as wide as `inline` that a line at `at` can use. Only floats beside it narrow
/// it: a negative margin moves the box out of its context, and text that just fits must not wrap.
fn line_band(exclusions: &ExclusionSpace, at: f32, step: f32, origin: f32, inline: f32) -> (f32, f32) {
    if exclusions.ends_above(at) { return (0.0, inline); }
    local_band(exclusions.available_band(at, step, (origin, origin + inline)), origin, inline)
}
/// How far a line has to move down for its first item to fit in `within`, the box around it. One
/// that is wider than the box only has to get past the floats beside it.
fn first_item_retry(exclusions: &ExclusionSpace, at: f32, width: f32, band_width: f32, first_indent: f32, step: f32, within: (f32, f32)) -> Option<f32> {
    let inline = within.1 - within.0;
    let over_band = width > band_width - first_indent + FIT_SLACK;
    if !over_band { return None; }
    let needed = (width + first_indent).min(inline) - FIT_SLACK;
    let (next, _, _) = exclusions.find_band_for_box(at, needed, step, within);
    (next > at + FIT_SLACK).then_some(next - at)
}
fn wrap_at_previous_break(
    last_break: Option<(usize, f32, f32, f32, bool)>,
    start: usize,
    index: usize,
) -> Option<(usize, f32, f32, f32, bool)> {
    let (brk_index, used, tail, height, shown) = last_break?;
    (brk_index > start && brk_index <= index).then_some((brk_index, used, tail, height, shown))
}

/// Whether anything on the line that starts at `from` takes up width. A line without it fits
/// beside floats that leave no room.
#[allow(clippy::too_many_arguments)]
fn needs_width(items: &[Item], pool: &[Part], atomics: &[Atomic], edges: &[Edge], advances: &[f32], flags: &[u8], from: usize) -> bool {
    let (mut used, mut tail) = (0.0f32, 0.0f32);
    for (index, item) in items.iter().enumerate().skip(from) {
        let width = item_width_soa(item, used, pool, atomics, edges, index, advances, flags);
        used += width;
        let flag = flags.get(index).copied().unwrap_or(0);
        if flag & ITEM_EDGE == 0 && flag & ITEM_BIDI == 0 && !item.keeps_trailing(width) {
            tail = item.tail_after(width, tail);
        }
        if used - tail > FIT_SLACK { return true; }
        if item.mandatory() { return false; }
    }
    false
}

/// Skip the edges at a break up to the last end edge: they stay on the line of the content before
/// them, and so do the empty boxes among them.
fn after_end_edges(items: &[Item], pool: &[Part], edges: &[Edge], from: usize) -> (usize, f32) {
    let gap = EdgeGap::after(items, pool, edges, from);
    (gap.last, gap.width)
}
/// The edges between the content before an item and the content after it.
#[derive(Clone, Copy, Default)]
struct EdgeGap {
    /// The item behind the last end edge, where a line that breaks in this gap starts.
    last: usize,
    /// The item that ends the gap.
    end: usize,
    /// Width of the edges before `last`.
    width: f32,
}
impl EdgeGap {
    fn after(items: &[Item], pool: &[Part], edges: &[Edge], from: usize) -> Self {
        let (mut last, mut width, mut opened, mut has_opened) = (from, 0.0f32, 0.0f32, false);
        for (at, item) in items.iter().enumerate().skip(from) {
            match item {
                Item::Edge(index) => match edges.get(*index as usize) {
                    Some(edge) if edge.start => {
                        opened += edge.width;
                        has_opened = true;
                    }
                    Some(edge) => {
                        width += opened + edge.width;
                        (last, opened, has_opened) = (at + 1, 0.0, false);
                    }
                    None => return Self { last, end: at, width },
                },
                // A float right after a break opportunity stays with the line before it.
                Item::Float(_) if !has_opened => last = at + 1,
                item if item.is_bidi_marker(pool) => {}
                _ => return Self { last, end: at, width },
            }
        }
        Self { last, end: items.len(), width }
    }
}

/// Widths of the clone edges open at each position between items: `start[p]` opens a line that
/// starts at p, `end[p]` closes a line that ends at p.
fn clone_edge_widths_into(items: &[Item], edges: &[Edge], start: &mut Vec<f32>, end: &mut Vec<f32>) {
    start.clear();
    end.clear();
    if !items.iter().any(|item| matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| edge.clone))) {
        return;
    }
    start.resize(items.len() + 1, 0.0);
    end.resize(items.len() + 1, 0.0);
    let mut open: Vec<(usize, f32, f32)> = Vec::new();
    for (at, item) in items.iter().enumerate() {
        let Item::Edge(index) = item else { continue };
        let Some(edge) = edges.get(*index as usize) else { continue };
        if !edge.clone {
            continue;
        }
        if edge.start {
            open.push((at, edge.width, edge.other_width));
        } else if let Some((from, start_w, end_w)) = open.pop() {
            start[from + 1] += start_w;
            start[at + 1] -= start_w;
            end[from + 1] += end_w;
            end[at + 1] -= end_w;
        }
    }
    for at in 1..start.len() {
        start[at] += start[at - 1];
        end[at] += end[at - 1];
    }
}

/// The collapsed-buffer offset of the first glyph an item carries.
fn item_bidi_offset(item: &Item, pool: &[Part], atomics: &[Atomic]) -> Option<u32> {
    match item {
        Item::Text(text) => text.parts(pool).first().map(|part| part.text_base.saturating_add(part.run.source_start)),
        Item::Atomic(index) => atomics.get(*index as usize).map(|atom| atom.bidi_offset),
        _ => None,
    }
}

fn para_base_rtl(para_base: &[(u32, bool)], offset: u32) -> bool {
    let index = para_base.partition_point(|(start, _)| *start <= offset);
    para_base.get(index.saturating_sub(1)).is_some_and(|(_, rtl)| *rtl)
}

/// The spaces at the end of a line, which can stand on both sides of an inline edge.
#[derive(Default)]
struct TailSpaces {
    split: bool,
    /// Where the spaces before the first edge end.
    first_end: f32,
    edge_since: bool,
}

impl TailSpaces {
    /// Note an item that ends at `used`. `follows` is set when spaces end the line before it.
    fn add(&mut self, item: &Item, width: f32, used: f32, follows: bool) {
        let is_space = width > 0.0 && item.kept_space() >= width;
        if is_space && follows {
            self.split |= self.edge_since;
            if !self.split {
                self.first_end = used;
            }
            return;
        }
        (self.split, self.edge_since) = (false, false);
        if is_space || item.trailing() > 0.0 {
            self.first_end = used;
        }
    }
}

fn single_line_plan(input: PlanInput<'_>, alignment: &mut Alignment, exclusions: &ExclusionSpace, plans: &mut Vec<Plan>) -> Option<f32> {
    let PlanInput { items, parts_pool, atomics, edges, advances, flags, clone_start, clone_end, fonts, style, inline, block_origin, exclusion_inline_origin, indent, strut_height, first_line_style, quirks, para_base, annotation_space, track_ruby, line_ends, trim_start, .. } = input;
    if quirks || (track_ruby && atomics.iter().any(|atom| atom.ruby.is_some())) || !line_ends.is_empty() || items.is_empty() { return None; }
    let strut_style = first_line_style.unwrap_or(style);
    let first_indent = if style.indented_lines().is_hanging() { 0.0 } else { indent };
    let step = strut_height.max(FIT_SLACK);
    let band = line_band(exclusions, block_origin, step, exclusion_inline_origin, inline);
    let band_width = band.1 - band.0;
    if band_width <= FIT_SLACK && inline > FIT_SLACK { return None; }
    let limit = band_width - first_indent + FIT_SLACK;
    let mut used = clone_start.first().copied().unwrap_or(0.0);
    let (mut tail, mut tail_spaces, mut visible, base) = (0.0f32, TailSpaces::default(), false, line_base(fonts, strut_style, false));
    let mut plan_height = base.line_height.max(0.0);
    alignment.start_line(Some((base.ascent, base.descent)));
    for (index, item) in items.iter().enumerate() {
        let flag = flags.get(index).copied().unwrap_or(0);
        if flag & (ITEM_BIDI | ITEM_BREAK_CHANCE) != 0 { return None; }
        let width = item_width_soa(item, first_indent + used, parts_pool, atomics, edges, index, advances, flags);
        used += width;
        if used + clone_end.get(index + 1).copied().unwrap_or(0.0) > limit { return None; }
        if flag & ITEM_VISIBLE != 0 { visible = true; }
        match item {
            Item::Text(text) => {
                if text.mandatory || text.forced_break { return None; }
                for part in text.parts(parts_pool) {
                    if part.bidi_only { continue; }
                    if !text.conditional_hyphen { plan_height = plan_height.max(part.line_height); }
                    let (over, under) = if base.central { central_split(part.ascent, part.descent) } else { (part.ascent, part.descent) };
                    let fits = part.line_height <= base.line_height + FIT_SLACK
                        && (base.has_line_height || (over <= base.ascent + FIT_SLACK && under <= base.descent + FIT_SLACK));
                    if !(part.base == BaselineShift::default() && fits) { alignment.add(part.base, over, under); }
                }
                tail_spaces.add(item, width, used, tail > 0.0);
                tail = item.tail_after(width, tail);
            }
            Item::Atomic(index) => {
                if let Some(atom) = atomics.get(*index as usize) {
                    plan_height = plan_height.max(match &atom.ruby {
                        Some(ruby) => ruby.line.0 + ruby.line.1,
                        None => atom.margin_before + atom.block + atom.margin_after,
                    });
                    let (over, under) = atom.ruby.map_or_else(|| atom.over_under(style.writing_mode), |ruby| ruby.line);
                    alignment.add(atom.shift(style.writing_mode), over, under);
                }
                tail_spaces.add(item, width, used, tail > 0.0);
                tail = item.tail_after(width, tail);
            }
            Item::Edge(index) => {
                if tail > 0.0 { tail_spaces.edge_since = true; }
                if let Some(edge) = edges.get(*index as usize) {
                    if edge.start { alignment.add(edge.base, edge.extents.over, edge.extents.under); }
                }
            }
            _ => return None,
        }
    }
    used += clone_end.get(items.len()).copied().unwrap_or(0.0);
    let base_rtl = items.iter().find_map(|item| item_bidi_offset(item, parts_pool, atomics)).map_or(style.direction == Direction::Rtl, |offset| para_base_rtl(para_base, offset));
    let (ascent, descent) = alignment.finish_line();
    let extra = (plan_height - (ascent + descent)).max(0.0) * 0.5;
    let (ascent, descent) = (ascent + extra, descent + extra);
    let own_extents = (ascent, descent);
    let (mut ascent, mut descent, mut bottom_gap) = (ascent, descent, 0.0);
    if track_ruby {
        alignment.place(ascent, descent);
        let (over, under, gap) = ruby_line_extents(fonts, items, parts_pool, atomics, alignment, style, (ascent, descent), annotation_space, false);
        (ascent, descent, bottom_gap) = (over, under, gap);
    }
    let mut plan = Plan { start: 0, end: items.len(), block: 0.0, height: (ascent + descent).max(plan_height), ascent, descent, band, indent: first_indent, used, trailing: tail, tail_first_end: tail_spaces.first_end, start_pad: clone_start.first().copied().unwrap_or(0.0), visible, wrapped: false, truncated: false, hidden: false, tail_split: tail_spaces.split, base_rtl, bottom_gap, own_extents };
    let mut line_end = plan.height.max(FIT_SLACK);
    if visible && trim_start {
        let trim = crate::fc::text_box::line_trim(fonts, strut_style, plan.ascent, plan.descent, true, true);
        plan.block -= trim;
        line_end -= trim;
    }
    plans.push(plan);
    #[cfg(test)]
    FAST_PLAN_HITS.with(|count| count.set(count.get() + 1));
    Some(if visible { line_end } else { 0.0 })
}
#[cfg_attr(hotpath_wasm, hotpath::measure)]
fn make_plans(input: PlanInput<'_>, alignment: &mut Alignment, floats: &mut [LineFloat], exclusions: &mut ExclusionSpace, plans: &mut Vec<Plan>) -> f32 {
    let PlanInput { items, parts_pool, atomics, edges, advances, flags, clone_start, clone_end, fonts, style, inline, block_origin, exclusion_inline_origin, indent, strut_height, first_line_style, wrap, quirks, para_base, annotation_space, track_ruby, holds_annotations, line_ends, trim_start } = input;
    plans.clear();
    if short_paths() {
        if let Some(block) = single_line_plan(input, alignment, exclusions, plans) { return block; }
    }
    // From here on there are only the ends of boxes, floats and chances to break.
    let closing_start = items
        .iter()
        .rposition(|item| {
            !matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| !edge.start))
                && !matches!(item, Item::Float(_))
                && !item.is_bidi_marker(parts_pool)
                && !item.is_break_chance()
        })
        .map_or(0, |at| at + 1);
    let is_break_spaces = style.white_space == WhiteSpaceMode::BreakSpaces;
    // The gap under the last line and the end of that line without the annotations under it.
    let (mut previous_gap, mut previous_end) = (0.0f32, 0.0f32);
    let mut held_below = 0.0f32;
    let within = (exclusion_inline_origin, exclusion_inline_origin + inline);
    let first_line_strut = first_line_style.map(|line| strut_line_height(line, fonts));
    let line_quirks = quirks && style.display != DisplayMode::ListItem;
    let style_base = line_base(fonts, style, line_quirks);
    let first_base = first_line_style.map(|line| line_base(fonts, line, line_quirks));
    let frame = FloatFrame { inline_origin: exclusion_inline_origin, block_origin, inline, direction: style.direction };
    // Floats that did not fit on their line, as a range of `items` that also covers other items.
    let mut waiting: Option<(usize, usize)> = None;
    let (mut index, mut block, mut count) = (0usize, 0.0f32, 0usize);
    // The last run of out-of-flow boxes, so that a long run is only searched once.
    let mut out_of_flow = 0..0usize;
    let items_len = items.len();
    while index < items_len {
        if let Some((from, to)) = waiting.take() {
            place_floats(&items[from..to], floats, frame, exclusions, block);
        }
        let step = strut_height.max(FIT_SLACK);
        let at = block_origin + block;
        let mut band = line_band(exclusions, at, step, exclusion_inline_origin, inline);
        if band.1 - band.0 <= FIT_SLACK && inline > FIT_SLACK && needs_width(items, parts_pool, atomics, edges, advances, flags, index) {
            let (next, _, _) = exclusions.find_band_for_box(at, FIT_SLACK, step, within);
            if next > at + FIT_SLACK { block += next - at; continue; }
        }
        let (start, mut used, mut tail) = (index, clone_start.get(index).copied().unwrap_or(0.0), 0.0f32);
        let mut tail_spaces = TailSpaces::default();
        let (mut last_space_starts, mut last_space_nonhang) = (false, 0.0f32);
        let (mut first_content, mut reached) = (index, index);
        let (mut shown, mut wrapped, mut forced) = (false, false, false);
        let (mut prev_break_after, mut after_box, mut after_ruby) = (false, false, false);
        let mut last_break: Option<(usize, f32, f32, f32, bool)> = None;
        // The last break that cuts no word, and whether the item before this one ends in a cut.
        let (mut last_whole_break, mut prev_is_cut) = (None, false);
        // The first start edge after a break moves to the next line with the content it opens.
        let mut open_edge: Option<(usize, f32, f32)> = None;
        let mut gap = EdgeGap::default();
        // The last break before the content at hand, and whether a box has opened after it.
        let (mut content_break, mut has_opened) = (None, false);
        let strut_style = if count == 0 { first_line_style.unwrap_or(style) } else { style };
        let line_strut = if quirks && style.display != DisplayMode::ListItem {
            0.0
        } else if count == 0 {
            first_line_strut.unwrap_or(strut_height)
        } else {
            strut_height
        };
        let mut plan_height = line_strut.max(0.0);
        let is_indented = count == 0 || (style.indented_lines().is_each_line() && start > 0 && items[start - 1].mandatory());
        let first_indent = if is_indented != style.indented_lines().is_hanging() { indent } else { 0.0 };
        let mut retry_advance = None;
        let line_end = line_ends.get(plans.len()).copied();
        while index < items_len {
            if line_end == Some(index) && index > start {
                wrapped = true;
                break;
            }
            let item = &items[index];
            if let Item::Float(float) = item {
                first_content += usize::from(first_content == index);
                let free = band.1 - band.0 - first_indent - (used - tail).max(0.0);
                let outer = floats.get(*float as usize).filter(|float| !float.is_placed()).map(LineFloat::outer_inline);
                if outer.is_some_and(|outer| waiting.is_none() && (!shown || outer <= free + FIT_SLACK)) {
                    place_floats(&items[index..=index], floats, frame, exclusions, block);
                    band = line_band(exclusions, at, step, exclusion_inline_origin, inline);
                } else if outer.is_some() {
                    waiting = Some((waiting.map_or(index, |(from, _)| from), index + 1));
                }
                index += 1;
                reached = index;
                continue;
            }
            let flag = flags.get(index).copied().unwrap_or(0);
            let width = item_width_soa(item, first_indent + used, parts_pool, atomics, edges, index, advances, flags);
            let band_width = band.1 - band.0;
            let is_edge = flag & ITEM_EDGE != 0;
            let is_break_chance = flag & ITEM_BREAK_CHANCE != 0;
            let bidi_marker = !is_edge && flag & ITEM_BIDI != 0;
            if index == first_content && !shown {
                if let Some(delta) = first_item_retry(exclusions, at, width, band_width, first_indent, step, within) {
                    retry_advance = Some(delta);
                    break;
                }
            }
            // A break chance after a space in its own item wraps a line that the space overflows.
            if is_break_chance && shown && index > start {
                let limit = band_width - first_indent + FIT_SLACK;
                let by_space = last_space_starts && used - tail - last_space_nonhang <= limit;
                if used - tail > limit && by_space {
                    wrapped = true;
                    break;
                }
            }
            if is_edge && index >= gap.end {
                gap = EdgeGap::after(items, parts_pool, edges, index);
            }
            // A space before an end edge or an empty box hangs, so that edge never starts a line.
            // It is only measured when nothing comes after it.
            let hangs = tail > 0.0 && is_edge && index < gap.last;
            let trailing_break = if hangs || item.keeps_trailing(width) || is_break_chance { tail } else { item.tail_after(width, tail) };
            if is_out_of_flow(item) && !out_of_flow.contains(&index) {
                out_of_flow = index..items[index..].iter().position(|item| !is_out_of_flow(item)).map_or(items_len, |run| index + run);
            }
            // Spaces and a forced break stay on the line of the box before them, even when that
            // overflows. So does an out-of-flow box with only a forced break or the end behind it.
            let ends_line = item.is_forced_break() || (after_box && (width > 0.0 || item.mandatory()) && width <= trailing_break)
                || (is_out_of_flow(item) && items.get(out_of_flow.end).is_none_or(Item::is_forced_break));
            // The end edges of a ruby, and of the boxes that end with it, stay beside its content.
            let closes_ruby = matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| !edge.start && (edge.is_ruby || after_ruby)));
            after_ruby = match item {
                Item::Atomic(index) => atomics.get(*index as usize).is_some_and(|atom| atom.ruby.is_some()),
                _ if bidi_marker => after_ruby,
                _ => closes_ruby,
            };
            let over = !ends_line
                && !closes_ruby
                && !is_break_chance
                && !(width == 0.0 && item.mandatory())
                && !(hangs && gap.last < items_len)
                && !(is_break_spaces && is_edge)
                && used + width - trailing_break.max(item.kept_space()) + clone_end.get(index + 1).copied().unwrap_or(0.0) > band_width - first_indent + FIT_SLACK;
            if shown && index > start && over {
                let before_word = wrap_at_previous_break(last_whole_break, start, index).filter(|found| prev_is_cut && found.4);
                // An end edge that does not fit takes the content before it along.
                let closes_content = matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| !edge.start)) && !has_opened;
                if prev_break_after && before_word.is_none() && !closes_content {
                    let (at, at_used, at_height) = open_edge.unwrap_or((index, used, plan_height));
                    let (after, close_width) = after_end_edges(items, parts_pool, edges, at);
                    (index, used, plan_height) = (after, at_used + close_width, at_height);
                    wrapped = true;
                    break;
                }
                if let Some((brk_index, brk_used, brk_tail, brk_height, brk_shown)) = before_word.or_else(|| wrap_at_previous_break(if closes_content { content_break } else { last_break }, start, index)) {
                    let (brk_index, close_width) = after_end_edges(items, parts_pool, edges, brk_index);
                    index = brk_index;
                    used = brk_used + close_width;
                    tail = brk_tail;
                    plan_height = brk_height;
                    shown = brk_shown;
                    wrapped = true;
                    break;
                }
            }
            has_opened |= matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| edge.start));
            match item {
                Item::Edge(edge_index) if edges.get(*edge_index as usize).is_some_and(|edge| edge.start) && prev_break_after => { open_edge.get_or_insert((index, used, plan_height)); }
                Item::Edge(_) => {}
                _ if bidi_marker => {}
                _ => open_edge = None,
            }
            if is_edge && tail > 0.0 {
                tail_spaces.edge_since = true;
            }
            used += width;
            plan_height = plan_height.max(item_line_height(item, parts_pool, atomics, 0.0, quirks));
            shown |= flag & ITEM_VISIBLE != 0;
            if !is_edge && !bidi_marker {
                let is_empty = matches!(item, Item::Oof(..) | Item::OofBlock(..)) || item.is_break_chance();
                if !is_empty && !item.keeps_trailing(width) {
                    tail_spaces.add(item, width, used, tail > 0.0);
                    tail = item.tail_after(width, tail);
                }
                if !is_empty {
                    last_space_starts = item.starts_space() && item.trailing_space() > 0.0;
                    let stays = (item.trailing_space() - item.trailing()).max(0.0);
                    last_space_nonhang = Some(stays).filter(|_| last_space_starts).unwrap_or(0.0);
                }
                // After the last space only end edges may follow, and none of them starts a line.
                let closes = tail > 0.0 && index + 1 < items_len && index + 1 >= closing_start;
                if !is_empty && !(item.trailing() > 0.0 && item.trailing() >= width) {
                    (content_break, has_opened) = (last_break, false);
                }
                // An out-of-flow box leaves the break before it where it is.
                if !matches!(item, Item::Oof(..) | Item::OofBlock(..)) {
                    // A soft hyphen without room for its hyphen is only used when nothing else is.
                    let lacks_room = last_break.is_some()
                        && item.is_conditional_hyphen()
                        && used + item.hyphen_width(first_indent + used, parts_pool) > band_width - first_indent + FIT_SLACK;
                    prev_break_after = item.break_after(wrap, atomics, edges) && !closes && !lacks_room;
                    prev_is_cut = item.is_cut();
                    let blank = item.trailing() > 0.0 && item.trailing() >= width;
                    after_box = matches!(item, Item::Atomic(_)) || (after_box && blank);
                }
                if prev_break_after && !item.mandatory() {
                    last_break = Some((index + 1, used, tail, plan_height, shown));
                    last_whole_break = last_break.filter(|_| !item.is_cut()).or(last_whole_break);
                }
            }
            index += 1;
            if item.mandatory() { forced = true; break; }
        }
        if let Some(delta) = retry_advance {
            index = start;
            block += delta.max(FIT_SLACK);
            continue;
        }
        if wrapped && !floats.is_empty() {
            if withdraw_floats(&items[index..reached.max(index)], floats, exclusions) { band = line_band(exclusions, at, step, exclusion_inline_origin, inline); }
            waiting = waiting.filter(|&(from, _)| from < index).map(|(from, to)| (from, to.min(index)));
        }
        if index > start && items[index - 1].is_conditional_hyphen() && (index < items_len || wrapped) {
            used += items[index - 1].hyphen_width(first_indent + used, parts_pool);
        }
        used += clone_end.get(index).copied().unwrap_or(0.0);
        let visible = shown || forced;
        let base_rtl = items[start..index].iter().find_map(|item| item_bidi_offset(item, parts_pool, atomics)).map_or(style.direction == Direction::Rtl, |offset| para_base_rtl(para_base, offset));
        let mut plan = Plan { start, end: index, block, height: plan_height, ascent: 0.0, descent: 0.0, band, indent: first_indent, used, trailing: tail, tail_first_end: tail_spaces.first_end, start_pad: clone_start.get(start).copied().unwrap_or(0.0), visible, wrapped, truncated: false, hidden: false, tail_split: tail_spaces.split, base_rtl, bottom_gap: 0.0, own_extents: (0.0, 0.0) };
        let base = if count == 0 { first_base.unwrap_or(style_base) } else { style_base };
        let (ascent, descent) = line_metrics(items, parts_pool, atomics, edges, alignment, plan, style, base, plan_height, line_quirks);
        plan.height = (ascent + descent).max(plan_height);
        plan.ascent = ascent;
        plan.descent = descent;
        plan.own_extents = (ascent, descent);
        let mut line_end = block + plan.height.max(FIT_SLACK);
        if track_ruby {
            alignment.place(ascent, descent);
            let space_before = if count == 0 {
                annotation_space
            } else if previous_gap < 0.0 {
                (previous_gap + block - previous_end).min(0.0)
            } else {
                previous_gap
            };
            let (over, under, gap) = ruby_line_extents(fonts, &items[plan.start..plan.end], parts_pool, atomics, alignment, style, (ascent, descent), space_before, true);
            plan.ascent = over;
            plan.descent = under;
            plan.height = (over + under).max(plan_height);
            plan.bottom_gap = gap;
            // The next line starts here and makes room for the annotations with its own ascent.
            let below = if holds_annotations { 0.0 } else { (-gap).max(0.0) };
            line_end = block + (over + under - below).max(plan_height).max(FIT_SLACK);
            if visible {
                previous_gap = if holds_annotations { gap.max(0.0) } else { gap };
                previous_end = line_end;
                held_below = if holds_annotations { (-gap).max(0.0) } else { 0.0 };
            }
        }
        if visible && count == 0 && trim_start {
            let trim = crate::fc::text_box::line_trim(
                fonts, strut_style, plan.ascent, plan.descent, true, true,
            );
            plan.block -= trim;
            line_end -= trim;
            if track_ruby && visible { previous_end -= trim; }
            // Floats at the start of the line come before the first item of its plan.
            raise_floats(&items[..plan.end], floats, trim);
        }
        plans.push(plan);
        if visible { count += 1; block = line_end; }
        if forced && index > 0 {
            if let Some((from, to)) = waiting.take() {
                place_floats(&items[from..to], floats, frame, exclusions, block);
            }
            block = clear_after_forced_break(items, index - 1, exclusions, block, block_origin, style.direction);
        }
    }
    if let Some((from, to)) = waiting {
        place_floats(&items[from..to], floats, frame, exclusions, block);
    }
    if block > previous_end { block } else { block - held_below }
}
/// Where the content of a block ends. The annotations after the last line may reach into the
/// padding there.
fn lines_end(plans: &[Plan], padding: f32) -> f32 {
    let mut shown = plans.iter().rev().filter(|plan| plan.visible && !plan.hidden);
    let Some(last) = shown.next() else { return 0.0 };
    let in_padding = (-last.bottom_gap).clamp(0.0, padding.max(0.0));
    shown.map(|plan| plan.block + plan.height).fold(last.block + last.height - in_padding, f32::max)
}
/// Grow a line so its ruby annotations fit, and report the empty space at its end, or how far its
/// annotations reach past that end as a negative number. `ascent` and `descent` are those of the
/// line without annotations. A negative `space_before` belongs to annotations of the line before.
fn ruby_line_extents(fonts: &wave_text::fonts::FontRegistry, items: &[Item], parts_pool: &[Part], atomics: &[Atomic], alignment: &Alignment, style: &BoxStyle, (ascent, descent): (f32, f32), space_before: f32, has_ruby: bool) -> (f32, f32, f32) {
    let levels = if has_ruby { ruby_levels(items, atomics, (ascent, descent)) } else { crate::fc::ruby::Levels::new((ascent, descent)) };
    let filled = if levels.has_ruby() { levels.filled() } else { (0.0, 0.0) };
    let (mut highest, mut lowest) = (filled.0.max(0.0), filled.1.max(0.0));
    for item in items {
        match item {
            Item::Atomic(index) => {
                if let Some(atom) = atomics.get(*index as usize).filter(|atom| atom.ruby.is_none()) {
                    let shift = alignment.resolve(atom.shift(style.writing_mode));
                    let (over, under) = atom.filled(style.writing_mode);
                    (highest, lowest) = (highest.max(over - shift), lowest.max(under + shift));
                }
            }
            Item::Text(text) => {
                for part in text.parts(parts_pool) {
                    if part.bidi_only || part.is_blank() { continue; }
                    if let Some(id) = FontId::from_index(part.run.font_id) {
                        let (over, under) = crate::fc::ruby::em_box(fonts, id, part.run.font_size_px, style.uses_central_baseline());
                        (highest, lowest) = (highest.max(over), lowest.max(under));
                    }
                }
            }
            _ => {}
        }
    }
    let starts_over = style.writing_mode.block_start_is_over();
    let from_start = |(over, under): (f32, f32)| if starts_over { (over, under) } else { (under, over) };
    let reach = if levels.has_ruby() { levels.reach() } else { (f32::NEG_INFINITY, f32::NEG_INFINITY) };
    let (own, reach, filled) = (from_start((ascent, descent)), from_start(reach), from_start((highest, lowest)));
    let pushed = -space_before - (own.0 - filled.0).max(0.0);
    let grow_start = if space_before < 0.0 { pushed.max(reach.0 - own.0 - space_before) } else { reach.0 - own.0 - space_before };
    let grow_start = grow_start.max(0.0);
    let grow_end = (reach.1 - own.1).max(0.0);
    let gap = if grow_end > 0.0 { -grow_end } else { (own.1 - filled.1).max(0.0) };
    let (over, under) = from_start((own.0 + grow_start, own.1 + grow_end));
    (over, under, gap)
}
fn align_annotations(ctx: &mut LayoutCtx<'_>, items: &[Item], atomics: &[Atomic], mode: WritingMode, line: (f32, f32)) {
    let levels = ruby_levels(items, atomics, line);
    if !levels.has_ruby() { return; }
    for item in items {
        if let Item::Atomic(index) = item {
            if let Some(atom) = atomics.get(*index as usize) {
                if let (Some(_), Some(column)) = (atom.ruby, atom.fragment) { levels.align(ctx, column, mode); }
            }
        }
    }
}
fn ruby_levels(items: &[Item], atomics: &[Atomic], line: (f32, f32)) -> crate::fc::ruby::Levels {
    let mut levels = crate::fc::ruby::Levels::new(line);
    for item in items {
        if let Item::Atomic(index) = item {
            if let Some(ruby) = atomics.get(*index as usize).and_then(|atom| atom.ruby.as_ref()) { levels.add(ruby); }
        }
    }
    levels
}
/// Place the floats among `items` in order. One that is already in place stays there.
fn place_floats(items: &[Item], floats: &mut [LineFloat], frame: FloatFrame, exclusions: &mut ExclusionSpace, block: f32) {
    for item in items {
        let Item::Float(index) = item else { continue };
        let Some(float) = floats.get_mut(*index as usize).filter(|float| !float.is_placed()) else { continue };
        float.place(frame, exclusions, block);
    }
}
/// Draw the floats among `items` higher, with their line.
fn raise_floats(items: &[Item], floats: &mut [LineFloat], amount: f32) {
    for item in items {
        let Item::Float(index) = item else { continue };
        if let Some(float) = floats.get_mut(*index as usize) { float.raise(amount); }
    }
}
/// Take the floats among `items` off a line that broke before them, last one first. Returns
/// whether any was on it.
fn withdraw_floats(items: &[Item], floats: &mut [LineFloat], exclusions: &mut ExclusionSpace) -> bool {
    let mut withdrawn = false;
    for item in items.iter().rev() {
        let Item::Float(index) = item else { continue };
        let Some(float) = floats.get_mut(*index as usize).filter(|float| float.is_placed()) else { continue };
        float.withdraw(exclusions);
        withdrawn = true;
    }
    withdrawn
}
/// Move the laid out floats to the positions that breaking the lines gave them.
fn place_line_floats(ctx: &mut LayoutCtx<'_>, s: &mut InlineScratch, style: &BoxStyle, edges: Edges, container: PhysicalSize, scroll: &mut PhysicalSize) {
    for index in 0..s.floats.len() {
        let atom = s.float_atoms[index];
        let (Some(origin), Some(id)) = (s.floats[index].border_origin(), atom.fragment) else { continue };
        let inline = edges.logical.inline_start + origin.inline;
        let block = edges.logical.block_start + origin.block;
        let mut rect = logical_rect(inline, block, atom.inline, atom.block, container, style.writing_mode, style.direction);
        let (dx, dy) = if style.writing_mode.is_vertical() { (atom.offset_y, atom.offset_x) } else { (atom.offset_x, atom.offset_y) };
        rect.x += dx;
        rect.y += dy;
        if let Some(fragment) = ctx.fragments.get_mut(id) {
            fragment.border_rect.x = rect.x;
            fragment.border_rect.y = rect.y;
        }
        s.children.push(id);
        *scroll = PhysicalSize { width: scroll.width.max(rect.x + rect.width), height: scroll.height.max(rect.y + rect.height) };
    }
}
fn clear_after_forced_break(items: &[Item], index: usize, exclusions: &ExclusionSpace, block: f32, block_origin: f32, direction: Direction) -> f32 {
    let Some(Item::Text(atom)) = items.get(index) else { return block };
    let (clear_start, clear_end) = clear_flags(atom.clear, direction);
    if !clear_start && !clear_end {
        return block;
    }
    let cleared = exclusions.clearance_offset(clear_start, clear_end, block_origin + block) - block_origin;
    if cleared > block { cleared } else { block }
}
/// Hide the lines after `limit`, and report whether there were any.
fn clamp(plans: &mut Vec<Plan>, limit: Option<std::num::NonZeroU32>) -> bool {
    let Some(limit) = limit else { return false };
    let limit = usize::try_from(limit.get()).unwrap_or(usize::MAX);
    if plans.iter().filter(|p| p.visible).count() <= limit { return false; }
    let end = plans.iter().enumerate().filter(|(_, p)| p.visible).nth(limit - 1).map_or(plans.len(), |(i, _)| i + 1);
    // The lines after the limit still lay out, so inner boxes keep their full box; only the
    // height and the scroll of the box stop at the clamped line.
    for plan in &mut plans[end..] { plan.hidden = true; }
    if let Some(last) = plans.iter_mut().rev().find(|p| p.visible && !p.hidden) { last.truncated = true; }
    true
}
/// Move the lines of a list item down until the line of its outside marker fits above the first
/// baseline. Returns the block size that the marker gives to an item without a line.
fn make_room_for_marker(ctx: &LayoutCtx<'_>, item: BoxId, s: &mut InlineScratch, style: &BoxStyle) -> f32 {
    let Some(marker) = ctx.line_marker(item) else { return 0.0 };
    let Some(first) = s.plans.iter().find(|plan| plan.visible && !plan.hidden).copied() else { return ctx.marker_line_size(marker) };
    if ctx.shares_strut(marker, item) { return 0.0; }
    let (ascent, descent) = (first.ascent, first.descent);
    let ascent = if style.writing_mode.is_vertical() { (ascent + descent).max(first.height) * 0.5 } else { ascent };
    let push = (ctx.marker_strut(marker).ascent - ascent).max(0.0);
    for plan in &mut s.plans { plan.block += push; }
    0.0
}
fn plan_baseline(style: &BoxStyle, edges: Edges, plan: Plan) -> f32 {
    let (over, under) = (plan.ascent, plan.descent);
    let block_baseline = block_baseline(style.writing_mode, over, under);
    edges.logical.block_start + plan.block + block_baseline
}

#[cfg(test)]
thread_local! { static RENDER_LINE_CALLS: std::cell::Cell<u32> = std::cell::Cell::new(0); }
#[cfg(test)]
pub(crate) fn render_line_calls() -> u32 { RENDER_LINE_CALLS.with(std::cell::Cell::get) }
#[cfg(test)]
pub(crate) fn reset_render_line_calls() { RENDER_LINE_CALLS.with(|count| count.set(0)); }

fn render_line(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    input: LineRenderInput<'_>,
    scroll: &mut PhysicalSize,
) -> Option<LineBox> {
    #[cfg(test)]
    RENDER_LINE_CALLS.with(|count| count.set(count.get() + 1));
    let LineRenderInput { plan, style, edges, container, height, quirks, offset, .. } = input;
    let origin = edges.logical.inline_start + plan.band.0 + plan.indent + align(style, plan) + offset.0;
    let line_direction = if plan.base_rtl { Direction::Rtl } else { Direction::Ltr };
    let block = edges.logical.block_start + plan.block + offset.1;
    let (ascent, descent) = (plan.ascent, plan.descent);
    let line_height = (ascent + descent).max(height);
    if !plan.hidden {
        extend_scroll_for_plan(scroll, plan, style, edges, container, line_height);
    }
    if !s.alignment.groups().is_empty() {
        let line_quirks = quirks && style.display != DisplayMode::ListItem;
        let base = line_base(&ctx.text.fonts, style, line_quirks);
        line_metrics(&s.items, &s.parts_pool, &s.atomics_pool, &s.edges_pool, &mut s.alignment, plan, style, base, height, line_quirks);
        s.alignment.place(ascent, descent);
    }
    if ctx.boxes.has_ruby() { align_annotations(ctx, &s.items[plan.start..plan.end], &s.atomics_pool, style.writing_mode, plan.own_extents); }
    let has_atomic_or_oof = s.items[plan.start..plan.end]
        .iter()
        .any(|i| matches!(i, Item::Atomic(_) | Item::Oof(..) | Item::OofBlock(..)));
    let (item_start, item_len) =
        emit_line_items(ctx, s, input, origin, block, has_atomic_or_oof, ascent, descent, line_height, scroll);
    if !plan.visible { return None; }
    let rect = logical_rect(edges.logical.inline_start + plan.band.0, block, plan.band.1 - plan.band.0, line_height, container, style.writing_mode, line_direction);
    let baseline = if style.writing_mode.is_vertical() && !style.writing_mode.over_is_right() { descent } else { ascent };
    Some(LineBox { rect, baseline, ascent, descent, item_start, item_len, truncated_by_line_clamp: plan.truncated, central_baseline: style.uses_central_baseline() })
}

fn extend_scroll_for_plan(scroll: &mut PhysicalSize, plan: Plan, style: &BoxStyle, edges: Edges, container: PhysicalSize, line_height: f32) {
    let origin = edges.logical.inline_start + plan.band.0 + plan.indent + align(style, plan);
    let block = edges.logical.block_start + plan.block;
    let used = (plan.used - plan.trailing).max(0.0);
    let line_direction = if plan.base_rtl { Direction::Rtl } else { Direction::Ltr };
    let rect = logical_rect(origin, block, used, line_height, container, style.writing_mode, line_direction);
    scroll.width = scroll.width.max(rect.x + rect.width);
    scroll.height = scroll.height.max(rect.y + rect.height);
}

#[derive(Clone, Copy)]
struct EllipsisShape {
    glyph_start: u32,
    glyph_len: u32,
    advance: f32,
    font_id: u32,
    ascent: f32,
    descent: f32,
    is_vertical: bool,
}
#[cold]
#[inline(never)]
fn shape_ellipsis(ctx: &mut LayoutCtx<'_>, s: &mut InlineScratch, style: &BoxStyle) -> Option<EllipsisShape> {
    let fonts = &ctx.text.fonts;
    let resolved = resolve_style_font(fonts, style, Some('\u{2026}'));
    let font = resolved.map(|value| value.id);
    let weight = resolved.map_or(style.font_weight, |value| value.weight);
    let (ascent, descent, _) = part_metrics(fonts, font, style);
    let font_blob = font.and_then(|id| fonts.font_blob(id)).map(|(blob, _)| blob);
    let (font_id, bytes, face) = if fonts.is_empty() {
        (0, &[][..], 0)
    } else {
        let fid = font.map_or(0, FontId::index);
        let (bytes, face) = font.and_then(|id| fonts.font_data(id)).unwrap_or((&[], 0));
        (fid, bytes, face)
    };
    let is_vertical = style.writing_mode.is_vertical();
    let params = ShapeRunParams {
        font_id,
        font_generation: fonts.generation(),
        font_bytes: bytes,
        font_blob,
        face_index: face,
        font_size_px: style.font_size,
        text: "\u{2026}",
        source_offset: 0,
        is_rtl: false,
        is_vertical,
        letter_spacing: style.letter_spacing(),
        word_spacing: style.word_spacing(),
        options: shape_options(style, weight),
    };
    let glyph_start = u32::try_from(s.shaped.glyphs.len()).unwrap_or(u32::MAX);
    let run_index = s.shaped.runs.len();
    let features = shape_features_for(style);
    ctx.text.shaper.shape_run_with_features(params, &features, &mut s.shaped);
    let advance = s.shaped.runs[run_index..].iter().map(|run| run.advance).sum::<f32>();
    let glyph_len = u32::try_from(s.shaped.glyphs.len()).unwrap_or(0).saturating_sub(glyph_start);
    Some(EllipsisShape { glyph_start, glyph_len, advance, font_id, ascent, descent, is_vertical })
}
#[allow(clippy::too_many_arguments)]
fn emit_ellipsis_visual(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    shape: &EllipsisShape,
    cursor: f32,
    block: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    line_ascent: f32,
    line_descent: f32,
    line_height: f32,
) {
    let start = shape.glyph_start as usize;
    let end = start.saturating_add(shape.glyph_len as usize);
    let src = s.shaped.glyphs.get(start..end).unwrap_or(&[]);
    let (glyph_start, glyph_len) = ctx.fragments.push_shaped_glyphs(src, shape.is_vertical);
    let line_block_baseline = block_baseline(style.writing_mode, line_ascent, line_descent);
    let (over, under) = if style.uses_central_baseline() {
        central_split(shape.ascent, shape.descent)
    } else {
        (shape.ascent, shape.descent)
    };
    let block_edge = block_baseline(style.writing_mode, over, under);
    let item_block = block + line_block_baseline - block_edge;
    let rect = physical_inline_rect(cursor, item_block, shape.advance, line_height, container, style.writing_mode, style.direction);
    s.line_items.push(LineItem::TextRun {
        node_id: None,
        generated_by: None,
        font_id: shape.font_id,
        font_size_px: style.font_size,
        glyph_start,
        glyph_len,
        source_start: 0,
        source_end: 0,
        x: rect.x,
        y: rect.y,
        width: shape.advance,
        is_rtl: false,
        is_vertical: shape.is_vertical,
    });
}
#[allow(clippy::too_many_arguments)]
fn emit_line_items(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    input: LineRenderInput<'_>,
    origin: f32,
    block: f32,
    has_atomic_or_oof: bool,
    line_ascent: f32,
    line_descent: f32,
    line_height: f32,
    scroll: &mut PhysicalSize,
) -> (u32, u32) {
    let LineRenderInput { plan, style, edges, container, retain_lines, .. } = input;
    let line_block_baseline = block_baseline(style.writing_mode, line_ascent, line_descent);
    s.line_items.clear();
    let trims = style.white_space.collapses_spaces();
    let share = justify::share_of_gaps(s, style, plan);
    build_visuals(&s.items, &s.parts_pool, &s.atomics_pool, &s.edges_pool, plan, (&s.gaps, share), trims, &mut s.visuals);
    let available = (plan.band.1 - plan.band.0 - plan.indent).max(0.0);
    let ellipsis_needed = (plan.truncated
        || (style.text_overflow_ellipsis() && plan.used - plan.trailing > available + FIT_SLACK))
        && !s.visuals.is_empty();
    let ellipsis = if ellipsis_needed { shape_ellipsis(ctx, s, style) } else { None };
    let simple = !plan.base_rtl
        && !s.has_bidi
        && style.writing_mode != WritingMode::SidewaysLr
        && (!s.has_inline_edges || short_paths());
    #[cfg(test)]
    if simple && s.has_inline_edges { BIDI_SKIP_HITS.with(|count| count.set(count.get() + 1)); }
    if simple {
        s.order.clear();
    } else {
        s.levels.clear();
        s.levels.extend(s.visuals.iter().map(|e| e.level));
        s.line_ranges.clear();
        for visual in &s.visuals {
            match visual.item {
                Visual::Text(item, part_idx) => {
                    let Some(Item::Text(text)) = s.items.get(item) else {
                        s.line_ranges.push((0, 0));
                        continue;
                    };
                    let Some(part) = text.parts(&s.parts_pool).get(part_idx) else {
                        s.line_ranges.push((0, 0));
                        continue;
                    };
                    if part.bidi_only {
                        s.line_ranges.push((0, 0));
                        continue;
                    }
                    let base = part.text_base as usize;
                    let start = base.saturating_add(part.run.source_start as usize).min(s.collapsed_buf.len());
                    let end = base.saturating_add(part.run.source_end as usize).min(s.collapsed_buf.len());
                    s.line_ranges.push((start, end.max(start)));
                }
                Visual::Atomic(item) => {
                    let start = if let Some(Item::Atomic(index)) = s.items.get(item) { s.atomics_pool.get(*index as usize).map_or(0, |atom| atom.bidi_offset as usize) } else { 0 };
                    s.line_ranges.push((start, start + ATOMIC_PLACEHOLDER.len_utf8()));
                }
                Visual::Edge(_) => s.line_ranges.push((0, 0)),
            }
        }
        reset_trailing_line_ws_levels(&s.collapsed_buf, style.direction == Direction::Rtl, &s.line_ranges, &mut s.levels);
        visual_reorder_levels_into(&s.levels, &mut s.order);
        if s.edge_ranges.len() != s.items.len() {
            compute_edge_ranges(&s.items, &s.edges_pool, &mut s.edge_ranges);
        }
        reorder_inline_edges_for_bidi(&s.items, &s.parts_pool, &s.edges_pool, &s.visuals, &mut s.order, (plan.start, plan.end), &s.edge_ranges);
        if style.writing_mode == WritingMode::SidewaysLr { s.order.reverse(); }
    }
    for span in s.active_spans.iter_mut() {
        span.min_x = f32::INFINITY;
        span.max_x = f32::NEG_INFINITY;
    }
    s.item_extents.clear();
    s.item_extents.resize(plan.end.saturating_sub(plan.start), (f32::INFINITY, f32::NEG_INFINITY));
    let line_used = ceil_to_layout_unit(s.visuals.iter().map(|entry| entry.width).sum());
    let container_inline = if style.writing_mode.is_vertical() { container.height } else { container.width };
    let high_start = inline_start_is_high(style.writing_mode, style.direction);
    let start_pad = plan.start_pad;
    let mut cursor = if high_start {
        container_inline - origin - start_pad - line_used
    } else {
        origin + start_pad
    };
    if simple && ellipsis.is_some() {
        s.order.clear();
        s.order.extend(0..s.visuals.len());
    }
    let cut = ellipsis.as_ref().map(|shape| {
        let room = (available - shape.advance).max(0.0);
        let edge = if high_start { container_inline - origin - room } else { origin + room };
        Cut::new(s, Room { line_start: cursor, edge, is_right_to_left: high_start }, shape.advance)
    });
    let left_edge = cursor;
    let mut previous_extra = 0.0f32;
    let order_len = if simple { s.visuals.len() } else { s.order.len() };
    for order_index in 0..order_len {
        let visual_index = if simple {
            order_index
        } else {
            match s.order.get(order_index) {
                Some(&visual_index) => visual_index,
                None => continue,
            }
        };
        let Some(&entry) = s.visuals.get(visual_index) else { continue };
        let shown = cut.as_ref().map_or(Shown::All, |cut| cut.shown.get(visual_index).copied().unwrap_or(Shown::All));
        match entry.item {
            Visual::Text(item, part_idx) if retain_lines => {
                let (x, entry, glyphs) = match shown {
                    Shown::Glyphs(part) => (cursor + part.offset, VisualItem { width: part.width, extra: 0.0, trim_trailing: false, ..entry }, Some(part)),
                    _ => (cursor, entry, None),
                };
                if shown != Shown::Nothing {
                    emit_text_visual(ctx, s, item, part_idx, entry, x, block, container, style, entry.extra == 0.0 && previous_extra == 0.0, line_ascent, line_descent, line_height, glyphs);
                }
            }
            Visual::Atomic(item) => {
                let atom = match s.items.get(item) {
                    Some(Item::Atomic(index)) => s.atomics_pool.get(*index as usize).copied(),
                    _ => None,
                };
                if let Some(atom) = atom {
                    let shift = s.alignment.resolve(atom.shift(style.writing_mode));
                    let cursor_x = cursor + atom.cursor_margin(style.writing_mode) + atom.offset_x;
                    let block_y = block + line_block_baseline + block_shift(style.writing_mode, shift) - atom.baseline + atom.offset_y;
                    emit_atomic_visual(ctx, s, item, cursor_x, block_y, container, style, retain_lines, scroll);
                    if let Some(fragment) = atom.fragment.and_then(|id| ctx.fragments.get_mut(id)) {
                        fragment.set_cut_off(shown == Shown::Nothing);
                    }
                }
            }
            _ => {}
        }
        if let Some((owner, offset, x0, x1)) = visual_item_extent(s, entry, cursor, style.writing_mode) {
            // Relative offsets move a box without making the boxes around it any wider.
            record_item_extent(s, plan, entry, x0 - offset, x1 - offset);
            if let Some(owner) = owner {
                let (x0, x1) = inside_edge_border(s, entry, x0, x1);
                record_relative_line_extent(s, owner, x0, x1);
            }
        }
        previous_extra = entry.extra;
        cursor += entry.width;
    }
    if retain_lines {
        let direction = if plan.base_rtl { Direction::Rtl } else { Direction::Ltr };
        let end = if inline_start_is_high(style.writing_mode, direction) { left_edge } else { cursor };
        emit_newline(s, plan, end, block, container, style, line_ascent, line_descent, line_height);
    }
    let tail_ellipsis = ellipsis.as_ref().map(|shape| (shape.advance, cut.as_ref().map_or(f32::NAN, |cut| cut.at)));
    if let Some((shape, cut)) = ellipsis.as_ref().zip(cut) {
        emit_ellipsis_visual(ctx, s, shape, cut.at, block, container, style, line_ascent, line_descent, line_height);
    }
    record_relative_fragments(s, ctx.boxes, &ctx.text.fonts, block, line_ascent, line_descent, container, style);
    apply_line_span_decorations(s, plan, block, line_ascent, line_descent, container, style, tail_ellipsis);
    if has_atomic_or_oof {
        collect_line_oofs(s, ctx.boxes, plan, origin, block, line_height, edges, container, style.writing_mode, style.direction, (trims, share));
    }
    if retain_lines { ctx.fragments.push_line_items(&s.line_items) } else { (0, 0) }
}

fn content_level(item: &Item, pool: &[Part], atomics: &[Atomic], first: bool) -> Option<u8> {
    match item {
        Item::Text(text) => {
            let parts = text.parts(pool);
            if first {
                parts.iter().find(|part| !part.bidi_only).map(|part| part.level)
            } else {
                parts.iter().rev().find(|part| !part.bidi_only).map(|part| part.level)
            }
        }
        Item::Atomic(index) => atomics.get(*index as usize).map(|atom| atom.level),
        _ => None,
    }
}
fn assign_edge_levels(items: &mut [Item], edges: &mut [Edge], pool: &[Part], atomics: &[Atomic], stack: &mut Vec<usize>, pairs: &mut Vec<(usize, usize)>) {
    stack.clear();
    pairs.clear();
    if edges.is_empty() { return; }
    for (index, item) in items.iter().enumerate() {
        match item {
            Item::Edge(edge) if edges.get(*edge as usize).is_some_and(|edge| edge.start) => stack.push(index),
            Item::Edge(_) => if let Some(start) = stack.pop() { pairs.push((start, index)); },
            _ => {}
        }
    }
    for &(start, end) in pairs.iter() {
        let first = (start + 1..end).find_map(|i| content_level(items.get(i)?, pool, atomics, true));
        let last = (start + 1..end).rev().find_map(|i| content_level(items.get(i)?, pool, atomics, false));
        if let Some(level) = first {
            if let Some(Item::Edge(index)) = items.get(start) {
                if let Some(edge) = edges.get_mut(*index as usize) { edge.level = level; }
            }
        }
        if let Some(level) = last {
            if let Some(Item::Edge(index)) = items.get(end) {
                if let Some(edge) = edges.get_mut(*index as usize) { edge.level = level; }
            }
        }
    }
}

#[inline]
fn mark_seen(s: &mut InlineScratch, node_id: NodeId) {
    if s.seen_nodes.last() != Some(&node_id) {
        s.seen_nodes.push(node_id);
    }
}

fn compute_edge_ranges(items: &[Item], edges: &[Edge], ranges: &mut Vec<(usize, usize)>) {
    ranges.clear();
    ranges.resize(items.len(), (0, 0));
    if !items
        .iter()
        .any(|item| matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| edge.node_id.is_some())))
    {
        return;
    }
    let mut last_start: FxHashMap<NodeId, usize> = FxHashMap::default();
    for (idx, item) in items.iter().enumerate() {
        let Item::Edge(index) = item else { continue };
        let Some(edge) = edges.get(*index as usize) else { continue };
        let Some(node) = edge.node_id else { continue };
        if edge.start { last_start.insert(node, idx); } else { ranges[idx] = (last_start.get(&node).copied().unwrap_or(0), idx); }
    }
    let mut next_end: FxHashMap<NodeId, usize> = FxHashMap::default();
    for (idx, item) in items.iter().enumerate().rev() {
        let Item::Edge(index) = item else { continue };
        let Some(edge) = edges.get(*index as usize) else { continue };
        let Some(node) = edge.node_id else { continue };
        if edge.start { ranges[idx] = (idx, next_end.get(&node).copied().unwrap_or(items.len())); } else { next_end.insert(node, idx); }
    }
}

fn visual_content_item(items: &[Item], pool: &[Part], visual: Visual) -> Option<usize> {
    match visual {
        Visual::Text(item, part_idx) => {
            let Some(Item::Text(text)) = items.get(item) else { return None };
            let part = text.parts(pool).get(part_idx)?;
            (!part.bidi_only).then_some(item)
        }
        Visual::Edge(item) | Visual::Atomic(item) => Some(item),
    }
}

fn inner_visual_span(
    items: &[Item],
    pool: &[Part],
    visuals: &[VisualItem],
    order: &[usize],
    lo: usize,
    hi: usize,
) -> Option<(usize, usize)> {
    let mut bounds: Option<(usize, usize)> = None;
    for (pos, &visual_idx) in order.iter().enumerate() {
        let Some(vi_item) = visual_content_item(items, pool, visuals[visual_idx].item) else { continue };
        if vi_item > lo && vi_item < hi {
            bounds = Some(bounds.map_or((pos, pos), |(min_p, max_p)| (min_p.min(pos), max_p.max(pos))));
        }
    }
    bounds
}

fn place_empty_span_edge(
    visuals: &[VisualItem],
    order: &mut Vec<usize>,
    visual_idx: usize,
    partner_item: usize,
    line_left: bool,
) {
    let Some(cur_pos) = order.iter().position(|&v| v == visual_idx) else { return };
    let Some(partner_pos) = order.iter().position(|&v| matches!(visuals[v].item, Visual::Edge(i) if i == partner_item)) else { return };
    if line_left && cur_pos > partner_pos {
        order.remove(cur_pos);
        order.insert(partner_pos, visual_idx);
    } else if !line_left && cur_pos < partner_pos {
        order.remove(cur_pos);
        order.insert(partner_pos, visual_idx);
    }
}

const NO_VISUAL: u32 = u32::MAX;
const SMALL_EDGE_REORDER: usize = 16;

const NO_NODE: u32 = u32::MAX;

struct InlineOrder {
    prev: Vec<u32>,
    next: Vec<u32>,
    label: Vec<u128>,
    head: u32,
}

impl InlineOrder {
    fn new(order: &[usize]) -> Self {
        let n = order.len();
        let (mut prev, mut next) = (vec![NO_NODE; n], vec![NO_NODE; n]);
        for (i, &v) in order.iter().enumerate() {
            if i > 0 { prev[v] = order[i - 1] as u32; }
            if i + 1 < n { next[v] = order[i + 1] as u32; }
        }
        let mut seq = Self { prev, next, label: vec![0; n], head: if n == 0 { NO_NODE } else { order[0] as u32 } };
        seq.relabel();
        seq
    }
    fn relabel(&mut self) {
        let (step, mut cur, mut i) = (u128::MAX / (self.prev.len() as u128 + 1), self.head, 1u128);
        while cur != NO_NODE { self.label[cur as usize] = step * i; i += 1; cur = self.next[cur as usize]; }
    }
    fn link(&mut self, v: u32, prev: u32, next: u32) {
        (self.prev[v as usize], self.next[v as usize]) = (prev, next);
        if prev != NO_NODE { self.next[prev as usize] = v; } else { self.head = v; }
        if next != NO_NODE { self.prev[next as usize] = v; }
        let (lo, hi) = (if prev == NO_NODE { 0 } else { self.label[prev as usize] }, if next == NO_NODE { u128::MAX } else { self.label[next as usize] });
        if hi > lo + 1 { self.label[v as usize] = lo + (hi - lo) / 2; } else { self.relabel(); }
    }
    fn remove(&mut self, v: u32) {
        let (p, n) = (self.prev[v as usize], self.next[v as usize]);
        if p != NO_NODE { self.next[p as usize] = n; } else { self.head = n; }
        if n != NO_NODE { self.prev[n as usize] = p; }
    }
    fn insert_before(&mut self, v: u32, anchor: u32) { let p = self.prev[anchor as usize]; self.link(v, p, anchor); }
    fn insert_after(&mut self, v: u32, anchor: u32) { let n = self.next[anchor as usize]; self.link(v, anchor, n); }
    fn place(&mut self, v: u32, anchor: u32, before: bool) { self.remove(v); if before { self.insert_before(v, anchor); } else { self.insert_after(v, anchor); } }
    fn before(&self, a: u32, b: u32) -> bool { self.label[a as usize] < self.label[b as usize] }
    fn write_to(&self, out: &mut Vec<usize>) {
        out.clear();
        let mut cur = self.head;
        while cur != NO_NODE { out.push(cur as usize); cur = self.next[cur as usize]; }
    }
}

fn pick_before(a: u32, b: u32, order: &InlineOrder) -> u32 {
    if a == NO_VISUAL || b == NO_VISUAL { return if a == NO_VISUAL { b } else { a }; }
    if order.before(a, b) { a } else { b }
}

fn pick_after(a: u32, b: u32, order: &InlineOrder) -> u32 {
    if a == NO_VISUAL || b == NO_VISUAL { return if a == NO_VISUAL { b } else { a }; }
    if order.before(a, b) { b } else { a }
}

fn inner_visual_bounds(min_tree: &[u32], max_tree: &[u32], base: usize, order: &InlineOrder, ql: usize, qr: usize) -> (u32, u32) {
    let (mut l, mut r) = (ql + base, qr + base);
    let (mut min_v, mut max_v) = (NO_VISUAL, NO_VISUAL);
    while l < r {
        if l & 1 == 1 { min_v = pick_before(min_v, min_tree[l], order); max_v = pick_after(max_v, max_tree[l], order); l += 1; }
        if r & 1 == 1 { r -= 1; min_v = pick_before(min_v, min_tree[r], order); max_v = pick_after(max_v, max_tree[r], order); }
        l >>= 1; r >>= 1;
    }
    (min_v, max_v)
}

fn update_span_tree(min_tree: &mut [u32], max_tree: &mut [u32], base: usize, order: &InlineOrder, offset: usize, v: u32) {
    let mut i = base + offset;
    min_tree[i] = v;
    max_tree[i] = v;
    i >>= 1;
    while i > 0 {
        min_tree[i] = pick_before(min_tree[2 * i], min_tree[2 * i + 1], order);
        max_tree[i] = pick_after(max_tree[2 * i], max_tree[2 * i + 1], order);
        i >>= 1;
    }
}

fn reorder_small(items: &[Item], pool: &[Part], visuals: &[VisualItem], order: &mut Vec<usize>, edges: &[(usize, usize, usize, usize, usize, bool)]) {
    for &(_, item_idx, visual_idx, lo, hi, line_left) in edges {
        let Some((min_pos, max_pos)) = inner_visual_span(items, pool, visuals, order, lo, hi) else {
            let partner = if item_idx == lo { hi } else { lo };
            place_empty_span_edge(visuals, order, visual_idx, partner, line_left);
            continue;
        };
        let Some(cur_pos) = order.iter().position(|&v| v == visual_idx) else { continue };
        order.remove(cur_pos);
        let target = if line_left { if cur_pos < min_pos { min_pos - 1 } else { min_pos } } else { if cur_pos < max_pos { max_pos } else { max_pos + 1 } };
        order.insert(target, visual_idx);
    }
}

#[cold]
#[inline(never)]
fn reorder_large(items: &[Item], pool: &[Part], visuals: &[VisualItem], order: &mut Vec<usize>, item_range: (usize, usize), edges: &[(usize, usize, usize, usize, usize, bool)]) {
    let (start, end) = item_range;
    let n_items = end.saturating_sub(start);
    if n_items == 0 { return; }
    let mut base = 1usize;
    while base < n_items { base <<= 1; }
    let mut min_tree = vec![NO_VISUAL; base * 2];
    let mut max_tree = vec![NO_VISUAL; base * 2];
    let mut edge_visual = vec![NO_VISUAL; n_items];
    let mut seq = InlineOrder::new(order);
    for &visual_idx in order.iter() {
        let visual = visuals[visual_idx].item;
        if let Visual::Edge(item_idx) = visual {
            if item_idx >= start && item_idx < end { edge_visual[item_idx - start] = visual_idx as u32; }
        }
        let Some(item_idx) = visual_content_item(items, pool, visual) else { continue };
        if item_idx < start || item_idx >= end { continue; }
        let leaf = base + item_idx - start;
        if min_tree[leaf] == NO_VISUAL { min_tree[leaf] = visual_idx as u32; }
        max_tree[leaf] = visual_idx as u32;
    }
    for i in (1..base).rev() {
        min_tree[i] = pick_before(min_tree[2 * i], min_tree[2 * i + 1], &seq);
        max_tree[i] = pick_after(max_tree[2 * i], max_tree[2 * i + 1], &seq);
    }
    for &(_, item_idx, visual_idx, lo, hi, line_left) in edges {
        let v = visual_idx as u32;
        let (ql, qr) = ((lo + 1).max(start), hi.min(end));
        let inner = if ql < qr { inner_visual_bounds(&min_tree, &max_tree, base, &seq, ql - start, qr - start) } else { (NO_VISUAL, NO_VISUAL) };
        let moved = if inner.0 != NO_VISUAL {
            seq.place(v, if line_left { inner.0 } else { inner.1 }, line_left);
            true
        } else {
            let partner = if item_idx == lo { hi } else { lo };
            let Some(partner_v) = partner.checked_sub(start).and_then(|off| edge_visual.get(off).copied()).filter(|&p| p != NO_VISUAL && p != v) else { continue; };
            let move_edge = if line_left { !seq.before(v, partner_v) } else { seq.before(v, partner_v) };
            if move_edge { seq.place(v, partner_v, line_left); }
            move_edge
        };
        if moved {
            if let Some(off) = item_idx.checked_sub(start).filter(|&off| off < n_items) {
                update_span_tree(&mut min_tree, &mut max_tree, base, &seq, off, v);
            }
        }
    }
    seq.write_to(order);
}

// CSS2.1 §8.6: place line-left/line-right inline box edges at visual box extremes.
fn reorder_inline_edges_for_bidi(items: &[Item], pool: &[Part], edge_pool: &[Edge], visuals: &[VisualItem], order: &mut Vec<usize>, item_range: (usize, usize), ranges: &[(usize, usize)]) {
    let mut edges: SmallVec<[(usize, usize, usize, usize, usize, bool); 8]> = SmallVec::new();
    for (visual_idx, entry) in visuals.iter().enumerate() {
        let Visual::Edge(item_idx) = entry.item else { continue };
        let Some(Item::Edge(index)) = items.get(item_idx).copied() else { continue };
        let Some(edge) = edge_pool.get(index as usize) else { continue };
        if edge.node_id.is_none() { continue; }
        let (lo, hi) = ranges.get(item_idx).copied().unwrap_or((item_idx, item_idx));
        edges.push((hi.saturating_sub(lo), item_idx, visual_idx, lo, hi, edge.is_line_left()));
    }
    if edges.is_empty() { return; }
    sort_keyed(&mut edges, &mut |edge| (edge.0, edge.1));
    if edges.len() <= SMALL_EDGE_REORDER {
        reorder_small(items, pool, visuals, order, &edges);
    } else {
        reorder_large(items, pool, visuals, order, item_range, &edges);
    }
}

fn visual_item_extent(s: &InlineScratch, entry: VisualItem, cursor: f32, mode: WritingMode) -> Option<(Option<NodeId>, f32, f32, f32)> {
    match entry.item {
        Visual::Text(item, part_idx) => {
            let Some(Item::Text(text)) = s.items.get(item) else { return None };
            let part = text.parts(&s.parts_pool).get(part_idx)?;
            if part.bidi_only { return None; }
            let shift = part.offset_x;
            Some((part.span_owner, shift, cursor + shift, cursor + shift + entry.width))
        }
        Visual::Edge(item) => {
            let Some(Item::Edge(index)) = s.items.get(item).copied() else { return None };
            let edge = s.edges_pool.get(index as usize)?;
            let margin_first = if mode == WritingMode::SidewaysLr { !edge.is_line_left() } else { edge.is_line_left() };
            let (x0, x1) = if margin_first {
                (cursor + edge.margin + edge.offset_x, cursor + entry.width + edge.offset_x)
            } else {
                (cursor + edge.offset_x, cursor + (entry.width - edge.margin).max(0.0) + edge.offset_x)
            };
            let owner = edge.node_id.filter(|node| s.relative_owners.contains_key(node));
            Some((owner, edge.offset_x, x0, x1))
        }
        Visual::Atomic(item) => {
            let Some(Item::Atomic(index)) = s.items.get(item).copied() else { return None };
            let atom = s.atomics_pool.get(index as usize)?;
            let start = cursor + atom.cursor_margin(mode) + atom.offset_x;
            Some((atom.span_owner, atom.offset_x, start, start + atom.inline))
        }
    }
}

/// Exclude an edge's border: containing blocks are padding boxes, decorations are border boxes.
fn inside_edge_border(s: &InlineScratch, entry: VisualItem, x0: f32, x1: f32) -> (f32, f32) {
    let Visual::Edge(item) = entry.item else { return (x0, x1) };
    let Some(Item::Edge(index)) = s.items.get(item) else { return (x0, x1) };
    let Some(edge) = s.edges_pool.get(*index as usize) else { return (x0, x1) };
    if edge.is_line_left() { (x0 + edge.border, x1) } else { (x0, x1 - edge.border) }
}

fn record_item_extent(s: &mut InlineScratch, plan: Plan, entry: VisualItem, x0: f32, x1: f32) {
    let item = match entry.item {
        Visual::Text(item, _) | Visual::Edge(item) | Visual::Atomic(item) => item,
    };
    let Some(offset) = item.checked_sub(plan.start) else { return };
    let Some(slot) = s.item_extents.get_mut(offset) else { return };
    slot.0 = slot.0.min(x0);
    slot.1 = slot.1.max(x1);
}

fn record_relative_line_extent(s: &mut InlineScratch, owner: NodeId, x0: f32, x1: f32) {
    let Some(state) = s.relative_owners.get_mut(&owner) else { return };
    if state.line.is_none() { s.relative_line_owners.push(owner); }
    let (min_x, max_x) = state.line.unwrap_or((x0, x1));
    state.line = Some((min_x.min(x0), max_x.max(x1)));
}

fn record_relative_fragments(
    s: &mut InlineScratch,
    boxes: &BoxTree,
    fonts: &wave_text::fonts::FontRegistry,
    block: f32,
    line_ascent: f32,
    line_descent: f32,
    container: PhysicalSize,
    style: &BoxStyle,
) {
    for owner in s.relative_line_owners.drain(..) {
        let Some(state) = s.relative_owners.get_mut(&owner) else { continue };
        let Some((min_x, max_x)) = state.line.take() else { continue };
        let (mut ascent, mut descent, pad) = {
            let st = style_by_id(boxes, &s.dom_styles, state.style_id);
            let fm = style_font_metrics(fonts, st);
            let basis = if style.writing_mode.is_vertical() { container.height } else { container.width };
            let (a, d) = if style.uses_central_baseline() {
                central_split(fm.ascent, fm.descent)
            } else {
                (fm.ascent, fm.descent)
            };
            (a, d, padding(st, Some(basis)))
        };
        let pad_log = pad.to_logical(style.writing_mode, style.direction);
        let pb_over = block_baseline(style.writing_mode, pad_log.block_start, pad_log.block_end);
        let pb_under = block_baseline(style.writing_mode, pad_log.block_end, pad_log.block_start);
        ascent += pb_over;
        descent += pb_under;
        let shift = s.alignment.resolve(state.base);
        let baseline = block + block_baseline(style.writing_mode, line_ascent, line_descent) + block_shift(style.writing_mode, shift) + state.offset_y;
        let edge = block_baseline(style.writing_mode, ascent, descent);
        let start = baseline - edge;
        let size = (ascent + descent).max(0.0);
        let inline_len = (max_x - min_x).max(0.0);
        if style.writing_mode.is_vertical() {
            let x = if style.writing_mode.starts_right() {
                container.width - start - size
            } else {
                start
            };
            state.add_fragment(PhysicalRect { x, y: min_x, width: size, height: inline_len });
        } else {
            state.add_fragment(PhysicalRect { x: min_x, y: start, width: inline_len, height: size });
        }
    }
}

fn relative_cb_rect(owner: &RelativeOwner, direction: Direction, mode: WritingMode) -> Option<PhysicalRect> {
    let (first, last) = owner.ends?;
    let ((x0, y0), (x1, y1)) = (owner.min, owner.max);
    if mode.is_vertical() {
        let (top, bottom) = if direction == Direction::Rtl { (last.y, first.y + first.height) } else { (first.y, last.y + last.height) };
        return Some(PhysicalRect { x: x0, y: top.min(bottom), width: (x1 - x0).max(0.0), height: (bottom - top).max(0.0) });
    }
    let (left, right) = if direction == Direction::Rtl { (last.x, first.x + first.width) } else { (first.x, last.x + last.width) };
    Some(PhysicalRect { x: left, y: y0, width: (right - left).max(0.0), height: (y1 - y0).max(0.0) })
}

fn absorb_span_extents(spans: &mut [ActiveSpan], x0: f32, x1: f32) {
    for span in spans {
        span.min_x = span.min_x.min(x0);
        span.max_x = span.max_x.max(x1);
    }
}

/// Block-axis range of a span's own padding, border and font box on this line.
fn span_own_range(span: &ActiveSpan, block: f32, line_ascent: f32, line_descent: f32, mode: WritingMode) -> (f32, f32) {
    let baseline = block + block_baseline(mode, line_ascent, line_descent) + block_shift(mode, span.shift) + span.offset_y;
    let top = baseline - block_baseline(mode, span.ascent, span.descent);
    (top, top + (span.ascent + span.descent).max(0.0))
}

/// The range a span reports: a plain span reports the union with its children's border boxes, and
/// any other span only its own box. A span for which that differs is noted in `wide`.
fn span_report_range(wide: &mut Vec<NodeId>, span: &ActiveSpan, block: f32, line_ascent: f32, line_descent: f32, mode: WritingMode) -> (f32, f32) {
    let own = span_own_range(span, block, line_ascent, line_descent, mode);
    let joined = if span.union_ok { (span.top, span.bottom) } else { own };
    if joined != own { wide.extend(span.node); }
    if span.plain { joined } else { own }
}

/// Close span `span` into its parent span on this line: a child that counts widens the parent's
/// rect, and one that does not keeps the parent from reporting any union at all. The inline axis
/// needs no push, since the parent already took in the child's edges; its relative offset leaves
/// the boxes around it unmoved.
fn push_span_up(spans: &mut [ActiveSpan], index: usize, span: &ActiveSpan, range: (f32, f32)) {
    let Some(parent) = index.checked_sub(1).and_then(|parent| spans.get_mut(parent)) else { return };
    if span.counts_up {
        parent.top = parent.top.min(range.0);
        parent.bottom = parent.bottom.max(range.1);
    } else if span.node.is_some() || span.has_margin {
        parent.union_ok = false;
    }
}

fn apply_line_span_decorations(s: &mut InlineScratch, plan: Plan, block: f32, line_ascent: f32, line_descent: f32, container: PhysicalSize, style: &BoxStyle, ellipsis: Option<(f32, f32)>) {
    let mode = style.writing_mode;
    // A span that continues from the previous line starts this one with its own box alone.
    for span in &mut s.active_spans {
        span.shift = s.alignment.resolve(span.base);
        (span.top, span.bottom) = span_own_range(span, block, line_ascent, line_descent, mode);
        span.union_ok = true;
    }
    // Clone edges open at the start of this line stack outside each other.
    let mut start_sum = 0.0f32;
    for span in s.active_spans.iter_mut().rev() {
        if span.clone { start_sum += span.clone_start; }
        span.carried_start = start_sum;
    }
    for index in 0..plan.end.saturating_sub(plan.start) {
        let (x0, x1) = s.item_extents[index];
        if x0 > x1 {
            continue;
        }
        match s.items.get(plan.start + index).copied() {
            Some(Item::Edge(index)) if s.edges_pool.get(index as usize).is_some_and(|edge| edge.start) => {
                let Some(edge) = s.edges_pool.get(index as usize).copied() else { continue };
                absorb_span_extents(&mut s.active_spans, x0, x1);
                let mut span = ActiveSpan { node: edge.node_id, generated_by: edge.generated_by, min_x: x0, max_x: x1, opacity: edge.opacity, offset_x: edge.offset_x, offset_y: edge.offset_y, ascent: edge.ascent, descent: edge.descent, base: edge.base, shift: s.alignment.resolve(edge.base), cut_start: edge.cut_start, clone: edge.clone, clone_start: edge.width, clone_end: edge.other_width, carried_start: 0.0, carried_end: 0.0, carried: false, before: 0.0, plain: edge.plain, stand_in: edge.stand_in, counts_up: edge.counts_up, has_margin: edge.has_margin, union_ok: true, top: 0.0, bottom: 0.0 };
                (span.top, span.bottom) = span_own_range(&span, block, line_ascent, line_descent, mode);
                s.active_spans.push(span);
            }
            Some(Item::Edge(index)) => {
                let Some(edge) = s.edges_pool.get(index as usize).copied() else { continue };
                absorb_span_extents(&mut s.active_spans, x0, x1);
                let is_own = |span: &ActiveSpan| span.node == edge.node_id && span.generated_by == edge.generated_by;
                let Some(pos) = s.active_spans.iter().rposition(is_own) else { continue };
                let mut span = s.active_spans.remove(pos);
                if span.clone && span.carried {
                    span.min_x -= span.carried_start;
                }
                if let Some((advance, at)) = ellipsis {
                    if span.plain && (span.max_x - at).abs() <= FIT_SLACK {
                        span.max_x += advance;
                    }
                }
                let range = span_report_range(&mut s.wide_spans, &span, block, line_ascent, line_descent, mode);
                push_span_up(&mut s.active_spans, pos, &span, range);
                emit_span_decoration(s, span, range, container, style, edge.cut_end);
            }
            _ => absorb_span_extents(&mut s.active_spans, x0, x1),
        }
    }
    let mut end_sum = 0.0f32;
    for span in s.active_spans.iter_mut().rev() {
        if span.clone { end_sum += span.clone_end; }
        span.carried_end = end_sum;
    }
    for index in (0..s.active_spans.len()).rev() {
        let mut span = s.active_spans[index];
        if span.max_x < span.min_x {
            continue;
        }
        if span.clone && span.carried {
            span.min_x -= span.carried_start;
        }
        if let Some((advance, at)) = ellipsis {
            if span.plain && (span.max_x - at).abs() <= FIT_SLACK {
                span.max_x += advance;
            }
        }
        if span.clone {
            span.max_x += span.carried_end;
        }
        let width = (span.max_x - span.min_x).max(0.0);
        let range = span_report_range(&mut s.wide_spans, &span, block, line_ascent, line_descent, mode);
        push_span_up(&mut s.active_spans, index, &span, range);
        emit_span_decoration(s, span, range, container, style, true);
        s.active_spans[index].cut_start = true;
        s.active_spans[index].carried = true;
        s.active_spans[index].before += width;
    }
}

fn emit_span_decoration(
    s: &mut InlineScratch,
    span: ActiveSpan,
    range: (f32, f32),
    container: PhysicalSize,
    style: &BoxStyle,
    cut_end: bool,
) {
    let x = span.min_x + span.offset_x;
    let width = (span.max_x - span.min_x).max(0.0);
    let rect = physical_inline_rect(x, range.0, width, (range.1 - range.0).max(0.0), container, style.writing_mode, style.direction);
    s.line_items.push(LineItem::InlineBoxDecoration { node_id: span.node, generated_by: span.generated_by, rect, margin_offset_x: 0.0, opacity: span.opacity, cut_start: span.cut_start, cut_end, before: span.before, stand_in: span.stand_in });
    if let Some(node_id) = span.node { mark_seen(s, node_id); }
}

#[allow(clippy::too_many_arguments)]
fn emit_text_visual(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    item: usize,
    part_idx: usize,
    entry: VisualItem,
    cursor: f32,
    block: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    allow_merge: bool,
    line_ascent: f32,
    line_descent: f32,
    line_height: f32,
    shown: Option<ShownGlyphs>,
) {
    let Some(Item::Text(atom)) = s.items.get(item) else { return };
    let part = &atom.parts(&s.parts_pool)[part_idx];
    if part.hidden && part.node_id.is_none() { return; }
    if part.bidi_only { return; }
    let shift = s.alignment.resolve(part.base);
    let start = usize::try_from(part.run.glyph_start).unwrap_or(0);
    let end = start.saturating_add(part.run.glyph_len as usize);
    let src = s.shaped.glyphs.get(start..end).unwrap_or(&[]);
    let src = shown.map_or(src, |glyphs| src.get(glyphs.first..glyphs.first + glyphs.count).unwrap_or(src));
    let needs_mut = part.tab.is_some()
        || (entry.trim_trailing && part.trailing_len > 0)
        || entry.extra > 0.0
        || shift != 0.0
        || part.offset_y != 0.0;
    let (glyph_start, glyph_len) = if !needs_mut {
        ctx.fragments.push_shaped_glyphs(src, part.run.is_vertical)
    } else {
        s.glyph_tmp.clear();
        s.glyph_tmp.extend_from_slice(src);
        if part.tab.is_some() { set_tab_advance(&mut s.glyph_tmp, entry.width, part.run.is_vertical); }
        if entry.trim_trailing && part.trailing_len > 0 { trim_glyphs(&mut s.glyph_tmp, part.trailing_start, part.trailing_len, part.run.is_vertical); }
        if entry.extra > 0.0 {
            let gaps = justify::range_of(&s.gaps, (item, Some(part_idx)));
            justify::widen(&mut s.glyph_tmp, &s.gaps[gaps], &part.run, entry.extra);
        }
        if part.offset_y != 0.0 {
            if part.run.is_vertical {
                // Glyphs are turned a quarter clockwise, so their y axis points to the left.
                for glyph in &mut s.glyph_tmp { glyph.y_offset -= part.offset_y; }
            } else {
                for glyph in &mut s.glyph_tmp { glyph.y_offset += part.offset_y; }
            }
        }
        if shift != 0.0 { shift_glyphs(&mut s.glyph_tmp, shift, style.writing_mode); }
        let sum: f32 = s.glyph_tmp.iter().map(|g| if part.run.is_vertical { g.y_advance } else { g.x_advance }).sum();
        let delta = entry.width - sum + 1e-4;
        if let Some(last) = s.glyph_tmp.last_mut() {
            if part.run.is_vertical { last.y_advance += delta; } else { last.x_advance += delta; }
        }
        ctx.fragments.push_shaped_glyphs(&s.glyph_tmp, part.run.is_vertical)
    };
    let line_block_baseline = block_baseline(style.writing_mode, line_ascent, line_descent);
    let (over, under) = if style.uses_central_baseline() {
        central_split(part.ascent, part.descent)
    } else {
        (part.ascent, part.descent)
    };
    let block_edge = block_baseline(style.writing_mode, over, under);
    let item_block = block + part.offset_y + line_block_baseline + block_shift(style.writing_mode, shift) - block_edge;
    let rect = physical_inline_rect(cursor + part.offset_x, item_block, entry.width, line_height, container, style.writing_mode, style.direction);
    let can_merge = allow_merge && part.offset_x == 0.0 && part.offset_y == 0.0 && shift == 0.0 && !part.soft_hyphen;
    let mut run = part.run;
    let node_id = part.node_id;
    let generated_by = s.generated_text_box(part).or(part.first_line);
    let source_offset = s.source_offset(part.text_base);
    if let Some(node_id) = node_id { mark_seen(s, node_id); }
    if source_offset > 0 {
        ctx.fragments.shift_glyph_clusters(glyph_start, glyph_len, source_offset);
        run.source_start = run.source_start.saturating_add(source_offset);
        run.source_end = run.source_end.saturating_add(source_offset);
    }
    if !(can_merge && coalesce_text_run(&mut s.line_items, &run, node_id, generated_by, glyph_start, glyph_len, rect, entry.width)) {
        s.line_items.push(LineItem::TextRun { node_id, generated_by, font_id: run.font_id, font_size_px: run.font_size_px, glyph_start, glyph_len, source_start: run.source_start, source_end: run.source_end, x: rect.x, y: rect.y, width: entry.width, is_rtl: run.is_rtl, is_vertical: run.is_vertical });
    }
}
/// Leave an empty run where a line ends in a `<br>` or a kept newline. It draws nothing, but both
/// have a rect there that no glyph could give.
#[allow(clippy::too_many_arguments)]
fn emit_newline(
    s: &mut InlineScratch,
    plan: Plan,
    end: f32,
    block: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    line_ascent: f32,
    line_descent: f32,
    line_height: f32,
) {
    let last = plan.end.checked_sub(1).and_then(|last| s.items.get(last)).copied();
    let Some(Item::Text(TextAtom { newline: Some((node_id, source)), break_metrics: (over, under), .. })) = last else { return };
    let mode = style.writing_mode;
    let (over, under) = if style.uses_central_baseline() { central_split(over, under) } else { (over, under) };
    let item_block = block + block_baseline(mode, line_ascent, line_descent) - block_baseline(mode, over, under);
    let rect = physical_inline_rect(end, item_block, 0.0, line_height, container, mode, style.direction);
    mark_seen(s, node_id);
    s.line_items.push(LineItem::TextRun { node_id: Some(node_id), generated_by: None, font_id: u32::MAX, font_size_px: 0.0, glyph_start: 0, glyph_len: 0, source_start: source, source_end: source.saturating_add(1), x: rect.x, y: rect.y, width: 0.0, is_rtl: false, is_vertical: mode.is_vertical() });
}
fn shift_glyphs(glyphs: &mut [ShapedGlyph], shift: f32, mode: WritingMode) {
    let vertical = mode.is_vertical();
    let sign = if vertical && !mode.over_is_right() { -1.0 } else { 1.0 };
    for glyph in glyphs {
        if vertical { glyph.y_offset += shift * sign; } else { glyph.y_offset += shift; }
    }
}
fn coalesce_text_run(items: &mut [LineItem], run: &ShapedRun, node_id: Option<NodeId>, generated: Option<BoxId>, glyph_start: u32, glyph_len: u32, rect: PhysicalRect, width: f32) -> bool {
    if run.is_rtl { return false; }
    let Some(LineItem::TextRun { node_id: prev_node, generated_by, font_id, font_size_px, glyph_start: prev_start, glyph_len: prev_len, source_end, x, y, width: prev_width, is_rtl, is_vertical, .. }) = items.last_mut() else { return false; };
    if *is_rtl || *is_vertical != run.is_vertical { return false; }
    if *prev_node != node_id || *generated_by != generated || *font_id != run.font_id || font_size_px.to_bits() != run.font_size_px.to_bits() { return false; }
    if prev_start.checked_add(*prev_len) != Some(glyph_start) || *source_end > run.source_start { return false; }
    let aligned = if run.is_vertical {
        x.to_bits() == rect.x.to_bits() && (*y + *prev_width - rect.y).abs() < 1e-3
    } else {
        y.to_bits() == rect.y.to_bits() && (*x + *prev_width - rect.x).abs() < 1e-3
    };
    if !aligned { return false; }
    *prev_len = prev_len.saturating_add(glyph_len);
    *prev_width += width;
    *source_end = run.source_end;
    true
}

#[allow(clippy::too_many_arguments)]
fn emit_atomic_visual(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    item: usize,
    cursor: f32,
    block: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    retain_lines: bool,
    scroll: &mut PhysicalSize,
) {
    let Some(Item::Atomic(index)) = s.items.get(item).copied() else { return };
    let Some(atom) = s.atomics_pool.get(index as usize).copied() else { return };
    let rect = physical_inline_rect(cursor, block, atom.inline, atom.block, container, style.writing_mode, style.direction);
    let Some(id) = atom.fragment else { return };
    if let Some(fragment) = ctx.fragments.get_mut(id) {
        fragment.border_rect.x = rect.x;
        fragment.border_rect.y = rect.y;
    }
    s.children.push(id);
    *scroll = PhysicalSize { width: scroll.width.max(rect.x + rect.width), height: scroll.height.max(rect.y + rect.height) };
    if retain_lines {
        s.line_items.push(LineItem::AtomicBox { fragment_id: id, x: rect.x, y: rect.y });
    }
}

impl Atomic {
    #[inline]
    fn over_under(&self, mode: WritingMode) -> (f32, f32) {
        if mode.block_start_is_over() {
            (self.margin_before + self.baseline, self.block + self.margin_after - self.baseline)
        } else {
            (self.block + self.margin_after - self.baseline, self.margin_before + self.baseline)
        }
    }
    /// The part of the line that no annotation may use. It is as tall as the padding box, but it
    /// starts where the margin box does, so an annotation of the next line may use the rest.
    fn filled(&self, mode: WritingMode) -> (f32, f32) {
        let border = if mode.is_vertical() { self.border.left + self.border.right } else { self.border.top + self.border.bottom };
        let free = border + self.margin_before + self.margin_after;
        let (over, under) = self.over_under(mode);
        if mode.block_start_is_over() { (over, under - free) } else { (over - free, under) }
    }
    // The line cursor moves from the physical left or top in every direction and writing mode, so
    // the margin it meets first depends on neither the box's bidi level nor its own direction.
    #[inline]
    fn cursor_margin(&self, mode: WritingMode) -> f32 { if mode.is_vertical() { self.margin.top } else { self.margin.left } }
    fn shift(&self, mode: WritingMode) -> BaselineShift {
        let (over, under) = self.over_under(mode);
        let extents = BoxExtents { over, under, line_height: self.line_height };
        self.base.child(self.valign, extents, || self.parent)
    }
}

fn line_item_level(item: &Item, pool: &[Part], atomics: &[Atomic], edges: &[Edge], last: bool) -> Option<u8> {
    match item {
        Item::Text(text) => {
            let parts = text.parts(pool);
            let found = if last {
                parts.iter().rev().find(|part| !part.bidi_only)
            } else {
                parts.iter().find(|part| !part.bidi_only)
            };
            found.map(|part| part.level)
        }
        Item::Atomic(index) => atomics.get(*index as usize).map(|atom| atom.level),
        Item::Edge(index) => edges.get(*index as usize).map(|edge| edge.level),
        _ => None,
    }
}
fn resolved_oof_level(before: Option<u8>, after: Option<u8>, base: u8) -> u8 {
    match (before, after) {
        (Some(a), Some(b)) if a % 2 == b % 2 => a.min(b),
        _ => base,
    }
}
#[allow(clippy::too_many_arguments)]
fn collect_line_oofs(s: &mut InlineScratch, boxes: &BoxTree, plan: Plan, origin: f32, block: f32, line_height: f32, edges: Edges, container: PhysicalSize, mode: WritingMode, dir: Direction, (trims, share): (bool, f32)) {
    let count = plan.end.saturating_sub(plan.start);
    let has_oof = (plan.start..plan.end)
        .any(|i| matches!(s.items.get(i), Some(Item::Oof(..) | Item::OofBlock(..))));
    if !has_oof { return; }
    let InlineScratch {
        items,
        parts_pool,
        atomics_pool,
        edges_pool,
        gaps,
        oofs,
        oof_levels,
        oof_widths,
        oof_phys,
        oof_before,
        order,
        ..
    } = s;
    let base = u8::from(dir == Direction::Rtl);
    oof_levels.clear();
    oof_levels.reserve(count);
    oof_widths.clear();
    oof_widths.reserve(count);
    oof_phys.clear();
    oof_phys.reserve(count);
    oof_before.clear();
    oof_before.reserve(count);
    let mut used = plan.indent;
    let mut before = None;
    for i in plan.start..plan.end {
        match items.get(i).copied() {
            Some(Item::Oof(..) | Item::OofBlock(..)) => {
                oof_levels.push(base);
                oof_widths.push(0.0);
                oof_before.push(before);
            }
            Some(item) => {
                // The space at the end of a line has no width, so a box behind it is where the text
                // ends. Every other space is as wide as justification makes it.
                let ends_line = trims && trailing_only_items(items, parts_pool, atomics_pool, edges_pool, i + 1, plan.end);
                let hidden = if ends_line { item.trailing() } else { 0.0 };
                let extra = if share > 0.0 { share * justify::count_in_text(gaps, i) as f32 } else { 0.0 };
                let width = (item.width(used, parts_pool, atomics_pool, edges_pool) - hidden).max(0.0) + extra;
                used += width;
                oof_levels.push(line_item_level(&item, parts_pool, atomics_pool, edges_pool, false).unwrap_or(base));
                oof_widths.push(width);
                oof_before.push(None);
                if let Some(level) = line_item_level(&item, parts_pool, atomics_pool, edges_pool, true) {
                    before = Some(level);
                }
            }
            None => {
                oof_levels.push(base);
                oof_widths.push(0.0);
                oof_before.push(None);
            }
        }
    }
    let mut after = None;
    for i in (plan.start..plan.end).rev() {
        let vi = i - plan.start;
        match items.get(i).copied() {
            Some(Item::Oof(..) | Item::OofBlock(..)) => {
                oof_levels[vi] = resolved_oof_level(oof_before[vi], after, base);
            }
            Some(item) => {
                if let Some(level) = line_item_level(&item, parts_pool, atomics_pool, edges_pool, false) {
                    after = Some(level);
                }
            }
            None => {}
        }
    }
    let container_inline = if mode.is_vertical() { container.height } else { container.width };
    let total: f32 = oof_widths.iter().sum();
    let high = inline_start_is_high(mode, dir);
    let mut cursor = if high { container_inline - origin - total } else { origin };
    oof_phys.resize(count, None);
    let all_base = oof_levels.iter().all(|&level| level == base);
    if all_base && base % 2 == 0 {
        for vi in 0..count {
            if matches!(items.get(plan.start + vi), Some(Item::Oof(..))) {
                oof_phys[vi] = Some(cursor);
            }
            cursor += oof_widths[vi];
        }
    } else if all_base {
        for vi in (0..count).rev() {
            if matches!(items.get(plan.start + vi), Some(Item::Oof(..))) {
                oof_phys[vi] = Some(cursor);
            }
            cursor += oof_widths[vi];
        }
    } else {
        visual_reorder_levels_into(oof_levels, order);
        for &vi in order.iter() {
            if matches!(items.get(plan.start + vi), Some(Item::Oof(..))) {
                oof_phys[vi] = Some(cursor);
            }
            cursor += oof_widths[vi];
        }
    }
    let mut has_content = false;
    for i in plan.start..plan.end {
        let vi = i - plan.start;
        match items.get(i).copied() {
            Some(Item::Oof(id, fixed, owner, (offset_x, offset_y))) => {
                let Some(p) = oof_phys[vi] else { continue };
                let logical_inline = if high { container_inline - p } else { p };
                let mut pos = OofStaticPosition::at_start(
                    LogicalPoint { inline: logical_inline, block },
                    container,
                    mode,
                    dir,
                );
                let rtl = oof_levels[vi] % 2 == 1;
                pos.x_end = !mode.is_vertical() && rtl;
                pos.y_end = mode.is_vertical() && rtl;
                if let Some(own) = boxes.style(id) { crate::fc::replaced_oof::align_static(&mut pos, own, mode); }
                let (dx, dy) = if mode.is_vertical() { (offset_y, offset_x) } else { (offset_x, offset_y) };
                pos.x += dx;
                pos.y += dy;
                oofs.push((id, pos, fixed, owner));
            }
            Some(Item::OofBlock(id, fixed, owner, (offset_x, offset_y))) => {
                let block = block + if has_content { line_height } else { 0.0 };
                let mut pos = OofStaticPosition::at_start(
                    LogicalPoint { inline: edges.logical.inline_start, block },
                    container,
                    mode,
                    dir,
                );
                if let Some(own) = boxes.style(id) { crate::fc::replaced_oof::align_static(&mut pos, own, mode); }
                let (dx, dy) = if mode.is_vertical() { (offset_y, offset_x) } else { (offset_x, offset_y) };
                pos.x += dx;
                pos.y += dy;
                oofs.push((id, pos, fixed, owner));
            }
            Some(item) => {
                has_content |= match item {
                    Item::Text(text) => text.visible,
                    Item::Atomic(_) => true,
                    Item::Edge(index) => edges_pool.get(index as usize).is_some_and(|edge| !edge.start || edge.width != 0.0),
                    _ => false,
                };
            }
            None => {}
        }
    }
}
fn set_tab_advance(glyphs: &mut [ShapedGlyph], width: f32, vertical: bool) { if let Some(glyph) = glyphs.first_mut() { if vertical { glyph.y_advance = width; } else { glyph.x_advance = width; } } }
/// `glyphs` may end before `start` where an ellipsis cut the run.
fn trim_glyphs(glyphs: &mut [ShapedGlyph], start: u16, len: u16, vertical: bool) {
    let s = (start as usize).min(glyphs.len());
    let e = s.saturating_add(len as usize).min(glyphs.len());
    for glyph in &mut glyphs[s..e] { if vertical { glyph.y_advance = 0.0; } else { glyph.x_advance = 0.0; } }
}
#[inline]
fn trailing_only_items(items: &[Item], pool: &[Part], atomics: &[Atomic], edges: &[Edge], mut index: usize, end: usize) -> bool {
    while index < end {
        match items.get(index) {
            Some(Item::Edge(_) | Item::Oof(..) | Item::OofBlock(..) | Item::PendingFloat(..) | Item::Float(_)) => {}
            Some(item) if item.is_bidi_marker(pool) || item.is_break_chance() => {}
            Some(item) if item.keeps_trailing(item.width(0.0, pool, atomics, edges)) => {}
            _ => return false,
        }
        index += 1;
    }
    true
}
/// `trims`: spaces at the end of the line lose their width. Preserved ones keep it and hang.
/// Each of the gaps in the text takes `share` when the line is justified.
#[allow(clippy::too_many_arguments)]
fn build_visuals(items: &[Item], pool: &[Part], atomics: &[Atomic], edges: &[Edge], plan: Plan, (gaps, share): (&[justify::Gap], f32), trims: bool, out: &mut Vec<VisualItem>) {
    out.clear();
    let mut logical = plan.indent;
    for i in plan.start..plan.end {
        match items.get(i) {
            Some(Item::Text(text)) => {
                if text.conditional_hyphen && !(i + 1 == plan.end && (plan.end < items.len() || plan.wrapped)) { continue; }
                for (part_index, part) in text.parts(pool).iter().enumerate() {
                if part.soft_hyphen && !(i + 1 == plan.end && (plan.end < items.len() || plan.wrapped)) { continue; }
                let trim_trailing = trims && trailing_only_items(items, pool, atomics, edges, i + 1, plan.end) && plan.trailing > 0.0 && part.trailing_width > 0.0;
                let trimmed = if trim_trailing { part.trailing_width } else { 0.0 };
                let extra = if share > 0.0 { justify::range_of(gaps, (i, Some(part_index))).len() as f32 * share } else { 0.0 };
                let width = (part.width(logical) - trimmed).max(0.0) + extra;
                out.push(VisualItem { level: part.level, width, extra, trim_trailing, item: Visual::Text(i, part_index) });
                // A tab ends where it would without the space that justifies the line.
                logical += width - extra;
                }
            }
            Some(Item::Edge(index)) => {
                if let Some(edge) = edges.get(*index as usize) {
                    out.push(VisualItem { level: edge.level, width: edge.width, extra: 0.0, trim_trailing: false, item: Visual::Edge(i) });
                    logical += edge.width;
                }
            }
            Some(Item::Atomic(index)) => {
                if let Some(atom) = atomics.get(*index as usize) {
                    let width = atom.inline + atom.margin_start + atom.margin_end;
                    out.push(VisualItem { level: atom.level, width, extra: 0.0, trim_trailing: false, item: Visual::Atomic(i) });
                    logical += width;
                }
            }
            _ => {}
        }
    }
}
pub(crate) fn control_text_size(text: &mut wave_text::TextContext, style: &BoxStyle, value: &str) -> PhysicalSize {
    let fonts = &text.fonts;
    let resolved = resolve_style_font(fonts, style, value.chars().next());
    let font = resolved.map(|face| face.id);
    let blob = font.and_then(|id| fonts.font_blob(id));
    let params = ShapeRunParams {
        font_id: font.map_or(0, FontId::index),
        font_generation: fonts.generation(),
        font_bytes: blob.map_or(&[], |(b, _)| b.data()),
        font_blob: blob.map(|(b, _)| b),
        face_index: blob.map_or(0, |(_, index)| index),
        font_size_px: style.font_size,
        text: value,
        source_offset: 0,
        is_rtl: style.direction == Direction::Rtl,
        is_vertical: false,
        letter_spacing: style.letter_spacing(),
        word_spacing: style.word_spacing(),
        options: shape_options(style, resolved.map_or(style.font_weight, |face| face.weight)),
    };
    let height = part_metrics(fonts, font, style).2;
    let features = shape_features_for(style);
    let width = if value.is_empty() { 0.0 } else {
        text.shaper
            .measure_run_advance_with_features(params, &features, value.len(), &mut ShapedBuffer::default())
            .0
    };
    PhysicalSize { width, height }
}

const COLOR_SWATCH_INSET: f32 = 4.0;

fn is_button_input(doc: &wave_dom::Document, node_id: NodeId) -> bool {
    let Some(el) = doc.element(node_id) else {
        return false;
    };
    if !el.ns().is_html() || &**doc.tag_name(el) != "input" {
        return false;
    }
    let kind = doc
        .attr(node_id, &markup5ever::LocalName::from("type"))
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(kind.as_str(), "button" | "submit" | "reset")
}

fn is_image_button(ctx: &LayoutCtx<'_>, id: BoxId) -> bool {
    let Some(doc) = ctx.doc else { return false };
    let node = ctx.boxes.get(id).and_then(|node| node.node_id);
    node.and_then(|node| doc.element(node))
        .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "input")
}

/// A checkbox, radio button or range input sits on its border box. Without its native look it sits
/// on its margin box, like any empty inline-block. A button input keeps its native look, which
/// ignores the line height, until the page gives it a border or a background of its own.
pub(crate) fn has_native_look(doc: &wave_dom::Document, node_id: NodeId) -> bool {
    let appearance = doc.with_computed_style(node_id, |cv| cv.get_box().appearance);
    let is_native = appearance.map(|kind| {
        let native = kind != style::values::computed::Appearance::None;
        if native && is_button_input(doc, node_id) {
            !doc.has_page_look(node_id)
        } else {
            native
        }
    });
    is_native.unwrap_or(true)
}

/// First baseline of a form control as a block, measured from its border box top.
pub(crate) fn control_baseline(
    ctx: &LayoutCtx<'_>,
    id: BoxId,
    content_top: f32,
    content_height: f32,
    style: &BoxStyle,
) -> Option<f32> {
    let doc = ctx.doc?;
    let el = doc.element(ctx.boxes.get(id)?.node_id?)?;
    if el.ns().is_html() && &**doc.tag_name(el) == "textarea" && !style.writing_mode.is_vertical() {
        if style.hides_baselines() {
            return None;
        }
        let (_, ascent, normal) = text_field_metrics(Some(&ctx.text.fonts), style);
        let lead = (style.line_height.unwrap_or(normal) - normal) * 0.5;
        return Some(content_top + lead + ascent);
    }
    text_input_baseline(ctx, id, content_top, content_height, style)
}

/// Baseline of a control whose content is one line, measured from its border box top.
fn text_input_baseline(
    ctx: &LayoutCtx<'_>,
    id: BoxId,
    content_top: f32,
    content_height: f32,
    style: &BoxStyle,
) -> Option<f32> {
    let node_id = ctx.boxes.get(id)?.node_id?;
    let doc = ctx.doc?;
    let el = doc.element(node_id)?;
    if !el.ns().is_html() || style.writing_mode.is_vertical() {
        return None;
    }
    let native = has_native_look(doc, node_id);
    if &**doc.tag_name(el) == "select" {
        let is_list = crate::box_builder::listbox_rows(doc, node_id, el).is_some();
        if is_list || style.hides_baselines() {
            return None;
        }
        // The native look ignores the line height and leaves one pixel over and under the line.
        let (ascent, descent) = style_font_box(&ctx.text.fonts, style);
        let line = if native {
            ascent + descent + 2.0
        } else {
            style.line_height.unwrap_or(ascent + descent)
        };
        let lead = ((content_height - line) * 0.5).max(0.0);
        return Some(content_top + lead + ((line + ascent - descent) * 0.5).floor());
    }
    if &**doc.tag_name(el) != "input" {
        return None;
    }
    let kind = doc
        .attr(node_id, &markup5ever::LocalName::from("type"))
        .unwrap_or("")
        .to_ascii_lowercase();
    if kind == "hidden" {
        return None;
    }
    if matches!(kind.as_str(), "checkbox" | "radio" | "range") {
        return native.then_some(content_top + content_height);
    }
    // An image button that shows text is no replaced box. Others sit on their margin box.
    if kind == "image" {
        return None;
    }
    if style.hides_baselines() {
        return is_button_input(doc, node_id).then_some(content_top + content_height);
    }
    if kind == "color" {
        // The baseline is the bottom of the swatch, or its middle when it is small.
        let bottom = content_height - COLOR_SWATCH_INSET;
        return Some(content_top + bottom.max(content_height * 0.5 + 2.0));
    }
    if kind == "file" {
        let line = crate::fc::file_input::file_line(doc, node_id, Some(&ctx.text.fonts), style);
        return Some(content_top + line.above);
    }
    if native && is_button_input(doc, node_id) {
        return Some(control_line_baseline(Some(&ctx.text.fonts), style, content_top, content_height));
    }
    let (_, ascent, descent, _) = text_field_box(Some(&ctx.text.fonts), style);
    Some(content_top + (content_height + ascent - descent) * 0.5)
}

/// Baseline of a control's one line of text, from its border box top. The line has its font's line
/// height, and starts at the top when it is taller than the box.
fn control_line_baseline(
    fonts: Option<&wave_text::fonts::FontRegistry>,
    style: &BoxStyle,
    content_top: f32,
    content_height: f32,
) -> f32 {
    let (_, ascent, descent, line) = text_field_box(fonts, style);
    let lead = ((content_height - line) * 0.5).max(0.0);
    content_top + lead + (line + ascent - descent) * 0.5
}

pub(crate) fn text_field_metrics(
    fonts: Option<&wave_text::fonts::FontRegistry>,
    style: &BoxStyle,
) -> (f32, f32, f32) {
    let (average, ascent, _descent, height) = text_field_box(fonts, style);
    (average, ascent, height)
}

/// Average advance, ascent, descent and normal line height of the font of a control.
pub(crate) fn text_field_box(
    fonts: Option<&wave_text::fonts::FontRegistry>,
    style: &BoxStyle,
) -> (f32, f32, f32, f32) {
    let font_size = style.font_size.max(0.0);
    let id = fonts.and_then(|fonts| resolve_style_font(fonts, style, Some('x')).map(|r| r.id));
    let metrics = fonts
        .zip(id)
        .and_then(|(fonts, id)| fonts.metrics(id, font_size))
        .unwrap_or_else(|| wave_text::fonts::FontRegistry::fallback_metrics(font_size));
    let ascent = whole_metric(metrics.ascent);
    let descent = whole_metric(metrics.descent);
    let height = ascent + descent + metrics.line_gap.round();
    let raw = fonts
        .zip(id)
        .and_then(|(fonts, id)| fonts.char_advance_per_em(id, 'x'))
        .unwrap_or(0.6) * font_size;
    let average = if raw.fract() >= 0.5 { raw.ceil() } else { raw };
    (average, ascent, descent, height)
}

pub(crate) fn resolve_style_font(fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle, ch: Option<char>) -> Option<ResolvedFont> {
    let Some(ch) = ch else {
        let key = style.font_choice_key();
        return fonts.cached_style_font(key, || resolve_style_font_text(fonts, style, "", None));
    };
    let mut buf = [0u8; 4];
    let text: &str = &*ch.encode_utf8(&mut buf);
    resolve_style_font_text(fonts, style, text, None)
}
#[cfg(test)]
thread_local! { static RESOLVE_CORE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
fn resolve_style_font_text(
    fonts: &wave_text::fonts::FontRegistry,
    style: &BoxStyle,
    text: &str,
    language: Option<&str>,
) -> Option<ResolvedFont> {
    if fonts.is_empty() {
        return None;
    }
    #[cfg(test)]
    RESOLVE_CORE_CALLS.with(|calls| calls.set(calls.get() + 1));
    let options = FontResolveOptions {
        language,
        emoji_presentation: None,
    };
    if fonts.len() == 1 {
        return fonts.resolve_ordered_detailed_cluster(&[], style.font_weight, style.font_style, style.font_stretch(), text, options);
    }
    if style.font_families.is_empty() {
        let generic = [FontFamilyRef::Generic(style.generic_family)];
        return fonts.resolve_ordered_detailed_cluster(&generic, style.font_weight, style.font_style, style.font_stretch(), text, options);
    }
    let mut families: SmallVec<[FontFamilyRef<'_>; 4]> = SmallVec::new();
    let mut has_generic = false;
    for entry in style.font_families.iter() {
        match entry {
            FontFamilyEntry::Named(name) => families.push(FontFamilyRef::Named(name.as_ref())),
            FontFamilyEntry::Generic(generic) => {
                has_generic = true;
                families.push(FontFamilyRef::Generic(*generic));
            }
        }
    }
    if !has_generic {
        families.push(FontFamilyRef::Generic(style.generic_family));
    }
    fonts.resolve_ordered_detailed_cluster(&families, style.font_weight, style.font_style, style.font_stretch(), text, options)
}
pub(crate) fn style_font_metrics(fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle) -> wave_text::fonts::FontMetrics {
    let id = resolve_style_font(fonts, style, None).map(|resolved| resolved.id);
    rounded_metrics(fonts, id, style.font_size)
}
/// Font box of a style's font: rounded ascent and descent, with no leading.
pub(crate) fn style_font_box(fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle) -> (f32, f32) {
    let metrics = style_font_metrics(fonts, style);
    (metrics.ascent, metrics.descent)
}
/// Where the font box of a run is across its line: how far from the block-start edge of the run,
/// which has the line's height, and how large. `font` drew the run, or `None` if nothing did.
pub(crate) fn run_font_box(fonts: &wave_text::fonts::FontRegistry, font: Option<u32>, style: &BoxStyle, central: bool) -> (f32, f32) {
    let (over, under, _) = match font {
        Some(font) => part_metrics(fonts, FontId::from_index(font), style),
        None => style_metrics(fonts, style),
    };
    let (ascent, descent) = style_font_box(fonts, style);
    let edge = |over: f32, under: f32| {
        let (over, under) = if central { central_split(over, under) } else { (over, under) };
        block_baseline(style.writing_mode, over, under)
    };
    (edge(over, under) - edge(ascent, descent), ascent + descent)
}
/// Round an ascent or descent to whole pixels. Exactly half a pixel is dropped.
fn whole_metric(value: f32) -> f32 {
    (value - 0.5 - 1e-4).ceil()
}
/// Font metrics with a whole-pixel ascent and descent, for all line layout.
#[inline]
pub(crate) fn rounded_metrics(fonts: &wave_text::fonts::FontRegistry, font: Option<FontId>, font_size: f32) -> wave_text::fonts::FontMetrics {
    let mut metrics = font
        .and_then(|id| fonts.metrics(id, font_size))
        .unwrap_or_else(|| wave_text::fonts::FontRegistry::fallback_metrics(font_size));
    metrics.ascent = whole_metric(metrics.ascent);
    metrics.descent = whole_metric(metrics.descent);
    metrics
}
#[inline]
pub(crate) fn style_metrics(fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle) -> (f32, f32, f32) {
    let id = resolve_style_font(fonts, style, None).map(|resolved| resolved.id);
    part_metrics(fonts, id, style)
}
fn parent_metrics(fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle) -> ParentMetrics {
    let m = style_font_metrics(fonts, style);
    let (ascent, descent) = if style.uses_central_baseline() {
        central_split(m.ascent, m.descent)
    } else {
        (m.ascent, m.descent)
    };
    ParentMetrics { ascent, descent, x_height: m.x_height, font_size: style.font_size }
}

#[derive(Clone, Copy)]
struct LineBase { ascent: f32, descent: f32, line_height: f32, central: bool, has_line_height: bool }
fn line_base(fonts: &wave_text::fonts::FontRegistry, strut_style: &BoxStyle, quirks: bool) -> LineBase {
    let (mut ascent, mut descent, line_height) = if quirks { (0.0, 0.0, 0.0) } else { style_metrics(fonts, strut_style) };
    let central = strut_style.uses_central_baseline();
    if central { (ascent, descent) = central_split(ascent, descent); }
    LineBase { ascent, descent, line_height, central, has_line_height: strut_style.line_height.is_some() }
}
#[allow(clippy::too_many_arguments)]
fn line_metrics(items: &[Item], pool: &[Part], atomics: &[Atomic], edges: &[Edge], alignment: &mut Alignment, plan: Plan, style: &BoxStyle, base: LineBase, height: f32, quirks: bool) -> (f32, f32) {
    if quirks && plan.start == plan.end { return (0.0, 0.0); }
    let central = base.central;
    let (base_ascent, base_descent, base_line_height) = (base.ascent, base.descent, base.line_height);
    let has_line_height = base.has_line_height;
    alignment.start_line((!quirks).then_some((base_ascent, base_descent)));
    let (mut has_visible, mut break_ascent, mut break_descent) = (false, 0.0f32, 0.0f32);
    let slice = items.get(plan.start..plan.end).unwrap_or(&[]);
    let last_visible = if quirks { slice.iter().rposition(|item| item.visible(edges)) } else { None };
    for (offset, item) in slice.iter().enumerate() {
        if quirks && item.visible(edges) { has_visible = true; }
        match item {
            Item::Text(text) => {
                if quirks {
                    if text.mandatory { break_ascent = break_ascent.max(text.break_metrics.0); break_descent = break_descent.max(text.break_metrics.1); }
                    let interior_ws = !text.visible && last_visible.is_some_and(|last| offset < last) && text.parts(pool).iter().any(|part| !part.bidi_only && part.run.advance > 0.0);
                    if !text.visible && !interior_ws { continue; }
                }
                for part in text.parts(pool) {
                    if part.bidi_only { continue; }
                    let (over, under) = if central {
                        central_split(part.ascent, part.descent)
                    } else {
                        (part.ascent, part.descent)
                    };
                    // A set line height covers every font. A normal one grows for each edge.
                    let fits = part.line_height <= base_line_height + FIT_SLACK
                        && (has_line_height
                            || (over <= base_ascent + FIT_SLACK && under <= base_descent + FIT_SLACK));
                    if !quirks && part.base == BaselineShift::default() && fits { continue; }
                    alignment.add(part.base, over, under);
                }
            }
            Item::Atomic(index) => {
                let Some(atom) = atomics.get(*index as usize) else { continue };
                let (over, under) = atom.ruby.map_or_else(|| atom.over_under(style.writing_mode), |ruby| ruby.line);
                alignment.add(atom.shift(style.writing_mode), over, under);
            }
            Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| edge.has_strut(quirks)) => {
                if let Some(edge) = edges.get(*index as usize) {
                    alignment.add(edge.base, edge.extents.over, edge.extents.under);
                }
            }
            _ => {}
        }
    }
    if quirks && !has_visible && (break_ascent > 0.0 || break_descent > 0.0) {
        return (break_ascent, break_descent);
    }
    let (ascent, descent) = alignment.finish_line();
    let extra = (height - (ascent + descent)).max(0.0) * 0.5;
    (ascent + extra, descent + extra)
}
/// How a line is aligned. Only the last one and those with a forced break do not wrap.
/// `ruby-align` moves the content of a ruby base or annotation once its line is laid out.
fn line_align(style: &BoxStyle, plan: Plan) -> TextAlign {
    if matches!(style.display, DisplayMode::RubyBaseContainer | DisplayMode::RubyText) { return TextAlign::Start; }
    style.text_align_last().filter(|_| !plan.wrapped).unwrap_or(style.text_align)
}
/// Kept spaces hang where a line wraps, and on a whole line when the trailing spaces of the
/// first box overflow it and another box carries them on.
fn hanging_space(style: &BoxStyle, plan: Plan) -> f32 {
    let width = plan.band.1 - plan.band.0 - plan.indent;
    let hangs = plan.wrapped
        || (plan.tail_split
            && plan.used - plan.trailing <= width + FIT_SLACK
            && plan.tail_first_end > width + FIT_SLACK);
    if style.white_space == WhiteSpaceMode::PreWrap && !hangs { 0.0 } else { plan.trailing }
}
fn align(style: &BoxStyle, plan: Plan) -> f32 {
    let width = plan.band.1 - plan.band.0 - plan.indent;
    let used = ceil_to_layout_unit(plan.used - hanging_space(style, plan)).max(0.0);
    let free = (width - used).max(0.0);
    let rtl = plan.base_rtl;
    let vertical = style.writing_mode.is_vertical();
    let container_rtl = style.direction == Direction::Rtl;
    match line_align(style, plan) {
        TextAlign::Center => free * 0.5,
        TextAlign::End if vertical || rtl == container_rtl => free,
        TextAlign::Start if !vertical && rtl != container_rtl => free,
        TextAlign::Left if container_rtl && !vertical => free,
        TextAlign::Right if !container_rtl && !vertical => free,
        _ => 0.0
    }
}
pub(crate) fn central_split(over: f32, under: f32) -> (f32, f32) { let half = (over + under) * 0.5; (half, half) }
fn block_baseline(mode: WritingMode, over: f32, under: f32) -> f32 {
    if mode.block_start_is_over() { over } else { under }
}
fn block_shift(mode: WritingMode, shift: f32) -> f32 {
    if mode.block_start_is_over() { shift } else { -shift }
}
fn logical_rect(inline: f32, block: f32, inline_size: f32, block_size: f32, container: PhysicalSize, mode: WritingMode, direction: Direction) -> PhysicalRect {
    LogicalRect { origin: LogicalPoint { inline, block }, size: LogicalSize { inline: inline_size.max(0.0), block: block_size.max(0.0) } }.to_physical(container, mode, direction)
}
fn inline_start_is_high(mode: WritingMode, direction: Direction) -> bool {
    matches!(inline_start_side(mode, direction), PhysSide::Right | PhysSide::Bottom)
}
#[inline]
fn physical_inline_rect(phys_inline: f32, block: f32, inline_size: f32, block_size: f32, container: PhysicalSize, mode: WritingMode, direction: Direction) -> PhysicalRect {
    let container_inline = if mode.is_vertical() { container.height } else { container.width };
    let inline = if inline_start_is_high(mode, direction) { container_inline - phys_inline - inline_size } else { phys_inline };
    logical_rect(inline, block, inline_size, block_size, container, mode, direction)
}
fn strut_line_height(style: &BoxStyle, fonts: &wave_text::fonts::FontRegistry) -> f32 {
    style_metrics(fonts, style).2.max(0.0)
}
fn item_line_height(item: &Item, pool: &[Part], atomics: &[Atomic], strut: f32, quirks: bool) -> f32 {
    let mut height = strut.max(0.0);
    match item {
        Item::Text(text) if !text.conditional_hyphen && !(quirks && !text.visible) => for part in text.parts(pool) { if !part.bidi_only { height = height.max(part.line_height); } },
        // A ruby column asks for the line of its base, and its box is that of its font.
        Item::Atomic(index) => {
            if let Some(atom) = atomics.get(*index as usize) {
                height = match &atom.ruby {
                    Some(ruby) => height.max(ruby.line.0 + ruby.line.1),
                    None => height.max(atom.margin_before + atom.block + atom.margin_after),
                };
            }
        }
        _ => {}
    }
    height
}
fn root_margins(style: &BoxStyle, available: f32, basis: f32, content: f32, pb: f32, cb_direction: Direction) -> (f32, f32) {
    let vertical = style.writing_mode.is_vertical();
    let raw = style.margin.map(|v| v.resolve(Some(basis)).filter(|v| v.is_finite()));
    let (first_raw, second_raw) = if vertical { (raw[0], raw[2]) } else { (raw[3], raw[1]) };
    let first0 = first_raw.unwrap_or(0.0);
    let second0 = second_raw.unwrap_or(0.0);
    let auto_allowed = matches!(style.display, DisplayMode::Block | DisplayMode::ListItem | DisplayMode::FlowRoot | DisplayMode::TableCell);
    if auto_allowed {
        let free = available - (content + pb) - first0 - second0;
        let margin_dir = if style.writing_mode == WritingMode::SidewaysLr {
            match cb_direction { Direction::Ltr => Direction::Rtl, Direction::Rtl => Direction::Ltr }
        } else {
            cb_direction
        };
        solve_auto_margins(first_raw, second_raw, free, margin_dir)
    } else {
        (first0, second0)
    }
}
fn root_inline_plan(style: &BoxStyle, available: f32, basis: f32, pb: f32, cb_direction: Direction, intrinsic: Option<IntrinsicSizes>, shrink: bool) -> (f32, f32, f32) {
    let vertical = style.writing_mode.is_vertical();
    let (value, min, max) = if vertical { (style.height, style.min_height(), style.max_height()) } else { (style.width, style.min_width(), style.max_width()) };
    let resolve = |value: LengthPctAuto| value.resolve(Some(basis)).filter(|v| v.is_finite()).map(|v| if style.box_sizing == BoxSizing::BorderBox { (v - pb).max(0.0) } else { v.max(0.0) });
    let auto_limit = |value: LengthPctAuto, auto_content: f32| {
        resolve(value).or_else(|| value.is_auto_basis_calc().then(|| value.calc_size_auto(auto_content, pb, style.box_sizing, Some(basis))))
    };
    let min = auto_limit(min, 0.0).unwrap_or(0.0);
    let max = auto_limit(max, f32::INFINITY).unwrap_or(f32::INFINITY).max(min);
    let raw = style.margin.map(|v| v.resolve(Some(basis)).filter(|v| v.is_finite()));
    let (first_raw, second_raw) = if vertical { (raw[0], raw[2]) } else { (raw[3], raw[1]) };
    let available_content = (available - first_raw.unwrap_or(0.0) - second_raw.unwrap_or(0.0) - pb).max(0.0);
    let stretch = available
        .is_finite()
        .then(|| value.stretch_size(available_content, Some(basis)))
        .flatten();
    let content = match resolve(value) {
        Some(w) => w.max(min).min(max),
        None => {
            let raw = if let Some(size) = stretch {
                size
            } else if value.is_auto_basis_calc() {
                let auto = if shrink { intrinsic.map_or(available_content, |sizes| sizes.max_content.min(available_content).max(sizes.min_content)) } else { available_content };
                value.calc_size_auto(auto, pb, style.box_sizing, Some(basis))
            } else {
                match (value, intrinsic) {
                    (LengthPctAuto::MinContent, Some(sizes)) => sizes.min_content,
                    (LengthPctAuto::MaxContent, Some(sizes)) => sizes.max_content,
                    (LengthPctAuto::FitContent, Some(sizes)) => sizes.max_content.min(available_content).max(sizes.min_content),
                    (LengthPctAuto::CalcSize { .. }, Some(sizes)) => value.calc_size_basis(sizes.min_content, sizes.max_content, available_content, Some(basis)).unwrap_or(available_content),
                    (_, Some(sizes)) if shrink => sizes.max_content.min(available_content).max(sizes.min_content),
                    _ => available_content,
                }
            };
            raw.max(min).min(max)
        }
    };
    let (first, second) = root_margins(style, available, basis, content, pb, cb_direction);
    (content, first, second)
}
fn transfer_ratio_bounds(ratio: f32, block_min: f32, block_max: f32, pb_inline: f32, pb_block: f32, vertical: bool, border_box: bool) -> (f32, f32) {
    let max_inline = if block_max.is_finite() { ratio_inline_from_block(ratio, block_max, pb_inline, pb_block, vertical, border_box) } else { f32::INFINITY };
    let min_inline = if block_min > 0.0 { ratio_inline_from_block(ratio, block_min, pb_inline, pb_block, vertical, border_box) } else { 0.0 };
    (min_inline, max_inline)
}
fn bound_inline_height(value: LengthPctAuto, basis: Option<f32>, pb: f32, sizing: BoxSizing) -> Option<f32> {
    value.resolve(basis).filter(|v| v.is_finite()).map(|v| match sizing { BoxSizing::BorderBox => (v.max(0.0) - pb).max(0.0), BoxSizing::ContentBox => v.max(0.0) })
}
fn root_block_size(style: &BoxStyle, space: &ConstraintSpace, pb: f32, mode: WritingMode, sizing: BoxSizing) -> f32 {
    let value = if mode.is_vertical() { style.width } else { style.height };
    let basis = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block };
    bound_inline_height(value, basis, pb, sizing).unwrap_or(0.0)
}
fn root_definite_block(style: &BoxStyle, space: &ConstraintSpace, pb: f32, mode: WritingMode, sizing: BoxSizing) -> Option<f32> {
    if let Some(used) = space.used_block { return Some(used.max(0.0)); }
    if space.definite_block {
        if let Some(block) = space.pct_block.or(space.fixed_block) { return Some(block.max(0.0)); }
    }
    let value = if mode.is_vertical() { style.width } else { style.height };
    let basis = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block };
    bound_inline_height(value, basis, pb, sizing)
}
fn establishes_inline_bfc(style: &BoxStyle) -> bool {
    if matches!(style.overflow_x, OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto)
        || matches!(style.overflow_y, OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto)
    {
        return true;
    }
    if style.float != FloatSide::None || style.has_contain_cb() {
        return true;
    }
    matches!(style.display, DisplayMode::InlineBlock | DisplayMode::FlowRoot | DisplayMode::TableCell | DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid)
}
fn recompute_logical(edges: &mut Edges, mode: WritingMode, direction: Direction) {
    let (logical, border_logical, margin_logical) = logical_edges(edges.padding, edges.border, edges.margin, mode, direction);
    edges.border_logical = border_logical;
    edges.logical = logical;
    edges.margin_logical = margin_logical;
}
#[inline]
fn edges(style: &BoxStyle, basis: f32, mode: WritingMode, direction: Direction) -> Edges {
    let padding = padding(style, Some(basis));
    let border = phys(style.border);
    let margin = margins(style, Some(basis));
    let (logical, border_logical, margin_logical) = logical_edges(padding, border, margin, mode, direction);
    Edges { padding, border, margin, logical, border_logical, margin_logical }
}
/// The padding and border of a box on the logical axes, the border alone, and its margins.
fn logical_edges(padding: PhysicalEdges, border: PhysicalEdges, margin: PhysicalEdges, mode: WritingMode, direction: Direction) -> (LogicalEdges, LogicalEdges, LogicalEdges) {
    let p = padding.to_logical(mode, direction);
    let b = border.to_logical(mode, direction);
    let combined = LogicalEdges { inline_start: p.inline_start + b.inline_start, inline_end: p.inline_end + b.inline_end, block_start: p.block_start + b.block_start, block_end: p.block_end + b.block_end };
    (combined, b, margin.to_logical(mode, direction))
}
fn inline_edges(node_id: Option<NodeId>, s: &BoxStyle, basis: f32, offset_x: f32, offset_y: f32, ascent: f32, descent: f32, central: bool) -> (Edge, Edge) {
    let p = padding(s, Some(basis)).to_logical(s.writing_mode, s.direction);
    let b = phys(s.border).to_logical(s.writing_mode, s.direction);
    let m = margins(s, Some(basis)).to_logical(s.writing_mode, s.direction);
    let start_width = p.inline_start + b.inline_start + m.inline_start;
    let end_width = p.inline_end + b.inline_end + m.inline_end;
    let (mut over, mut under) = if central {
        central_split(ascent, descent)
    } else {
        (ascent, descent)
    };
    let pb_over = block_baseline(s.writing_mode, p.block_start + b.block_start, p.block_end + b.block_end);
    let pb_under = block_baseline(s.writing_mode, p.block_end + b.block_end, p.block_start + b.block_start);
    over += pb_over;
    under += pb_under;
    let rtl = s.direction == Direction::Rtl;
    let base = Edge { node_id, is_ruby: false, generated_by: None, width: start_width, margin: m.inline_start, opacity: s.opacity(), level: u8::from(rtl), break_after: false, start: true, rtl, offset_x, offset_y, border: b.inline_start, clone: s.clones_decoration(), other_width: end_width, extents: BoxExtents::default(), base: BaselineShift::default(), ascent: over, descent: under, cut_start: false, cut_end: false, plain: false, stand_in: false, counts_up: false, has_margin: s.has_margin() };
    (base, Edge { width: end_width, margin: m.inline_end, start: false, border: b.inline_end, other_width: start_width, ..base })
}

fn phys_extent(padding: PhysicalEdges, border: PhysicalEdges, mode: WritingMode, direction: Direction) -> LogicalEdges {
    logical_edges(padding, border, PhysicalEdges::default(), mode, direction).0
}
fn extents(edges: LogicalEdges) -> (f32, f32) { (edges.inline_start + edges.inline_end, edges.block_start + edges.block_end) }
fn padding(style: &BoxStyle, basis: Option<f32>) -> PhysicalEdges {
    if style.rare.is_none() { return PhysicalEdges::default(); }
    let [top, right, bottom, left] = style.padding().map(|v| v.resolve_or_zero(basis).max(0.0));
    PhysicalEdges { top, right, bottom, left }
}
fn margins(style: &BoxStyle, basis: Option<f32>) -> PhysicalEdges {
    let margin = style.margin;
    if margin.iter().all(|v| matches!(v, LengthPctAuto::Px(px) if px.to_bits() == 0)) { return PhysicalEdges::default(); }
    let [top, right, bottom, left] = margin.map(|v| v.resolve(basis).filter(|v| v.is_finite()).unwrap_or(0.0));
    PhysicalEdges { top, right, bottom, left }
}
fn phys(values: [f32; 4]) -> PhysicalEdges { PhysicalEdges { top: values[0].max(0.0), right: values[1].max(0.0), bottom: values[2].max(0.0), left: values[3].max(0.0) } }
fn axis_resolve(value: LengthPctAuto, basis: Option<f32>, pb: f32, sizing: BoxSizing) -> Option<f32> {
    value.resolve(basis).filter(|v| v.is_finite()).map(|v| if sizing == BoxSizing::BorderBox { (v.max(0.0) - pb).max(0.0) } else { v.max(0.0) })
}
fn axis_spec(value: LengthPctAuto, min: LengthPctAuto, max: LengthPctAuto, basis: Option<f32>, pb: f32, sizing: BoxSizing) -> (Option<f32>, f32, f32) {
    let min_content = axis_resolve(min, basis, pb, sizing).unwrap_or(0.0).max(0.0);
    let max_content = axis_resolve(max, basis, pb, sizing).unwrap_or(f32::INFINITY).max(min_content);
    (axis_resolve(value, basis, pb, sizing), min_content, max_content)
}
fn content(text: &str, mode: wave_text::bidi_segment::WhiteSpaceMode) -> bool {
    if let Some(&first) = text.as_bytes().first() {
        if (0x21..0x7F).contains(&first) {
            return true;
        }
    }
    let has_visible = text.chars().any(|c| !is_collapsible_space(c) && !is_bidi_control_char(c));
    let has_preserved = !mode.collapses_spaces()
        && text.chars().any(|c| !is_bidi_control_char(c));
    has_visible || has_preserved || text.contains('\n')
}
fn mandatory_char(c: char) -> bool { matches!(c, '\n' | '\u{2028}' | '\u{2029}') }
fn oof(style: &BoxStyle) -> bool { matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) }
#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use crate::box_tree::BoxTree;
    use crate::context::{FloatBandSide, FloatExclusion};
    use crate::fragment::{FragmentTree, LayoutCache};
    use crate::style_extract::{LengthPct, OverflowWrap, WordBreak};
    use wave_text::bidi_segment::WhiteSpaceMode;
    use wave_text::TextContext;
    fn root(tree: &mut BoxTree, style: BoxStyle) -> BoxId { let id = tree.alloc_box_with_style(BoxKind::Block, None, style); tree.set_root(id); id }
    fn aligned_text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) {
        let id = tree.alloc_box_with_style(BoxKind::Inline, None, style.clone());
        tree.append_child(parent, id);
        text(tree, id, value, BoxStyle { vertical_align: VerticalAlign::Baseline, ..style });
    }
    fn text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) { let sid = tree.push_style(style); let id = tree.alloc_synthetic_text(value.into(), sid); tree.append_child(parent, id); }
    fn run(tree: &BoxTree, root: BoxId, width: f32, ex: &mut ExclusionSpace) -> (FragmentTree, FragmentId) {
        let mut tx = TextContext::new();
        run_with_text(tree, root, width, ex, &mut tx)
    }
    fn run_with_text(tree: &BoxTree, root: BoxId, width: f32, ex: &mut ExclusionSpace, tx: &mut TextContext) -> (FragmentTree, FragmentId) {
        let (mut frags, mut cache) = (FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(width, 300.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let id = { let mut ctx = LayoutCtx::new(None, tree, tx, &mut frags, &mut cache); layout_inline(&mut ctx, root, &space, ex) }; (frags, id)
    }
    fn lines(tree: &FragmentTree, root: FragmentId) -> &[LineBox] { tree.get(root).map_or(&[], |f| tree.lines_for(f)) }
    #[test] fn content_short_path_matches_full_scan() {
        let full = |text: &str, mode: wave_text::bidi_segment::WhiteSpaceMode| {
            let has_visible = text.chars().any(|c| !is_collapsible_space(c) && !is_bidi_control_char(c));
            let has_preserved = !mode.collapses_spaces() && text.chars().any(|c| !is_bidi_control_char(c));
            has_visible || has_preserved || text.contains('\n')
        };
        let modes = [WhiteSpaceMode::Normal, WhiteSpaceMode::Pre, WhiteSpaceMode::PreWrap];
        for text in ["a", " hi", "\u{a0}x", "\u{200e}a", "\n", " ", "caf\u{e9}", ""] {
            for mode in modes {
                assert_eq!(content(text, mode), full(text, mode), "{text:?} {mode:?}");
            }
        }
    }
    #[test] fn symbol_markers_take_their_advance_from_the_font_size() {
        for (ascent, font_size, want) in [(14.0, 16.0, 22.0), (17.0, 16.0, 23.0), (36.0, 40.0, 53.0), (9.0, 10.0, 14.0), (53.0, 60.0, 79.0)] {
            assert_eq!(symbol_marker_advance(ascent, font_size), want, "{ascent} {font_size}");
        }
    }
    #[test] fn wraps_multi_word_text_narrower_than_wide_space() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() }); text(&mut tree, root, "one two three four", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (small, s) = run(&tree, root, 30.0, &mut ExclusionSpace::new()); let (wide, w) = run(&tree, root, 100.0, &mut ExclusionSpace::new());
        assert!(lines(&small, s).len() > lines(&wide, w).len());
    }
    #[test] fn center_and_right_alignment_shift_text() {
        for (align, want) in [(TextAlign::Center, 47.0), (TextAlign::Right, 94.0)] {
            let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), text_align: align, ..BoxStyle::default() }); text(&mut tree, root, "a", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
            let (frags, id) = run(&tree, root, 100.0, &mut ExclusionSpace::new());
            let x = frags.line_items(&lines(&frags, id)[0]).iter().find_map(|i| if let LineItem::TextRun { x, .. } = i { Some(*x) } else { None }).unwrap_or(-1.0);
            assert!((x - want).abs() < 1e-3);
        }
    }
    #[test] fn float_narrows_first_two_lines() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() }); text(&mut tree, root, "a a a a a a a a a", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let mut ex = ExclusionSpace::new(); ex.add_float(FloatExclusion { rect: LogicalRect { origin: LogicalPoint { inline: 0.0, block: 0.0 }, size: LogicalSize { inline: 20.0, block: 24.0 } }, side: FloatBandSide::Left });
        let (frags, id) = run(&tree, root, 60.0, &mut ex); let output = lines(&frags, id);
        assert!(output.len() >= 3); assert!((output[0].rect.width - 40.0).abs() < 1e-3); assert!((output[1].rect.width - 40.0).abs() < 1e-3); assert!((output[2].rect.width - 60.0).abs() < 1e-3);
    }
    #[test] fn line_clamp_truncates_four_lines_to_two() {
        let mut tree = BoxTree::new(); let ws = WhiteSpaceMode::PreLine; let root = root(&mut tree, BoxStyle {
                font_size: 10.0,
                line_height: Some(12.0),
                white_space: ws,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.line_clamp = std::num::NonZeroU32::new(2);
            }));
        text(&mut tree, root, "one\ntwo\nthree\nfour", BoxStyle { font_size: 10.0, white_space: ws, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root, 200.0, &mut ExclusionSpace::new());
        // The lines after the limit stay for the boxes in them, but do not make the box taller.
        assert_eq!(lines(&frags, id).len(), 4); assert!(lines(&frags, id)[1].truncated_by_line_clamp);
        assert!((frags.get(id).expect("fragment").border_rect.height - 24.0).abs() < 1e-3); }
    #[test] fn bidi_control_only_inline_emits_no_lines() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle::default());
        let inline = tree.alloc_box_with_style(BoxKind::Inline, None, BoxStyle::default()); tree.append_child(root, inline);
        text(&mut tree, inline, "\u{200E}\u{2066}\u{2069}", BoxStyle::default());
        let (frags, id) = run(&tree, root, 100.0, &mut ExclusionSpace::new()); assert!(lines(&frags, id).is_empty());
    }
    #[test] fn intrinsic_min_content_is_at_most_max_content() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle {
                font_size: 10.0,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.text_indent = LengthPct::Px(3.0);
            })); text(&mut tree, root, "two words", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (mut tx, mut frags, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(100.0, 100.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let mut ctx = LayoutCtx::new(None, &tree, &mut tx, &mut frags, &mut cache); let sizes = measure_inline(&mut ctx, root, &space);
        assert!(sizes.min_content <= sizes.max_content); }
    #[test] fn coalesces_adjacent_ltr_text_runs_on_same_line() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        text(&mut tree, root, "one two three four five", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root, 200.0, &mut ExclusionSpace::new());
        let items = frags.line_items(&lines(&frags, id)[0]);
        assert_eq!(items.len(), 1);
        let LineItem::TextRun { glyph_start, glyph_len, width, .. } = items[0] else { panic!("expected coalesced text run") };
        assert_eq!(glyph_len, 23); assert!((width - 138.0).abs() < 1e-3);
        let glyphs = &frags.glyphs()[glyph_start as usize..(glyph_start + glyph_len) as usize];
        assert_eq!(glyphs.len(), 23);
        for (index, (glyph, byte)) in glyphs.iter().zip(b"one two three four five").enumerate() {
            assert_eq!(glyph.glyph_id, u32::from(*byte));
            assert_eq!(glyph.cluster, u32::try_from(index).expect("cluster fits u32"));
        }
        let advance: f32 = glyphs.iter().map(|glyph| glyph.advance).sum();
        assert!((advance - width).abs() < 1e-3);
    }
    #[test] fn justified_gaps_prevent_text_run_coalescing() {
        let mut tree = BoxTree::new(); let root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), text_align: TextAlign::Justify, ..BoxStyle::default() });
        text(&mut tree, root, "one two three four five", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root, 75.0, &mut ExclusionSpace::new());
        let output = lines(&frags, id); assert!(output.len() >= 2);
        let items = frags.line_items(&output[0]);
        assert_eq!(items.len(), 2);
        let widths: Vec<f32> = items.iter().map(|item| if let LineItem::TextRun { width, .. } = item { *width } else { 0.0 }).collect();
        assert!(widths[0] > 24.0); assert!((widths.iter().sum::<f32>() - output[0].rect.width).abs() < 1e-3);
    }
    #[test] fn nowrap_line_keeps_runs_past_u16_max() {
        let mut tree = BoxTree::new();
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), white_space: WhiteSpaceMode::Nowrap, ..BoxStyle::default() };
        let root = root(&mut tree, style.clone());
        let value = "a\u{05D0}".repeat(35_000);
        text(&mut tree, root, &value, style);
        let (frags, id) = run(&tree, root, 1_000_000.0, &mut ExclusionSpace::new());
        let output = lines(&frags, id);
        assert_eq!(output.len(), 1);
        let items = frags.line_items(&output[0]);
        let total: f32 = items.iter().map(|item| if let LineItem::TextRun { width, .. } = item { *width } else { 0.0 }).sum();
        assert!((total - 420_000.0).abs() < 1e-2, "{total}");
        let last = items.iter().find_map(|item| match item {
            LineItem::TextRun { source_start, width, glyph_len, .. } if *source_start == 104_998 => Some((*width, *glyph_len)),
            _ => None,
        });
        assert!(last.is_some_and(|(width, glyph_len)| (width - 6.0).abs() < 1e-3 && glyph_len == 1), "{last:?}");
    }
    fn real_font_bytes(name: &str) -> Vec<u8> {
        let path = format!("{}/../engine/public/fonts/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&path).or_else(|_| std::fs::read(format!("packages/engine/public/fonts/{name}"))).unwrap_or_else(|err| panic!("{path}: {err}"))
    }
    #[test] fn default_font_cache_matches_per_char_resolution() {
        use wave_text::fonts::{FontStyle, GenericFamily};
        let bytes = real_font_bytes("Arimo.ttf");
        let style = BoxStyle { generic_family: GenericFamily::SansSerif, ..BoxStyle::default() };
        let choose = |cache: &mut FontChoices, fonts: &wave_text::fonts::FontRegistry, ch: char| {
            cache.sync(fonts);
            choose_font(cache, fonts, style.font_choice_key(), &style, ch.encode_utf8(&mut [0; 4]), None).map(|(font, _)| font)
        };
        let direct = |registry: &wave_text::fonts::FontRegistry, ch: char| {
            registry.resolve_detailed(&[], GenericFamily::SansSerif, 400.0, FontStyle::Normal, 100.0, Some(ch)).map(|resolved| resolved.id)
        };
        let empty_registry = wave_text::fonts::FontRegistry::new();
        let mut empty_cache = FontChoices::default();
        assert_eq!(choose(&mut empty_cache, &empty_registry, 'a'), direct(&empty_registry, 'a'));
        let mut single = wave_text::fonts::FontRegistry::new();
        single.register_font_bytes(bytes.clone(), Some("Only"), Vec::new()).expect("font registers");
        single.set_generic_family(GenericFamily::SansSerif, "Only");
        let mut single_cache = FontChoices::default();
        for ch in ['a', 'b', ' ', 'a', 'b', ' '] {
            assert_eq!(choose(&mut single_cache, &single, ch), direct(&single, ch), "single char={ch:?}");
        }
        let mut multi = wave_text::fonts::FontRegistry::new();
        multi.register_font_bytes(bytes.clone(), Some("Sans"), vec![wave_text::fonts::UnicodeRange { start: 0x61, end: 0x61 }]).expect("font registers");
        multi.register_font_bytes(bytes, Some("Sans"), vec![wave_text::fonts::UnicodeRange { start: 0x62, end: 0x62 }]).expect("font registers");
        multi.set_generic_family(GenericFamily::SansSerif, "Sans");
        let mut cache = FontChoices::default();
        for ch in ['a', 'b', ' ', 'a', 'b', ' '] {
            assert_eq!(choose(&mut cache, &multi, ch), direct(&multi, ch), "multi char={ch:?}");
        }
        assert_eq!(choose(&mut cache, &multi, 'a').map(FontId::index), Some(0));
        assert_eq!(choose(&mut cache, &multi, 'b').map(FontId::index), Some(1));
        assert_eq!(choose(&mut cache, &multi, ' ').map(FontId::index), None);
        assert_eq!(choose(&mut cache, &multi, 'c').map(FontId::index), None);
    }
    #[test] fn font_choices_pick_the_face_for_each_font_style_field() {
        use wave_text::fonts::{FontFaceDescriptors, FontStyle, FontRegistry};
        let bytes = real_font_bytes("Arimo.ttf");
        let mut fonts = FontRegistry::new();
        let faces = [
            FontFaceDescriptors { family: Some("Mix".into()), ..Default::default() },
            FontFaceDescriptors { family: Some("Mix".into()), weight_min: Some(700.0), weight_max: Some(700.0), ..Default::default() },
            FontFaceDescriptors { family: Some("Mix".into()), style: Some(FontStyle::Italic), ..Default::default() },
            FontFaceDescriptors { family: Some("Mix".into()), stretch: Some(75.0), ..Default::default() },
            FontFaceDescriptors { family: Some("Other".into()), ..Default::default() },
        ];
        for face in faces { fonts.register_font_with_descriptors(bytes.clone(), face).expect("face"); }
        let named = |name: &str| BoxStyle { font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from(name))].into(), ..BoxStyle::default() };
        let base = named("Mix");
        let mut choices = FontChoices::default();
        let mut pick = |style: &BoxStyle| {
            choices.sync(&fonts);
            choose_font(&mut choices, &fonts, style.font_choice_key(), style, "word", None).map(|(font, _)| font.index())
        };
        assert_eq!(pick(&base), Some(0));
        assert_eq!(pick(&BoxStyle { font_weight: 700.0, ..base.clone() }), Some(1));
        assert_eq!(pick(&BoxStyle { font_style: FontStyle::Italic, ..base.clone() }), Some(2));
        assert_eq!(pick(&BoxStyle { ..base.clone() }.with_rare_field(|rare| { rare.font_stretch = 75.0; })), Some(3));
        assert_eq!(pick(&named("Other")), Some(4));
        assert_eq!(pick(&base), Some(0));
    }
    #[test] fn registering_a_face_after_layout_changes_the_next_choice() {
        use wave_text::fonts::FontRegistry;
        let bytes = real_font_bytes("Arimo.ttf");
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Later"))].into(), ..BoxStyle::default() };
        let mut tree = BoxTree::new(); let root = root(&mut tree, style.clone()); text(&mut tree, root, "abc", style);
        let mut tx = TextContext::new();
        tx.fonts.register_font_bytes(bytes.clone(), Some("Later"), Vec::new()).expect("font");
        let font_of = |tx: &mut TextContext| {
            let (frags, id) = run_with_text(&tree, root, 100.0, &mut ExclusionSpace::new(), tx);
            frags.line_items(&lines(&frags, id)[0]).iter().find_map(|item| if let LineItem::TextRun { font_id, .. } = item { Some(*font_id) } else { None })
        };
        assert_eq!(font_of(&mut tx), Some(0));
        tx.fonts.register_font_bytes(bytes, Some("Later"), Vec::new()).expect("font");
        assert_eq!(font_of(&mut tx), Some(1), "a later face of the family wins at the next layout");
    }
    #[test] fn one_style_paragraphs_resolve_the_font_a_fixed_number_of_times() {
        use wave_text::fonts::{FontRegistry, GenericFamily};
        let bytes = real_font_bytes("Arimo.ttf");
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Body"))].into(), ..BoxStyle::default() };
        let line = "word ".repeat(60);
        let mut tree = BoxTree::new(); let root = root(&mut tree, style.clone());
        for _ in 0..200 { text(&mut tree, root, &line, style.clone()); }
        let mut tx = TextContext::new();
        tx.fonts.register_font_bytes(bytes, Some("Body"), Vec::new()).expect("font");
        tx.fonts.set_generic_family(GenericFamily::Serif, "Body");
        RESOLVE_CORE_CALLS.with(|calls| calls.set(0));
        let (frags, id) = run_with_text(&tree, root, 400.0, &mut ExclusionSpace::new(), &mut tx);
        let calls = RESOLVE_CORE_CALLS.with(|calls| calls.get());
        assert!(!lines(&frags, id).is_empty());
        assert!(calls > 0 && calls <= 32, "resolve_core ran {calls} times for 200 paragraphs in one style");
    }
    #[test] fn font_choices_do_not_leak_between_styles_languages_or_registries() {
        use wave_text::fonts::GenericFamily;
        let bytes = real_font_bytes("Arimo.ttf");
        let mut fonts = wave_text::fonts::FontRegistry::new();
        for name in ["One", "Two"] { fonts.register_font_bytes(bytes.clone(), Some(name), Vec::new()).expect("font registers"); }
        let named = |name: &str| BoxStyle { generic_family: GenericFamily::SansSerif, font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from(name))].into(), ..BoxStyle::default() };
        let (one, two) = (named("One"), named("Two"));
        let mut choices = FontChoices::default();
        let mut choose = |fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle| {
            choices.sync(fonts);
            choose_font(&mut choices, fonts, style.font_choice_key(), style, "word", None).map(|(font, _)| font.index())
        };
        assert_eq!([choose(&fonts, &one), choose(&fonts, &two), choose(&fonts, &one)], [Some(0), Some(1), Some(0)]);
        fonts.register_font_bytes(bytes, Some("One"), Vec::new()).expect("font registers");
        assert_eq!(choose(&fonts, &one), Some(2), "a later face of the family must win");
        for changed in [BoxStyle { font_weight: 700.0, ..one.clone() }, BoxStyle {
                ..one.clone()
            }.with_rare_field(|rare| {
                rare.font_stretch = 75.0;
            }), BoxStyle { font_style: wave_text::fonts::FontStyle::Italic, ..one.clone() }, BoxStyle { generic_family: GenericFamily::Monospace, ..one.clone() }] {
            assert_ne!(changed.font_choice_key(), one.font_choice_key());
        }
        assert_eq!(BoxStyle { font_size: 40.0, ..one.clone() }.font_choice_key(), one.font_choice_key());
    }
    #[test] fn different_nodes_or_font_sizes_do_not_coalesce() {
        let mut tree = BoxTree::new(); let node_root = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let style = BoxStyle { font_size: 10.0, ..BoxStyle::default() };
        let first_style = tree.push_style(style.clone());
        let second_style = tree.push_style(style);
        let first = tree.alloc_synthetic_text("one ".into(), first_style);
        if let Some(node) = tree.get_mut(first) { node.node_id = NodeId::from_index(0); }
        tree.append_child(node_root, first);
        let second = tree.alloc_synthetic_text("two".into(), second_style);
        if let Some(node) = tree.get_mut(second) { node.node_id = NodeId::from_index(1); }
        tree.append_child(node_root, second);
        let (frags, id) = run(&tree, node_root, 200.0, &mut ExclusionSpace::new());
        let items = frags.line_items(&lines(&frags, id)[0]);
        assert_eq!(items.len(), 2);
        let nodes: Vec<Option<NodeId>> = items.iter().filter_map(|item| if let LineItem::TextRun { node_id, .. } = item { Some(*node_id) } else { None }).collect();
        assert_eq!(nodes, [NodeId::from_index(0), NodeId::from_index(1)]);
        let mut size_tree = BoxTree::new(); let size_root = root(&mut size_tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        text(&mut size_tree, size_root, "one ", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        text(&mut size_tree, size_root, "two", BoxStyle { font_size: 20.0, ..BoxStyle::default() });
        let (frags, id) = run(&size_tree, size_root, 200.0, &mut ExclusionSpace::new());
        let items = frags.line_items(&lines(&frags, id)[0]);
        assert_eq!(items.len(), 2);
        assert!(matches!(items[0], LineItem::TextRun { font_size_px, .. } if font_size_px.to_bits() == 10.0f32.to_bits()));
        assert!(matches!(items[1], LineItem::TextRun { font_size_px, .. } if font_size_px.to_bits() == 20.0f32.to_bits()));
    }
    fn find_frag(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> Option<FragmentId> {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if frags.get(id).is_some_and(|fragment| fragment.box_id == box_id) { return Some(id); }
            stack.extend(frags.children(id));
        }
        None
    }
    #[test] fn font_selection_uses_style_family_and_weight() {
        use wave_text::fonts::FontFaceDescriptors;
        let bytes = real_font_bytes("Arimo.ttf");
        for (weight, expected) in [(400.0, 0u32), (700.0, 1u32)] {
            let mut fonts = wave_text::fonts::FontRegistry::new();
            let regular = FontFaceDescriptors { family: Some("Pick".into()), weight_min: Some(400.0), weight_max: Some(400.0), ..Default::default() };
            let bold = FontFaceDescriptors { family: Some("Pick".into()), weight_min: Some(700.0), weight_max: Some(700.0), ..Default::default() };
            fonts.register_font_with_descriptors(bytes.clone(), regular).expect("regular");
            fonts.register_font_with_descriptors(bytes.clone(), bold).expect("bold");
            let mut tree = BoxTree::new();
            let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Pick"))].into(), font_weight: weight, ..BoxStyle::default() };
            let root_id = root(&mut tree, style.clone());
            text(&mut tree, root_id, "hello", style);
            let mut tx = TextContext::new();
            tx.fonts = fonts;
            let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
            let items = frags.line_items(&lines(&frags, id)[0]);
            let font_id = items.iter().find_map(|item| if let LineItem::TextRun { font_id, .. } = item { Some(*font_id) } else { None }).expect("text run");
            assert_eq!(font_id, expected, "weight={weight}");
        }
    }
    #[test] fn centered_inline_only_block_solves_auto_margins_and_min_height() {
        let mut tree = BoxTree::new();
        let style = BoxStyle {
                display: crate::style_extract::DisplayMode::Block,
                width: LengthPctAuto::Px(100.0),
                margin: [LengthPctAuto::Px(0.0), LengthPctAuto::Auto, LengthPctAuto::Px(0.0), LengthPctAuto::Auto],
                font_size: 10.0,
                line_height: Some(12.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.min_height = LengthPctAuto::Px(50.0);
            });
        let root_id = root(&mut tree, style.clone());
        text(&mut tree, root_id, "hi", style);
        let (frags, id) = run(&tree, root_id, 300.0, &mut ExclusionSpace::new());
        let fragment = frags.get(id).expect("fragment");
        let margin = fragment.margin(&frags);
        assert!((margin.left - 100.0).abs() < 1e-3);
        assert!((margin.right - 100.0).abs() < 1e-3);
        assert!((fragment.border_rect.height - 50.0).abs() < 1e-3);
    }
    #[test] fn multi_line_inline_block_keeps_auto_height() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let sid = tree.push_style(BoxStyle { display: crate::style_extract::DisplayMode::InlineBlock, width: LengthPctAuto::Px(80.0), font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let inline_block = tree.alloc_box_with_style(BoxKind::InlineBlock, None, BoxStyle { display: crate::style_extract::DisplayMode::InlineBlock, width: LengthPctAuto::Px(80.0), font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let text_sid = tree.push_style(BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let text_id = tree.alloc_synthetic_text("one two three four five".into(), text_sid);
        tree.append_child(inline_block, text_id);
        tree.append_child(root_id, inline_block);
        let _ = sid;
        let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
        let atomic = find_frag(&frags, id, inline_block).expect("atomic fragment");
        let fragment = frags.get(atomic).expect("fragment");
        assert!(fragment.border_rect.height > 12.0, "height={}", fragment.border_rect.height);
        assert!(frags.lines_for(fragment).len() >= 2);
    }
    #[test] fn vertical_align_baseline_places_atomic_bottom_on_text_baseline() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() });
        let image = tree.alloc_box_with_style(BoxKind::Replaced, None, BoxStyle { width: LengthPctAuto::Px(10.0), height: LengthPctAuto::Px(10.0), ..BoxStyle::default() });
        tree.append_child(root_id, image);
        text(&mut tree, root_id, "hello", BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
        let line = lines(&frags, id)[0];
        let atomic = find_frag(&frags, id, image).expect("atomic fragment");
        let fragment = frags.get(atomic).expect("fragment");
        assert!(fragment.border_rect.y > 0.5, "atomic y={}", fragment.border_rect.y);
        assert!((fragment.border_rect.y + fragment.border_rect.height - line.baseline).abs() < 1e-3, "y={} h={} baseline={}", fragment.border_rect.y, fragment.border_rect.height, line.baseline);
    }
    #[test] fn word_break_and_overflow_wrap_split_long_words() {
        for (label, style) in [
            ("normal", BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() }),
            ("break-all", BoxStyle { font_size: 10.0, line_height: Some(12.0), word_break: WordBreak::BreakAll, ..BoxStyle::default() }),
            ("anywhere", BoxStyle { font_size: 10.0, line_height: Some(12.0), overflow_wrap: OverflowWrap::Anywhere, ..BoxStyle::default() }),
            ("break-word", BoxStyle { font_size: 10.0, line_height: Some(12.0), overflow_wrap: OverflowWrap::BreakWord, ..BoxStyle::default() }),
        ] {
            let mut tree = BoxTree::new();
            let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
            text(&mut tree, root_id, "abcdefghij", style);
            let (frags, id) = run(&tree, root_id, 25.0, &mut ExclusionSpace::new());
            let count = lines(&frags, id).len();
            if label == "normal" { assert_eq!(count, 1, "normal should not split"); }
            else { assert!(count > 1, "{label} lines={count}"); }
        }
    }
    #[test] fn float_wrap_advances_below_float_when_first_item_does_not_fit() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let item = tree.alloc_box_with_style(BoxKind::InlineBlock, None, BoxStyle { display: crate::style_extract::DisplayMode::InlineBlock, width: LengthPctAuto::Px(50.0), height: LengthPctAuto::Px(10.0), ..BoxStyle::default() });
        tree.append_child(root_id, item);
        let mut ex = ExclusionSpace::new();
        ex.add_float(FloatExclusion { rect: LogicalRect { origin: LogicalPoint { inline: 0.0, block: 0.0 }, size: LogicalSize { inline: 60.0, block: 24.0 } }, side: FloatBandSide::Left });
        let (frags, id) = run(&tree, root_id, 100.0, &mut ex);
        let atomic = find_frag(&frags, id, item).expect("atomic fragment");
        let fragment = frags.get(atomic).expect("fragment");
        assert!(fragment.border_rect.y >= 24.0 - 1e-3, "y={}", fragment.border_rect.y);
    }
    #[test] fn text_box_is_self_contained() {
        let mut tree = BoxTree::new();
        let sid = tree.push_style(BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let root_id = tree.alloc_synthetic_text("hello".into(), sid);
        tree.set_root(root_id);
        let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
        assert_eq!(lines(&frags, id).len(), 1);
        assert!(!frags.glyphs().is_empty());
    }
    #[test] fn line_height_normal_uses_font_metrics() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: None, ..BoxStyle::default() });
        text(&mut tree, root_id, "hi", BoxStyle { font_size: 10.0, line_height: None, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
        assert!((lines(&frags, id)[0].rect.height - 10.0).abs() < 1e-3);
    }
    #[test] fn soft_hyphen_breaks_and_renders_hyphen() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut tree = BoxTree::new();
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Arimo"))].into(), ..BoxStyle::default() };
        let root_id = root(&mut tree, style.clone());
        text(&mut tree, root_id, "abcdefgh\u{00AD}ijkl", style);
        let mut tx = TextContext::new();
        tx.fonts.register_font_bytes(bytes, Some("Arimo"), Vec::new()).expect("font");
        let (frags, id) = run_with_text(&tree, root_id, 50.0, &mut ExclusionSpace::new(), &mut tx);
        let output = lines(&frags, id);
        assert!(output.len() >= 2, "lines={}", output.len());
        let first = frags.line_items(&output[0]);
        assert!(first.len() >= 2, "first line items={}", first.len());
    }
    #[test] fn vertical_align_super_shifts_text_run() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() });
        let sup_style = BoxStyle { display: DisplayMode::Inline, font_size: 10.0, line_height: Some(12.0), vertical_align: VerticalAlign::Super, ..BoxStyle::default() };
        aligned_text(&mut tree, root_id, "x", sup_style);
        let (frags, _id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
        let glyph = frags.glyphs()[0];
        assert!(glyph.y_offset < 0.0, "y_offset={}", glyph.y_offset);
    }
    fn layout_document(html: &str) -> (wave_dom::Document, crate::LayoutEngine) {
        let mut doc = wave_dom::Document::from_html(html);
        doc.resolve_styles();
        let mut engine = crate::LayoutEngine::new();
        let mut tx = TextContext::new();
        engine.layout_document(&doc, &mut tx);
        (doc, engine)
    }
    fn query(doc: &wave_dom::Document, selector: &str) -> NodeId {
        doc.query_selector(doc.root(), selector).expect("selector").expect("node")
    }
    #[test] fn direct_dom_restyled_span_stays_in_layout() {
        let mut doc = wave_dom::Document::from_html("<div id='root' style='width:200px'><span id='sp'>hello</span></div>");
        doc.resolve_styles();
        let mut engine = crate::LayoutEngine::new();
        let mut tx = TextContext::new();
        engine.layout_document_incremental(&mut doc, &mut tx);
        let span = query(&doc, "#sp");
        let before = engine.bounding_client_rect(span).expect("span before");
        assert!(before.height > 0.0, "height={}", before.height);
        let text_node = doc.links(span).and_then(|links| links.first_child()).expect("text child");
        assert!(doc.set_text(text_node, "hello world"));
        doc.resolve_styles();
        engine.layout_document_incremental(&mut doc, &mut tx);
        let after = engine.bounding_client_rect(span).expect("span after restyle");
        assert!(after.height > 0.0, "height={}", after.height);
        assert!(after.width > before.width, "before={} after={}", before.width, after.width);
    }
    #[test] fn inline_root_child_percentages_resolve_against_root_content() {
        let (doc, engine) = layout_document("<div id='root' style='width:200px;height:100px'><span id='ib' style='display:inline-block;width:50%;height:50%'></span></div>");
        let rect = engine.bounding_client_rect(query(&doc, "#ib")).expect("inline block rect");
        assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
        assert!((rect.height - 50.0).abs() < 1e-3, "height={}", rect.height);
        let (doc, engine) = layout_document("<div id='root' style='width:200px'><span id='ib' style='display:inline-block;width:50%;height:50%'></span></div>");
        let rect = engine.bounding_client_rect(query(&doc, "#ib")).expect("inline block rect");
        assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
        assert!((rect.height - 292.0).abs() < 1e-3, "quirks auto height resolves against the body in the viewport: {}", rect.height);
    }
    #[test] fn inline_bfc_root_ignores_caller_exclusions_but_clip_does_not() {
        let mut ex = ExclusionSpace::new();
        ex.add_float(FloatExclusion { rect: LogicalRect { origin: LogicalPoint { inline: 0.0, block: 0.0 }, size: LogicalSize { inline: 60.0, block: 24.0 } }, side: FloatBandSide::Left });
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { display: DisplayMode::Block, overflow_y: OverflowMode::Hidden, font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        text(&mut tree, root_id, "a a a a a", BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 100.0, &mut ex);
        assert!((lines(&frags, id)[0].rect.width - 100.0).abs() < 1e-3, "bfc width={}", lines(&frags, id)[0].rect.width);
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { display: DisplayMode::Block, overflow_x: OverflowMode::Clip, font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        text(&mut tree, root_id, "a a a a a", BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 100.0, &mut ex);
        assert!((lines(&frags, id)[0].rect.width - 40.0).abs() < 1e-3, "clip width={}", lines(&frags, id)[0].rect.width);
    }
    #[test] fn per_line_height_uses_only_that_lines_items() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        text(&mut tree, root_id, "big", BoxStyle { font_size: 30.0, line_height: Some(40.0), ..BoxStyle::default() });
        text(&mut tree, root_id, "\n", BoxStyle { font_size: 10.0, line_height: Some(12.0), white_space: WhiteSpaceMode::PreLine, ..BoxStyle::default() });
        text(&mut tree, root_id, "small", BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
        let output = lines(&frags, id);
        assert_eq!(output.len(), 2);
        assert!((output[0].rect.height - 40.0).abs() < 1e-3, "first height={}", output[0].rect.height);
        assert!((output[1].rect.height - 12.0).abs() < 1e-3, "second height={}", output[1].rect.height);
    }
    #[test] fn vertical_align_top_does_not_double_line_height() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() });
        text(&mut tree, root_id, "x", BoxStyle { font_size: 10.0, line_height: Some(12.0), vertical_align: VerticalAlign::Top, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
        assert!((lines(&frags, id)[0].rect.height - 20.0).abs() < 1e-3, "height={}", lines(&frags, id)[0].rect.height);
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() });
        let item = tree.alloc_box_with_style(BoxKind::InlineBlock, None, BoxStyle { display: DisplayMode::InlineBlock, width: LengthPctAuto::Px(10.0), height: LengthPctAuto::Px(60.0), vertical_align: VerticalAlign::Top, ..BoxStyle::default() });
        tree.append_child(root_id, item);
        text(&mut tree, root_id, "x", BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
        let line = lines(&frags, id)[0];
        assert!((line.rect.height - 60.0).abs() < 1e-3, "height={}", line.rect.height);
        let atomic = find_frag(&frags, id, item).expect("atomic");
        assert!(frags.get(atomic).expect("frag").border_rect.y.abs() < 1e-3);
    }
    #[test] fn inline_block_baselines_follow_overflow_and_last_line() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let ib_style = BoxStyle { display: DisplayMode::InlineBlock, width: LengthPctAuto::Px(40.0), font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() };
        let ib = tree.alloc_box_with_style(BoxKind::InlineBlock, None, ib_style);
        let inner = BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() };
        text(&mut tree, ib, "one two three four five", inner.clone());
        tree.append_child(root_id, ib);
        let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
        let line = lines(&frags, id)[0];
        let atomic = find_frag(&frags, id, ib).expect("atomic");
        let frag = frags.get(atomic).expect("fragment");
        let last = frag.last_baseline().expect("last baseline");
        assert!(last > frag.first_baseline().unwrap_or(0.0));
        assert!((frag.border_rect.y + last - line.baseline).abs() < 1e-3, "y={} last={} baseline={}", frag.border_rect.y, last, line.baseline);
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let hidden_style = BoxStyle { display: DisplayMode::InlineBlock, width: LengthPctAuto::Px(40.0), height: LengthPctAuto::Px(30.0), overflow_x: OverflowMode::Hidden, margin: [LengthPctAuto::Px(0.0), LengthPctAuto::Px(0.0), LengthPctAuto::Px(5.0), LengthPctAuto::Px(0.0)], font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() };
        let hidden = tree.alloc_box_with_style(BoxKind::InlineBlock, None, hidden_style);
        text(&mut tree, hidden, "one two", inner.clone());
        tree.append_child(root_id, hidden);
        let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
        let line = lines(&frags, id)[0];
        let atomic = find_frag(&frags, id, hidden).expect("atomic");
        let frag = frags.get(atomic).expect("fragment");
        assert!((frag.border_rect.y + frag.border_rect.height + 5.0 - line.baseline).abs() < 1e-3, "y={} h={} baseline={}", frag.border_rect.y, frag.border_rect.height, line.baseline);
    }
    #[test] fn replaced_atom_baseline_is_bottom_margin_edge() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() });
        let image = tree.alloc_box_with_style(BoxKind::Replaced, None, BoxStyle { width: LengthPctAuto::Px(10.0), height: LengthPctAuto::Px(10.0), margin: [LengthPctAuto::Px(0.0), LengthPctAuto::Px(0.0), LengthPctAuto::Px(4.0), LengthPctAuto::Px(0.0)], ..BoxStyle::default() });
        tree.append_child(root_id, image);
        let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
        let line = lines(&frags, id)[0];
        let atomic = find_frag(&frags, id, image).expect("atomic");
        let frag = frags.get(atomic).expect("fragment");
        assert!((frag.border_rect.y + frag.border_rect.height + 4.0 - line.baseline).abs() < 1e-3, "y={} h={} baseline={}", frag.border_rect.y, frag.border_rect.height, line.baseline);
    }
    #[test] fn hidden_soft_hyphen_width_is_zero_until_break() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut tree = BoxTree::new();
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Arimo"))].into(), ..BoxStyle::default() };
        let root_id = root(&mut tree, style.clone());
        text(&mut tree, root_id, "abcdefgh\u{00AD}ijkl", style.clone());
        let mut plain = BoxTree::new();
        let plain_root = root(&mut plain, style.clone());
        text(&mut plain, plain_root, "abcdefghijkl", style.clone());
        let mut plain_short = BoxTree::new();
        let short_root = root(&mut plain_short, style.clone());
        text(&mut plain_short, short_root, "abcdefgh", style.clone());
        let mut tx = TextContext::new();
        tx.fonts.register_font_bytes(bytes, Some("Arimo"), Vec::new()).expect("font");
        let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
        let line = lines(&frags, id)[0];
        let width: f32 = frags.line_items(&line).iter().filter_map(|item| if let LineItem::TextRun { width, .. } = item { Some(*width) } else { None }).sum();
        let glyphs: u32 = frags.line_items(&line).iter().filter_map(|item| if let LineItem::TextRun { glyph_len, .. } = item { Some(*glyph_len) } else { None }).sum();
        let (plain_frags, plain_id) = run_with_text(&plain, plain_root, 200.0, &mut ExclusionSpace::new(), &mut tx);
        let plain_line = lines(&plain_frags, plain_id)[0];
        let plain_width: f32 = plain_frags.line_items(&plain_line).iter().filter_map(|item| if let LineItem::TextRun { width, .. } = item { Some(*width) } else { None }).sum();
        assert!((width - plain_width).abs() < 1e-3, "width={} plain={}", width, plain_width);
        assert_eq!(glyphs, 12, "hidden hyphen must not render");
        let (short_frags, short_id) = run_with_text(&plain_short, short_root, 200.0, &mut ExclusionSpace::new(), &mut tx);
        let short_line = lines(&short_frags, short_id)[0];
        let short_width: f32 = short_frags.line_items(&short_line).iter().filter_map(|item| if let LineItem::TextRun { width, .. } = item { Some(*width) } else { None }).sum();
        let (frags, id) = run_with_text(&tree, root_id, short_width + 1.0, &mut ExclusionSpace::new(), &mut tx);
        let output = lines(&frags, id);
        assert!(output.len() >= 2, "lines={}", output.len());
        let first_width: f32 = frags.line_items(&output[0]).iter().filter_map(|item| if let LineItem::TextRun { width, .. } = item { Some(*width) } else { None }).sum();
        let first_glyphs: u32 = frags.line_items(&output[0]).iter().filter_map(|item| if let LineItem::TextRun { glyph_len, .. } = item { Some(*glyph_len) } else { None }).sum();
        assert!(first_width > short_width, "hyphen advance should be added: {} <= {}", first_width, short_width);
        assert_eq!(first_glyphs, 9, "hyphen should render when line breaks");
    }
    #[test] fn no_spurious_break_at_inline_and_text_boundaries() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let inline = tree.alloc_box_with_style(BoxKind::Inline, None, BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        text(&mut tree, inline, "foo", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        tree.append_child(root_id, inline);
        text(&mut tree, root_id, "bar", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 30.0, &mut ExclusionSpace::new());
        assert_eq!(lines(&frags, id).len(), 1, "span boundary must not break");
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        text(&mut tree, root_id, "foo bar", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 30.0, &mut ExclusionSpace::new());
        assert!(lines(&frags, id).len() >= 2, "space must still break");
        let (doc, engine) = layout_document("<div id='root' style='width:30px;font-size:10px;line-height:12px'>foo<!-- -->bar</div>");
        let rect = engine.bounding_client_rect(query(&doc, "#root")).expect("root rect");
        assert!(rect.height <= 12.0 + 1e-3, "comment boundary broke: {}", rect.height);
    }
    #[test] fn inline_span_decoration_is_one_full_span_box() {
        let (doc, engine) = layout_document("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span id='sp' style='padding:0 5px'>hi</span></div>");
        let span = query(&doc, "#sp");
        let frag_id = engine.fragments().inline_fragment_for_node(span).expect("inline fragment");
        let fragment = engine.fragments().get(frag_id).expect("fragment");
        let decorations: Vec<_> = engine.fragments().lines_for(fragment).iter().flat_map(|line| engine.fragments().line_items(line)).filter(|item| matches!(item, LineItem::InlineBoxDecoration { node_id: Some(node), .. } if *node == span)).collect();
        assert_eq!(decorations.len(), 1, "decorations={decorations:?}");
        let LineItem::InlineBoxDecoration { rect, .. } = decorations[0] else { panic!("decoration") };
        assert!((rect.width - 22.0).abs() < 1e-3, "width={}", rect.width);
    }
    #[test] fn ordered_font_families_and_mixed_script_fallback() {
        use std::sync::Arc;
        use wave_text::fonts::{FontRegistry, GenericFamily};
        let bytes = real_font_bytes("Arimo.ttf");
        let mut fonts = FontRegistry::new();
        fonts.register_font_bytes(bytes.clone(), Some("Mono"), Vec::new()).expect("mono");
        fonts.register_font_bytes(bytes.clone(), Some("Arial"), Vec::new()).expect("arial");
        fonts.set_generic_family(GenericFamily::Monospace, "Mono");
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), font_families: vec![FontFamilyEntry::Generic(GenericFamily::Monospace), FontFamilyEntry::Named(Arc::from("Arial"))].into(), ..BoxStyle::default() };
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, style.clone());
        text(&mut tree, root_id, "abc", style);
        let mut tx = TextContext::new();
        tx.fonts = fonts;
        let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
        let font_id = frags.line_items(&lines(&frags, id)[0]).iter().find_map(|item| if let LineItem::TextRun { font_id, .. } = item { Some(*font_id) } else { None }).expect("text run");
        assert_eq!(font_id, 0, "generic monospace must win over Arial");
        let mut fonts = FontRegistry::new();
        let latin = vec![wave_text::fonts::UnicodeRange { start: 0x00, end: 0x7F }];
        let accent = vec![wave_text::fonts::UnicodeRange { start: 0xE9, end: 0xE9 }];
        fonts.register_font_bytes(bytes.clone(), Some("Latin"), latin).expect("latin");
        fonts.register_font_bytes(bytes, Some("Accent"), accent).expect("accent");
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), font_families: vec![FontFamilyEntry::Named(Arc::from("Latin")), FontFamilyEntry::Named(Arc::from("Accent"))].into(), ..BoxStyle::default() };
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, style.clone());
        text(&mut tree, root_id, "a\u{00E9}", style);
        let mut tx = TextContext::new();
        tx.fonts = fonts;
        let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
        let ids: Vec<u32> = frags.line_items(&lines(&frags, id)[0]).iter().filter_map(|item| if let LineItem::TextRun { font_id, .. } = item { Some(*font_id) } else { None }).collect();
        assert_eq!(ids, vec![0, 1], "mixed script should split by font");
    }
    #[test] fn mixed_ascii_word_uses_the_font_of_each_letter() {
        use std::sync::Arc;
        use wave_text::fonts::{FontRegistry, GenericFamily, UnicodeRange};
        let bytes = real_font_bytes("Arimo.ttf");
        let mut fonts = FontRegistry::new();
        fonts.register_font_bytes(bytes.clone(), Some("Digits"), vec![UnicodeRange { start: 0x30, end: 0x39 }]).expect("digits");
        fonts.register_font_bytes(bytes, Some("Letters"), vec![UnicodeRange { start: 0x61, end: 0x7A }]).expect("letters");
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), generic_family: GenericFamily::SansSerif, font_families: vec![FontFamilyEntry::Named(Arc::from("Digits")), FontFamilyEntry::Named(Arc::from("Letters"))].into(), ..BoxStyle::default() };
        let ids = |fonts: FontRegistry, content: &str| {
            let mut tree = BoxTree::new();
            let root_id = root(&mut tree, style.clone());
            text(&mut tree, root_id, content, style.clone());
            let mut tx = TextContext::new();
            tx.fonts = fonts;
            let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
            frags.line_items(&lines(&frags, id)[0]).iter().filter_map(|item| if let LineItem::TextRun { font_id, .. } = item { Some(*font_id) } else { None }).collect::<Vec<u32>>()
        };
        assert_eq!(ids(fonts.clone(), "1a"), vec![0, 1], "mixed ASCII should split by font");
        assert_eq!(ids(fonts, "12"), vec![0], "a covered ASCII word keeps one run");
    }
    #[test] fn measure_inline_applies_root_width_bounds() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle {
                width: LengthPctAuto::Px(80.0),
                font_size: 10.0,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.min_width = LengthPctAuto::Px(90.0);
                rare.max_width = LengthPctAuto::Px(120.0);
            }));
        text(&mut tree, root_id, "hello world", BoxStyle { font_size: 10.0, ..BoxStyle::default() });
        let (mut tx, mut frags, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(200.0, 100.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let mut ctx = LayoutCtx::new(None, &tree, &mut tx, &mut frags, &mut cache);
        let sizes = measure_inline(&mut ctx, root_id, &space);
        assert!((sizes.min_content - 90.0).abs() < 1e-3, "min={}", sizes.min_content);
        assert!((sizes.max_content - 90.0).abs() < 1e-3, "max={}", sizes.max_content);
    }
    #[test] fn inline_root_text_resets_vertical_align_and_atoms_set_inline_level() {
        let (_doc, engine) = layout_document("<div id='root' style='width:200px;vertical-align:middle;font-size:10px;line-height:12px'>hi</div>");
        let glyph = engine.fragments().glyphs()[0];
        assert!(glyph.y_offset.abs() < 1e-6, "y_offset={}", glyph.y_offset);
        let (doc2, engine2) = layout_document("<div id='root' style='width:200px'><span id='ib' style='display:inline-block'>x</span><span id='if' style='display:inline-flex'>y</span></div>");
        for selector in ["#ib", "#if"] {
            let node = query(&doc2, selector);
            let frag_id = *engine2.fragments().fragments_for_node(node).first().expect("fragment");
            assert!(engine2.fragments().get(frag_id).expect("frag").is_inline_level(), "{selector} inline level");
        }
    }
    #[test] fn inline_block_aspect_ratio_transfers_content_axis() {
        let (doc, engine) = layout_document("<div id='root' style='width:200px'><span id='ib' style='display:inline-block;width:50px;aspect-ratio:2'>x</span></div>");
        let rect = engine.bounding_client_rect(query(&doc, "#ib")).expect("rect");
        assert!((rect.width - 50.0).abs() < 1e-3, "width={}", rect.width);
        assert!((rect.height - 25.0).abs() < 1e-3, "height={}", rect.height);
        let (doc, engine) = layout_document("<div id='root' style='width:200px'><span id='ib' style='display:inline-block;height:60px;aspect-ratio:2'>x</span></div>");
        let rect = engine.bounding_client_rect(query(&doc, "#ib")).expect("rect");
        assert!((rect.width - 120.0).abs() < 1e-3, "width={}", rect.width);
        assert!((rect.height - 60.0).abs() < 1e-3, "height={}", rect.height);
    }
    #[test] fn lang_attribute_detects_ja_zh_locale() {
        let mut doc = wave_dom::Document::from_html("<html lang='ja'><body><span id='zh' lang='zh-CN'>x</span><span id='en' lang='en'>y</span></body></html>");
        doc.resolve_styles();
        assert!(lang_is_ja_zh(Some(&doc), Some(query(&doc, "#zh"))));
        assert!(!lang_is_ja_zh(Some(&doc), Some(query(&doc, "#en"))));
        let body_text = doc.links(query(&doc, "#en")).and_then(|links| links.first_child());
        assert!(!lang_is_ja_zh(Some(&doc), body_text));
        let html = query(&doc, "html");
        assert!(lang_is_ja_zh(Some(&doc), Some(html)));
    }
    #[test] fn ja_zh_lang_enables_locale_line_breaks() {
        let measure = |lang: &str| {
            let html = format!("<div id='root' lang='{lang}' style='width:8px;font-size:10px;line-height:12px'>\u{3042}\u{301c}\u{3044}</div>");
            let (doc, engine) = layout_document(&html);
            let node = query(&doc, "#root");
            let frag_id = *engine.fragments().fragments_for_node(node).first().expect("root fragment");
            let frag = engine.fragments().get(frag_id).expect("fragment");
            let lines = engine.fragments().lines_for(frag);
            let width: f32 = engine.fragments().line_items(&lines[0]).iter().filter_map(|item| if let LineItem::TextRun { width, .. } = item { Some(*width) } else { None }).sum();
            (lines.len(), width)
        };
        let (ja_lines, ja_width) = measure("ja");
        let (en_lines, en_width) = measure("en");
        assert_eq!((ja_lines, en_lines), (3, 2), "ja breaks after wave dash");
        assert!((ja_width - 10.0).abs() < 1e-3, "ja first width={ja_width}");
        assert!((en_width - 20.0).abs() < 1e-3, "en first width={en_width}");
    }
    #[test] fn span_edges_preserve_space_break_opportunity() {
        let (doc, engine) = layout_document("<div id='root' style='width:20px;font-size:10px;line-height:12px'><span>foo</span> <span>bar</span></div>");
        let node = query(&doc, "#root");
        let frag_id = *engine.fragments().fragments_for_node(node).first().expect("root frag");
        let frag = engine.fragments().get(frag_id).expect("frag");
        assert!(engine.fragments().lines_for(frag).len() >= 2, "span edges must keep the space break");
        let (doc, engine) = layout_document("<div id='root' style='width:30px;font-size:10px;line-height:12px'><span>foo</span>bar</div>");
        let node = query(&doc, "#root");
        let frag_id = *engine.fragments().fragments_for_node(node).first().expect("root frag");
        let frag = engine.fragments().get(frag_id).expect("frag");
        assert_eq!(engine.fragments().lines_for(frag).len(), 1, "span edge must not create a break");
    }
    #[test] fn all_whitespace_text_node_preserves_prior_space() {
        let (doc, engine) = layout_document("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span>a </span>   <span> b</span></div>");
        let node = query(&doc, "#root");
        let frag_id = *engine.fragments().fragments_for_node(node).first().expect("root frag");
        let frag = engine.fragments().get(frag_id).expect("frag");
        let glyphs: u32 = engine.fragments().lines_for(frag).iter().flat_map(|line| engine.fragments().line_items(line)).filter_map(|item| if let LineItem::TextRun { glyph_len, .. } = item { Some(*glyph_len) } else { None }).sum();
        assert_eq!(glyphs, 3, "whitespace-only node must not reset prior_space");
    }
    #[test] fn font_cache_reports_face_clamped_weight() {
        use wave_text::fonts::{FontFaceDescriptors, FontRegistry};
        let bytes = real_font_bytes("Arimo.ttf");
        let mut fonts = FontRegistry::new();
        for (min, max) in [(400.0, 500.0), (600.0, 700.0)] {
            let face = FontFaceDescriptors { family: Some("Clamp".into()), weight_min: Some(min), weight_max: Some(max), ..Default::default() };
            fonts.register_font_with_descriptors(bytes.clone(), face).expect("face");
        }
        let style = BoxStyle { font_size: 10.0, font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Clamp"))].into(), font_weight: 750.0, ..BoxStyle::default() };
        let mut cache = FontChoices::default();
        cache.sync(&fonts);
        let (_, weight) = choose_font(&mut cache, &fonts, style.font_choice_key(), &style, "a", None).expect("font");
        assert!((weight - 700.0).abs() < 1e-3, "weight={weight}");
        let (_, cached) = choose_font(&mut cache, &fonts, style.font_choice_key(), &style, "a", None).expect("font");
        assert!((cached - 700.0).abs() < 1e-3, "cached weight={cached}");
        assert!((shape_options(&style, weight).weight - 700.0).abs() < 1e-3);
    }
    #[test] fn shaping_registered_face_uses_font_blob_path() {
        use wave_text::fonts::FontRegistry;
        let bytes = real_font_bytes("Arimo.ttf");
        let mut fonts = FontRegistry::new();
        fonts.register_font_bytes(bytes, Some("Blob"), Vec::new()).expect("font");
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Blob"))].into(), ..BoxStyle::default() };
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, style.clone());
        text(&mut tree, root_id, "abc", style);
        let mut tx = TextContext::new();
        tx.fonts = fonts;
        let (frags, id) = run_with_text(&tree, root_id, 100.0, &mut ExclusionSpace::new(), &mut tx);
        let line = lines(&frags, id)[0];
        assert!(frags.line_items(&line).iter().any(|item| matches!(item, LineItem::TextRun { glyph_len, .. } if *glyph_len > 0)));
    }
    #[test] fn dom_style_pointer_cache_validates_style_equality() {
        let mut doc = wave_dom::Document::from_html("<div id='root'><span id='sp' style='padding:10px'>x</span></div>");
        doc.resolve_styles();
        let span = query(&doc, "#sp");
        let key = doc.with_computed_style(span, |cv| cv as *const _ as usize).expect("computed");
        let mut boxes = BoxTree::new();
        let wrong = boxes.push_style(BoxStyle::default());
        boxes.cache_computed_style(key, wrong);
        let mut s = InlineScratch::default();
        let (mut tx, mut frags, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let mut ctx = LayoutCtx::new(Some(&doc), &boxes, &mut tx, &mut frags, &mut cache);
        let id = resolve_dom_style(&mut ctx, &mut s, span).expect("style");
        let style = style_by_id(&boxes, &s.dom_styles, id);
        assert!((style.padding()[0].resolve(100.0) - 10.0).abs() < 1e-3, "padding={:?}", style.padding());
    }
    #[test] fn inline_block_aspect_ratio_grows_to_auto_content_min_height() {
        let (doc, engine) = layout_document("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span id='ib' style='display:inline-block;width:10px;aspect-ratio:2'>foo bar baz</span></div>");
        let rect = engine.bounding_client_rect(query(&doc, "#ib")).expect("rect");
        assert!(rect.height > 12.0, "height={}", rect.height);
        let (doc, engine) = layout_document("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span id='ib' style='display:inline-block;width:10px;aspect-ratio:2;max-height:10px'>foo bar baz</span></div>");
        let rect = engine.bounding_client_rect(query(&doc, "#ib")).expect("rect");
        assert!((rect.height - 10.0).abs() < 1e-3, "height={}", rect.height);
    }
    fn inline_decoration_rect(html: &str) -> PhysicalRect {
        let (doc, engine) = layout_document(html);
        let span = query(&doc, "#sp");
        let frag_id = engine.fragments().inline_fragment_for_node(span).expect("inline fragment");
        let fragment = engine.fragments().get(frag_id).expect("fragment");
        let decorations: Vec<_> = engine.fragments().lines_for(fragment).iter().flat_map(|line| engine.fragments().line_items(line)).filter_map(|item| if let LineItem::InlineBoxDecoration { node_id: Some(node), rect, .. } = item { (*node == span).then_some(*rect) } else { None }).collect();
        assert_eq!(decorations.len(), 1, "decorations={decorations:?}");
        decorations[0]
    }
    #[test] fn rtl_inline_span_decoration_covers_full_width() {
        let ltr = inline_decoration_rect("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span id='sp' style='padding:0 10px;border:1px solid'>abc</span></div>");
        let rtl = inline_decoration_rect("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span id='sp' style='direction:rtl;padding:0 10px;border:1px solid'>abc</span></div>");
        assert!((ltr.width - rtl.width).abs() < 1e-3, "ltr={} rtl={}", ltr.width, rtl.width);
        assert!(rtl.width > 20.0, "width={}", rtl.width);
    }
    #[test] fn vertical_align_grows_plan_height_for_following_lines() {
        let mut tree = BoxTree::new();
        let ws = WhiteSpaceMode::PreLine;
        let root_id = root(&mut tree, BoxStyle { font_size: 16.0, line_height: Some(20.0), white_space: ws, ..BoxStyle::default() });
        aligned_text(&mut tree, root_id, "x\n", BoxStyle { display: DisplayMode::Inline, font_size: 16.0, line_height: Some(20.0), white_space: ws, vertical_align: VerticalAlign::Super, ..BoxStyle::default() });
        text(&mut tree, root_id, "y", BoxStyle { font_size: 16.0, line_height: Some(20.0), white_space: ws, ..BoxStyle::default() });
        let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
        let output = lines(&frags, id);
        assert_eq!(output.len(), 2);
        assert!(output[0].rect.height > 20.0, "height={}", output[0].rect.height);
        assert!(output[1].rect.y >= output[0].rect.y + output[0].rect.height - 1e-3, "first={:?} second={:?}", output[0].rect, output[1].rect);
    }
    #[test] fn inline_root_sets_ink_overflow_for_lines_and_atomics() {
        let (doc, engine) = layout_document("<div id='root' style='height:0;overflow:visible;font-size:10px;line-height:12px'>visible</div>");
        let node = query(&doc, "#root");
        let frag_id = *engine.fragments().fragments_for_node(node).first().expect("frag");
        let frag = engine.fragments().get(frag_id).expect("frag");
        assert!(frag.border_rect.height.abs() < 1e-3);
        let ink = frag.ink_overflow(engine.fragments());
        assert!(ink.height >= 12.0 - 1e-3, "ink={ink:?}");
        let (doc, engine) = layout_document("<div id='root' style='height:0;overflow:visible'><span id='ib' style='display:inline-block;width:10px;height:30px'></span></div>");
        let node = query(&doc, "#root");
        let frag_id = *engine.fragments().fragments_for_node(node).first().expect("frag");
        let frag = engine.fragments().get(frag_id).expect("frag");
        let ink = frag.ink_overflow(engine.fragments());
        assert!(ink.height >= 30.0 - 1e-3, "ink={ink:?}");
    }
    #[test] fn inline_root_auto_margins_use_containing_block_direction() {
        let (doc, engine) = layout_document("<div id='parent' style='width:300px'><div id='child' style='direction:rtl;width:100px;margin:0'>x</div></div>");
        let parent = engine.bounding_client_rect(query(&doc, "#parent")).expect("parent rect");
        let rect = engine.bounding_client_rect(query(&doc, "#child")).expect("rect");
        assert!((rect.x - parent.x).abs() < 1e-3, "parent={} child={}", parent.x, rect.x);
    }
    #[test] fn inline_root_clips_paint_contain_sets_clips_overflow() {
        let (doc, engine) = layout_document("<div id='root' style='contain:paint'>x</div>");
        let node = query(&doc, "#root");
        let frag_id = *engine.fragments().fragments_for_node(node).first().expect("frag");
        assert!(engine.fragments().get(frag_id).expect("frag").clips_overflow());
    }
    #[test] fn rtl_inline_container_mirrors_visual_order() {
        let html = "<div id='root' style='width:100px;direction:rtl'><span id='a' style='display:inline-block;width:20px;height:10px'></span><span id='b' style='display:inline-block;width:20px;height:10px'></span></div>";
        let (doc, engine) = layout_document(html);
        let root_x = engine.bounding_client_rect(query(&doc, "#root")).expect("root rect").x;
        let a = engine.bounding_client_rect(query(&doc, "#a")).expect("a rect");
        let b = engine.bounding_client_rect(query(&doc, "#b")).expect("b rect");
        assert!((a.x - (root_x + 80.0)).abs() < 1e-3, "a.x={} root_x={}", a.x, root_x);
        assert!((b.x - (root_x + 60.0)).abs() < 1e-3, "b.x={} root_x={}", b.x, root_x);
        let ltr = "<div id='root' style='width:100px'><span id='a' style='display:inline-block;width:20px;height:10px'></span><span id='b' style='display:inline-block;width:20px;height:10px'></span></div>";
        let (doc, engine) = layout_document(ltr);
        let root_x = engine.bounding_client_rect(query(&doc, "#root")).expect("root rect").x;
        let a = engine.bounding_client_rect(query(&doc, "#a")).expect("a rect");
        let b = engine.bounding_client_rect(query(&doc, "#b")).expect("b rect");
        assert!((a.x - root_x).abs() < 1e-3, "a.x={} root_x={}", a.x, root_x);
        assert!((b.x - (root_x + 20.0)).abs() < 1e-3, "b.x={} root_x={}", b.x, root_x);
    }
    fn bidi_line(container: &str, content: &str) -> (Vec<f32>, Vec<bool>, f32) {
        let (doc, engine) = layout_document(&format!("<!doctype html><html><head><style>#root{{width:400px;font:16px monospace}}b{{display:inline-block;width:20px;height:10px}}.l{{direction:ltr}}.r{{direction:rtl}}</style></head><body><div id='root' style='{container}'>{content}</div></body></html>"));
        let frags = engine.fragments();
        let root = frags.fragments_for_node(query(&doc, "#root")).first().and_then(|id| frags.get(*id)).expect("root fragment");
        let items: Vec<&LineItem> = frags.lines_for(root).iter().flat_map(|line| frags.line_items(line)).collect();
        let atom_x = |node: NodeId| items.iter().find_map(|item| match item {
            LineItem::AtomicBox { fragment_id, x, .. } if frags.get(*fragment_id).is_some_and(|atom| atom.node_id == Some(node)) => Some(*x),
            _ => None,
        });
        let atoms = doc.query_selector_all(doc.root(), "b").expect("selector").into_iter().map(|node| atom_x(node).expect("atomic item")).collect();
        let (mut rtl_runs, mut text) = (Vec::new(), 0.0f32);
        for item in &items {
            if item.is_newline() { continue; }
            if let LineItem::TextRun { width, is_rtl, .. } = item { rtl_runs.push(*is_rtl); text += *width; }
        }
        (atoms, rtl_runs, text)
    }
    fn assert_atom_x(container: &str, content: &str, base: f32, text_ratio: f32) {
        let (atoms, _, text) = bidi_line(container, content);
        let (x, want) = (atoms[0], base + text_ratio * text);
        assert!((x - want).abs() < 1.0 / 32.0, "{container}: {content}: x={x} want={want} text={text}");
    }
    fn assert_atom_x_from_end(container: &str, content: &str, text_ratio: f32) {
        let (atoms, _, text) = bidi_line(container, content);
        let want = 400.0 - 20.0 - text + text_ratio * text;
        assert!((atoms[0] - want).abs() < 1e-2, "{container}: {content}: x={} want={want} text={text}", atoms[0]);
    }
    #[test] fn rtl_paragraph_resolves_atomic_level_from_its_text() {
        for (content, text_on_right) in [
            ("<b></b>item", 0.0),
            ("<b class='l'></b>item", 0.0),
            ("<b class='l' style='display:inline-flex'></b>item", 0.0),
            ("<b class='l' style='display:inline-grid'></b>item", 0.0),
            ("item<b></b>", 1.0),
            ("item<b class='l'></b>", 1.0),
            ("ab<b></b>cd", 0.5),
            ("ab<b class='l'></b>cd", 0.5),
            ("<b></b>12", 0.0),
            ("<b class='l'></b>\u{05D0}\u{05D1}", 0.0),
            ("1<b></b>234", 0.25),
            ("a<b></b>234", 0.75),
            ("\u{0661}<b></b>\u{0662}\u{0663}\u{0664}", 0.25),
        ] {
            assert_atom_x("direction:rtl", content, 380.0, -text_on_right);
        }
        assert_atom_x("direction:rtl", "<b class='l' style='width:0'></b>item", 400.0, 0.0);
        assert_eq!(bidi_line("direction:rtl", "<b class='l'></b><b class='l'></b>").0, [380.0, 360.0]);
    }
    #[test] fn ltr_paragraph_resolves_atomic_level_from_its_text() {
        for (content, text_on_left) in [
            ("<b class='r'></b>item", 0.0),
            ("item<b class='r'></b>", 1.0),
            ("ab<b class='r'></b>cd", 0.5),
            ("<b class='r'></b>\u{05D0}\u{05D1}", 0.0),
            ("\u{05D0}\u{05D1}<b class='r'></b>", 1.0),
            ("\u{05D0}<b></b>\u{05D1}\u{05D2}\u{05D3}", 0.75),
            ("\u{05D0}<b></b>123", 0.75),
        ] {
            assert_atom_x("", content, 0.0, text_on_left);
        }
        assert_eq!(bidi_line("", "<b class='r'></b><b class='r'></b>").0, [0.0, 20.0]);
    }
    #[test] fn atomic_level_follows_isolates_overrides_and_plaintext() {
        assert_atom_x("direction:rtl", "a<span style='direction:ltr;unicode-bidi:isolate'><b></b>bcd</span>", 380.0, -1.0);
        assert_atom_x("", "a<span style='direction:rtl;unicode-bidi:isolate'><b></b>bcd</span>", 0.0, 1.0);
        assert_atom_x("", "<span style='direction:rtl;unicode-bidi:bidi-override'>a<b></b>bcd</span>", 0.0, 0.75);
        assert_atom_x("unicode-bidi:plaintext;text-align:left", "<b></b>\u{05D0}\u{05D1}", 0.0, 1.0);
        assert_atom_x("unicode-bidi:plaintext;text-align:left", "\u{05D0}\u{05D1}<br><b></b>cd", 0.0, 0.0);
    }
    #[test] fn root_bidi_override_orders_its_own_content() {
        assert_atom_x("unicode-bidi:bidi-override;direction:ltr", "&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;", 0.0, 0.75);
        assert_atom_x("unicode-bidi:isolate-override;direction:ltr", "&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;", 0.0, 0.75);
        assert_atom_x("unicode-bidi:bidi-override;direction:ltr", "a<b></b>&#x5D0;bc", 0.0, 0.25);
        assert_atom_x_from_end("unicode-bidi:isolate-override;direction:rtl", "abcde<b></b>f", 1.0 / 6.0);
        assert_atom_x_from_end("unicode-bidi:bidi-override;direction:rtl", "abc<b></b>&#x5D0;", 0.25);
        assert_atom_x("direction:ltr", "&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;", 0.0, 0.25);
    }
    #[test] fn plaintext_paragraph_direction_drives_start_alignment() {
        assert_atom_x_from_end("unicode-bidi:plaintext;text-align:start", "&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;", 0.25);
        assert_atom_x("unicode-bidi:plaintext;text-align:start", "abcde<b></b>f", 0.0, 5.0 / 6.0);
        assert_atom_x_from_end("unicode-bidi:plaintext;direction:rtl;text-align:end", "abcde<b></b>f", 5.0 / 6.0);
        assert_atom_x("unicode-bidi:plaintext;text-align:left", "&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;", 0.0, 0.25);
    }
    #[test] fn block_isolate_and_embed_keep_normal_boxes() {
        for container in ["unicode-bidi:isolate", "unicode-bidi:embed"] {
            for content in ["&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;", "abc<b></b>def"] {
                assert_eq!(bidi_line(container, content), bidi_line("", content), "{container}: {content}");
            }
        }
    }
    #[test] fn plaintext_aligns_each_paragraph_by_its_own_direction() {
        let (doc, engine) = layout_document("<!doctype html><html><head><style>#root{width:400px;font:16px monospace}</style></head><body><div id='root' style='unicode-bidi:plaintext;text-align:start'>abc<br>&#x5D0;&#x5D1;&#x5D2;</div></body></html>");
        let frags = engine.fragments();
        let root = frags.fragments_for_node(query(&doc, "#root")).first().and_then(|id| frags.get(*id)).expect("root fragment");
        let runs: Vec<(f32, f32)> = frags.lines_for(root).iter().flat_map(|line| frags.line_items(line)).filter(|item| !item.is_newline()).filter_map(|item| match item {
            LineItem::TextRun { x, width, .. } => Some((*x, *width)),
            _ => None,
        }).collect();
        assert_eq!(runs.len(), 2, "runs={runs:?}");
        assert!(runs[0].0.abs() < 1e-2, "first paragraph x={}", runs[0].0);
        let right = runs[1].0 + runs[1].1;
        assert!((right - 400.0).abs() < 1.0 / 32.0, "second paragraph right={right}");
    }
    #[test] fn plain_latin_paragraph_keeps_one_text_run() {
        let (doc, engine) = layout_document("<!doctype html><html><head><style>#root{width:400px;font:16px monospace}</style></head><body><div id='root'>abcdef</div></body></html>");
        let frags = engine.fragments();
        let root = frags.fragments_for_node(query(&doc, "#root")).first().and_then(|id| frags.get(*id)).expect("root fragment");
        let runs: Vec<(u32, u32)> = frags.lines_for(root).iter().flat_map(|line| frags.line_items(line)).filter_map(|item| match item {
            LineItem::TextRun { source_start, source_end, .. } => Some((*source_start, *source_end)),
            _ => None,
        }).collect();
        assert_eq!(runs, [(0, 6)], "runs={runs:?}");
    }
    #[test] fn root_override_markers_keep_text_source_offsets() {
        let (doc, engine) = layout_document("<!doctype html><html><head><style>#root{width:400px;font:16px monospace}</style></head><body><div id='root' style='unicode-bidi:bidi-override;direction:ltr'>&#x5D1;-&#x5D0;</div></body></html>");
        let frags = engine.fragments();
        let root = frags.fragments_for_node(query(&doc, "#root")).first().and_then(|id| frags.get(*id)).expect("root fragment");
        let runs: Vec<(u32, u32)> = frags.lines_for(root).iter().flat_map(|line| frags.line_items(line)).filter_map(|item| match item {
            LineItem::TextRun { source_start, source_end, .. } => Some((*source_start, *source_end)),
            _ => None,
        }).collect();
        assert_eq!(runs.first().map(|run| run.0), Some(0), "runs={runs:?}");
        assert_eq!(runs.iter().map(|run| run.1).max(), Some(5), "runs={runs:?}");
    }
    #[test] fn forced_breaks_bound_bidi_paragraphs_and_keep_overrides() {
        assert_atom_x("direction:rtl", "item<b></b><br>item", 380.0, -0.5);
        assert_atom_x("direction:rtl;white-space:pre", "item<b></b>\nitem", 380.0, -0.5);
        assert_atom_x("", "<span style='direction:rtl;unicode-bidi:bidi-override'>ab<br>a<b></b>bcd</span>", 0.0, 0.5);
        assert_eq!(bidi_line("", "<span style='direction:rtl;unicode-bidi:bidi-override'>ab<br>cd</span>").1, [true, true]);
        assert_eq!(bidi_line("direction:rtl", "ab!<br>cd").1, [true, false, false]);
    }
    #[test] fn atomic_separates_numbers_and_trailing_spaces_around_it() {
        assert_eq!(bidi_line("direction:rtl", "1.<b></b>2").1, [false, true, false]);
        assert_atom_x("direction:rtl;width:70px", "ab<u> </u><b></b> cd", 50.0, 0.0);
    }
    #[test] fn atomic_margins_stay_on_their_physical_sides() {
        assert_atom_x("direction:rtl", "<b class='l' style='margin-left:30px'></b>item", 380.0, 0.0);
        assert_atom_x("direction:rtl", "item<b class='l' style='margin-left:30px'></b>", 380.0, -1.0);
        assert_atom_x("direction:rtl", "ab<b style='margin-left:30px'></b>cd", 380.0, -0.5);
        assert_atom_x("direction:rtl", "<span style='padding:0 5px'><b class='l'></b></span>item", 375.0, 0.0);
        assert_atom_x("", "<b class='r' style='margin-left:30px'></b>item", 30.0, 0.0);
        assert_atom_x("", "<b class='r' style='margin-right:30px'></b>item", 0.0, 0.0);
        let (doc, engine) = layout_document("<div id='root' style='writing-mode:sideways-lr;width:100px;height:100px'><span id='a' style='display:inline-block;width:10px;height:20px;margin-bottom:30px'></span></div>");
        let root = engine.bounding_client_rect(query(&doc, "#root")).expect("root rect");
        let atom = engine.bounding_client_rect(query(&doc, "#a")).expect("atomic rect");
        assert!((atom.y - root.y - 50.0).abs() < 1e-3, "y={} root_y={}", atom.y, root.y);
    }
    #[test] fn rtl_text_align_positions_line_horizontally() {
        for (align, want) in [(TextAlign::Left, 0.0), (TextAlign::Right, 180.0), (TextAlign::Center, 90.0)] {
            let mut tree = BoxTree::new();
            let root_id = root(&mut tree, BoxStyle { width: LengthPctAuto::Px(200.0), direction: Direction::Rtl, text_align: align, ..BoxStyle::default() });
            let atom = tree.alloc_box_with_style(BoxKind::InlineBlock, None, BoxStyle { display: DisplayMode::InlineBlock, width: LengthPctAuto::Px(20.0), height: LengthPctAuto::Px(10.0), direction: Direction::Rtl, ..BoxStyle::default() });
            tree.append_child(root_id, atom);
            let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
            let x = find_frag(&frags, id, atom).and_then(|fragment| frags.get(fragment)).map(|fragment| fragment.border_rect.x).unwrap_or(-1.0);
            assert!((x - want).abs() < 1e-3, "align={align:?} x={x} want={want}");
        }
    }
    #[test] fn overflow_wrap_anywhere_splits_on_grapheme_clusters() {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, BoxStyle { font_size: 10.0, line_height: Some(12.0), ..BoxStyle::default() });
        let style = BoxStyle { font_size: 10.0, line_height: Some(12.0), overflow_wrap: OverflowWrap::Anywhere, ..BoxStyle::default() };
        text(&mut tree, root_id, "👨‍👩‍👧‍👦👨‍👩‍👧‍👦", style);
        let (frags, id) = run(&tree, root_id, 10.0, &mut ExclusionSpace::new());
        let starts: Vec<u32> = lines(&frags, id).iter().flat_map(|line| frags.line_items(line)).filter_map(|item| if let LineItem::TextRun { source_start, .. } = item { Some(*source_start) } else { None }).collect();
        assert!(starts.contains(&0), "starts={starts:?}");
        assert!(starts.contains(&25), "starts={starts:?}");
        assert!(!starts.contains(&29), "starts={starts:?}");
    }
    #[test] fn wrapped_rtl_inline_span_decorations_have_positive_width() {
        let (doc, engine) = layout_document("<div id='root' style='width:30px;font-size:10px;line-height:12px'><span id='sp' style='direction:rtl;padding:0 2px;border:1px solid'>abc def</span></div>");
        let span = query(&doc, "#sp");
        let frag_id = engine.fragments().inline_fragment_for_node(span).expect("inline fragment");
        let fragment = engine.fragments().get(frag_id).expect("fragment");
        let rects: Vec<PhysicalRect> = engine.fragments().lines_for(fragment).iter().flat_map(|line| engine.fragments().line_items(line)).filter_map(|item| if let LineItem::InlineBoxDecoration { node_id: Some(node), rect, .. } = item { (*node == span).then_some(*rect) } else { None }).collect();
        assert!(rects.len() >= 2, "rects={rects:?}");
        for rect in &rects { assert!(rect.width > 0.0, "rect={rect:?}"); }
    }
    #[test] fn inline_layout_aspect_ratio_border_box_uses_border_edges() {
        let (doc, engine) = layout_document("<div id='root' style='width:200px'><div id='c' style='width:100px;border:20px solid;box-sizing:border-box;aspect-ratio:2/1;overflow:hidden'>x</div></div>");
        let rect = engine.bounding_client_rect(query(&doc, "#c")).expect("rect");
        assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
        assert!((rect.height - 50.0).abs() < 1e-3, "height={}", rect.height);
        let (doc, engine) = layout_document("<div id='root' style='width:200px'><div id='c' style='width:100px;border:20px solid;box-sizing:border-box;aspect-ratio:auto 2/1;overflow:hidden'>x</div></div>");
        let rect = engine.bounding_client_rect(query(&doc, "#c")).expect("rect");
        assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
        assert!((rect.height - 70.0).abs() < 1e-3, "height={}", rect.height);
        let (doc, engine) = layout_document("<div id='root' style='width:200px'><span id='ib' style='display:inline-block;width:100px;border:20px solid;box-sizing:border-box;aspect-ratio:2/1;overflow:hidden'>x</span></div>");
        let rect = engine.bounding_client_rect(query(&doc, "#ib")).expect("rect");
        assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
        assert!((rect.height - 50.0).abs() < 1e-3, "height={}", rect.height);
    }
    #[test] fn inline_layout_ratio_auto_block_min_honors_overflow() {
        let layout_height = |extra: &str| {
            let html = format!("<div id='root' style='width:200px'><div id='c' style='width:100px;aspect-ratio:1/1;{extra}'><span style='display:inline-block;width:10px;height:600px'></span></div></div>");
            let (doc, engine) = layout_document(&html);
            engine.bounding_client_rect(query(&doc, "#c")).expect("rect").height
        };
        assert!((layout_height("overflow:hidden") - 100.0).abs() < 1e-3);
        assert!((layout_height("min-height:0") - 100.0).abs() < 1e-3);
        assert!((layout_height("overflow:visible") - 600.0).abs() < 1e-3);
    }
    #[test] fn inline_layout_ratio_inline_auto_min_honors_overflow_x() {
        let layout_width = |extra: &str| {
            let html = format!("<div id='root' style='width:800px'><div id='c' style='height:100px;aspect-ratio:1/1;{extra}'><span style='display:inline-block;width:600px;height:10px'></span></div></div>");
            let (doc, engine) = layout_document(&html);
            engine.bounding_client_rect(query(&doc, "#c")).expect("rect").width
        };
        assert!((layout_width("overflow:hidden") - 100.0).abs() < 1e-3);
        assert!((layout_width("overflow:visible") - 600.0).abs() < 1e-3);
    }
    #[test] fn inline_root_block_derives_inline_from_height_and_centers_margins() {
        let (doc, engine) = layout_document("<div id='root' style='width:200px'><div id='c' style='height:100px;aspect-ratio:1/1;margin:auto'>x</div></div>");
        let root_x = engine.bounding_client_rect(query(&doc, "#root")).expect("root rect").x;
        let rect = engine.bounding_client_rect(query(&doc, "#c")).expect("rect");
        assert!((rect.x - (root_x + 50.0)).abs() < 1e-3, "x={} root_x={}", rect.x, root_x);
        assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
        assert!((rect.height - 100.0).abs() < 1e-3, "height={}", rect.height);
        let (doc, engine) = layout_document("<div id='root' style='width:200px'><div id='c' style='height:100px;aspect-ratio:1/1'>x</div></div>");
        let root_x = engine.bounding_client_rect(query(&doc, "#root")).expect("root rect").x;
        let rect = engine.bounding_client_rect(query(&doc, "#c")).expect("rect");
        assert!((rect.x - root_x).abs() < 1e-3, "x={} root_x={}", rect.x, root_x);
        assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
    }
    #[test] fn inline_root_transfers_max_height_to_intrinsic_width() {
        let (doc, engine) = layout_document("<div id='root' style='width:200px'><div id='c' style='width:max-content;max-height:100px;aspect-ratio:1/1'><span style='display:inline-block;width:200px;height:10px'></span></div></div>");
        let rect = engine.bounding_client_rect(query(&doc, "#c")).expect("rect");
        assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
        assert!((rect.height - 100.0).abs() < 1e-3, "height={}", rect.height);
    }
    #[test]
    fn calc_size_resolves_the_basis_before_adding_the_sum() {
        let spans = "<span style='display:inline-block;width:20px;height:10px'></span><span style='display:inline-block;width:20px;height:10px'></span>";
        let html = format!("<!doctype html><style>body{{margin:0}}</style>\
            <div style='width:100px'><div id=a style='width:fit-content;height:100px'><div id=b style='width:calc-size(fit-content, size + 70px)'>{spans}</div></div></div>\
            <div style='width:100px'><div id=c style='width:calc-size(max-content, size + 70px)'>{spans}</div></div>\
            <div style='width:100px'><div id=d style='width:calc-size(min-content, size + 70px)'>{spans}</div></div>\
            <div style='width:100px'><div id=e style='width:calc-size(auto, size + 70px)'>{spans}</div></div>\
            <div style='width:100px'><div id=f style='width:calc-size(60px, size + 70px)'></div></div>");
        let (doc, engine) = layout_document(&html);
        for (id, want) in [("a", 100.0), ("b", 110.0), ("c", 110.0), ("d", 90.0), ("e", 170.0), ("f", 130.0)] {
            let rect = engine.bounding_client_rect(query(&doc, &format!("#{id}"))).expect("rect");
            assert!((rect.width - want).abs() < 1e-2, "{id}: width={} want={want}", rect.width);
        }
    }
    #[test] fn reorder_inline_edges_matches_old_algorithm() {
        fn edge(node: Option<NodeId>, start: bool, rtl: bool) -> Edge { Edge { node_id: node, is_ruby: false, generated_by: None, width: 0.0, margin: 0.0, opacity: 1.0, level: 0, break_after: false, start, rtl, offset_x: 0.0, offset_y: 0.0, border: 0.0, clone: false, other_width: 0.0, ascent: 0.0, descent: 0.0, extents: BoxExtents::default(), base: BaselineShift::default(), cut_start: false, cut_end: false, plain: false, stand_in: false, counts_up: false, has_margin: false } }
        fn visual(item: Visual) -> VisualItem { VisualItem { level: 0, width: 1.0, extra: 0.0, trim_trailing: false, item } }
        fn push_edge(pool: &mut Vec<Edge>, edge: Edge) -> u32 {
            let index = u32::try_from(pool.len()).unwrap_or(u32::MAX);
            pool.push(edge);
            index
        }
        fn old_range(items: &[Item], pool: &[Edge], idx: usize, edge: Edge) -> (usize, usize) {
            let Some(target) = edge.node_id else { return (idx, idx); };
            let found = |item: &Item, start: bool| matches!(item, Item::Edge(i) if pool.get(*i as usize).is_some_and(|e| e.start == start && e.node_id == Some(target)));
            if edge.start { (idx, items[idx + 1..].iter().position(|item| found(item, false)).map_or(items.len(), |off| idx + 1 + off)) }
            else { (items[..idx].iter().rposition(|item| found(item, true)).unwrap_or(0), idx) }
        }
        fn old_reorder(items: &[Item], pool: &[Edge], visuals: &[VisualItem], order: &mut Vec<usize>) {
            let mut edges: SmallVec<[(usize, usize, usize, usize, usize, bool); 8]> = SmallVec::new();
            for (visual_idx, entry) in visuals.iter().enumerate() {
                let Visual::Edge(item_idx) = entry.item else { continue };
                let Some(Item::Edge(index)) = items.get(item_idx).copied() else { continue };
                let Some(edge) = pool.get(index as usize) else { continue };
                if edge.node_id.is_none() { continue; }
                let (lo, hi) = old_range(items, pool, item_idx, *edge);
                edges.push((hi.saturating_sub(lo), item_idx, visual_idx, lo, hi, edge.is_line_left()));
            }
            crate::sort::sort_keyed(&mut edges, &mut |edge| (edge.0, edge.1));
            for (_, item_idx, visual_idx, lo, hi, line_left) in edges {
                let Some((min_pos, max_pos)) = inner_visual_span(items, &[], visuals, order, lo, hi) else {
                    let partner = if item_idx == lo { hi } else { lo };
                    place_empty_span_edge(visuals, order, visual_idx, partner, line_left);
                    continue;
                };
                let Some(cur_pos) = order.iter().position(|&v| v == visual_idx) else { continue };
                order.remove(cur_pos);
                let target = if line_left { if cur_pos < min_pos { min_pos - 1 } else { min_pos } } else { if cur_pos < max_pos { max_pos } else { max_pos + 1 } };
                order.insert(target, visual_idx);
            }
        }
        let mut cases = Vec::new();
        let (mut items, mut pool, mut visuals) = (Vec::new(), Vec::new(), Vec::new());
        for k in 0..24u32 {
            let node = NodeId::from_index(k + 1).unwrap();
            items.push(Item::Edge(push_edge(&mut pool, edge(Some(node), true, k % 2 == 0))));
            visuals.push(visual(Visual::Edge(items.len() - 1)));
            if k % 3 == 0 { items.push(Item::Edge(push_edge(&mut pool, edge(None, true, false)))); visuals.push(visual(Visual::Atomic(items.len() - 1))); }
        }
        for k in (0..24u32).rev() {
            let node = NodeId::from_index(k + 1).unwrap();
            items.push(Item::Edge(push_edge(&mut pool, edge(Some(node), false, k % 2 == 0))));
            visuals.push(visual(Visual::Edge(items.len() - 1)));
        }
        let order: Vec<usize> = (0..visuals.len()).rev().collect();
        cases.push((items, pool, visuals, order));
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut rnd = move || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed };
        for _ in 0..12 {
            let n = 40 + (rnd() % 25) as usize;
            let mut pool = vec![edge(None, true, false)];
            let mut items = vec![Item::Edge(0); n];
            let mut content = vec![true; n];
            for _ in 0..30 {
                let node = NodeId::from_index((rnd() % 12 + 1) as u32).unwrap();
                let (a, b) = ((rnd() as usize) % n, (rnd() as usize) % n);
                let (s, e) = if a <= b { (a, b) } else { (b, a) };
                let rtl = rnd() & 1 == 0;
                items[s] = Item::Edge(push_edge(&mut pool, edge(Some(node), true, rtl)));
                items[e] = Item::Edge(push_edge(&mut pool, edge(Some(node), false, rtl)));
                content[s] = false;
                content[e] = false;
            }
            let mut visuals = Vec::new();
            for i in 0..n {
                if content[i] && rnd() % 3 != 0 { visuals.push(visual(Visual::Atomic(i))); }
                else if let Item::Edge(index) = items[i] { if pool.get(index as usize).is_some_and(|e| e.node_id.is_some()) { visuals.push(visual(Visual::Edge(i))); } }
            }
            let mut order: Vec<usize> = (0..visuals.len()).collect();
            for i in (1..order.len()).rev() { let j = (rnd() as usize) % (i + 1); order.swap(i, j); }
            cases.push((items, pool, visuals, order));
        }
        for (items, pool, visuals, order) in cases {
            let (mut old, mut new) = (order.clone(), order.clone());
            old_reorder(&items, &pool, &visuals, &mut old);
            let mut ranges = Vec::new();
            compute_edge_ranges(&items, &pool, &mut ranges);
            reorder_inline_edges_for_bidi(&items, &[], &pool, &visuals, &mut new, (0, items.len()), &ranges);
            assert_eq!(new, old);
        }
    }
    fn evicted_page(body: &str, width: f32, height: f32) -> (wave_dom::Document, TextContext, crate::LayoutEngine) {
        let mut doc = wave_dom::Document::from_html(&format!("<!doctype html><html><head><style>body,p{{margin:0}}</style></head><body>{body}</body></html>"));
        doc.set_viewport(wave_dom::Viewport { width, height, hidpi_scale: 1.0 });
        doc.resolve_styles();
        let (mut text, mut engine) = (TextContext::new(), crate::LayoutEngine::new());
        engine.set_inline_eviction_enabled(true);
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        (doc, text, engine)
    }
    fn qnode(doc: &wave_dom::Document, sel: &str) -> NodeId { doc.query_selector(doc.root(), sel).expect("selector").expect("node") }
    fn qtext(doc: &wave_dom::Document, node: NodeId) -> NodeId { doc.links(node).and_then(|l| l.first_child()).expect("text child") }
    fn qrect(doc: &wave_dom::Document, engine: &crate::LayoutEngine, sel: &str) -> PhysicalRect { engine.bounding_client_rect(qnode(doc, sel)).expect("rect") }
    /// Shape the evicted text around `node`, as a rect read does before it asks for a place.
    fn qshape(doc: &wave_dom::Document, engine: &mut crate::LayoutEngine, text: &mut TextContext, node: NodeId) {
        let mut current = Some(node);
        while let Some(id) = current {
            let evicted = engine.fragments().fragments_for_node(id).first().copied().filter(|&frag| matches!(engine.fragments().get(frag).map(|f| f.payload()), Some(FragmentPayload::EvictedInline { .. })));
            if let Some(frag) = evicted { engine.ensure_inline_shaped(doc, text, frag); return; }
            current = doc.links(id).and_then(|links| links.parent);
        }
    }
    fn qfresh(doc: &wave_dom::Document) -> crate::LayoutEngine { let mut fresh = crate::LayoutEngine::new(); fresh.set_inline_eviction_enabled(false); let _ = fresh.layout_document(doc, &mut TextContext::new()); fresh }
    fn qevicted(engine: &crate::LayoutEngine, sel_node: NodeId) -> bool { engine.fragments().fragments_for_node(sel_node).first().and_then(|&id| engine.fragments().get(id)).is_some_and(|f| matches!(f.payload(), FragmentPayload::EvictedInline { .. })) }
    #[test] fn evicted_edit_while_ineligible_then_resize() {
        let (mut doc, mut text, mut engine) = evicted_page("<div style='height:200px'></div><p id='p' style='width:150px'>one two three four five six seven eight nine ten</p>", 800.0, 400.0);
        let p = qnode(&doc, "#p"); let tn = qtext(&doc, p);
        assert!(!qevicted(&engine, p));
        assert!(doc.set_text(tn, "alpha beta gamma delta epsilon zeta eta theta"));
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        doc.set_viewport(wave_dom::Viewport { width: 160.0, height: 60.0, hidpi_scale: 1.0 });
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        assert!(qevicted(&engine, p));
        let fresh = qfresh(&doc);
        assert_eq!(qrect(&doc, &engine, "#p"), qrect(&doc, &fresh, "#p"));
    }
    #[test] fn evicted_offscreen_link_keeps_its_rects() {
        let (doc, mut text, mut engine) = evicted_page("<div style='height:3000px'></div><p id='p'>read <a id='a' href='#'>the link</a> now</p>", 800.0, 720.0);
        let p = qnode(&doc, "#p"); let a = qnode(&doc, "#a");
        assert!(qevicted(&engine, p));
        assert!(engine.fragments().fragments_for_node(a).is_empty(), "a plain link keeps no stand-in");
        let fresh = qfresh(&doc);
        assert_eq!(qrect(&doc, &engine, "#p"), qrect(&doc, &fresh, "#p"));
        qshape(&doc, &mut engine, &mut text, a);
        assert_eq!(qrect(&doc, &engine, "#a"), qrect(&doc, &fresh, "#a"));
    }
    #[test] fn evicted_in_place_text_edit_after_evicted_layout() {
        let (mut doc, mut text, mut engine) = evicted_page("<div style='height:3000px'></div><p id='p' style='width:150px'>word word word word word word word word</p>", 800.0, 720.0);
        let p = qnode(&doc, "#p"); let tn = qtext(&doc, p);
        assert!(qevicted(&engine, p));
        let frag = engine.fragments().fragments_for_node(p)[0];
        assert!(engine.fragments().inline_fragments_for_node(tn).any(|id| id == frag), "eviction registers the text node");
        assert!(doc.set_text(tn, "new words that wrap over more than one line here"));
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        let p2 = qnode(&doc, "#p"); let tn2 = qtext(&doc, p2);
        let frag2 = engine.fragments().fragments_for_node(p2)[0];
        assert!(engine.fragments().inline_fragments_for_node(tn2).any(|id| id == frag2), "edited text node stays registered");
        let fresh = qfresh(&doc);
        assert_eq!(qrect(&doc, &engine, "#p"), qrect(&doc, &fresh, "#p"));
    }
    #[test] fn evicted_plain_elements_match_full_layout() {
        let (doc, mut text, mut engine) = evicted_page("<div style='height:3000px'></div><p id='p' style='width:120px'>read <a id='a' href='#'>the link</a> and <code id='c'>code()</code> then <span id='s'>a span</span> end</p>", 800.0, 720.0);
        let p = qnode(&doc, "#p");
        assert!(qevicted(&engine, p));
        for sel in ["#a", "#c", "#s"] {
            let node = qnode(&doc, sel);
            assert!(engine.fragments().fragments_for_node(node).is_empty(), "{sel} keeps no stand-in");
            let frag = engine.fragments().fragments_for_node(p)[0];
            assert!(engine.fragments().inline_fragments_for_node(node).any(|id| id == frag), "{sel} is registered");
        }
        let fresh = qfresh(&doc);
        for sel in ["#p", "#a", "#c", "#s"] {
            qshape(&doc, &mut engine, &mut text, qnode(&doc, sel));
            assert_eq!(qrect(&doc, &engine, sel), qrect(&doc, &fresh, sel), "{sel}");
        }
    }
    #[test] fn evicted_width_resize_keeps_evicted_rects() {
        let (mut doc, mut text, mut engine) = evicted_page("<div style='height:3000px'></div><p id='p'>short single line</p>", 800.0, 720.0);
        let p = qnode(&doc, "#p");
        assert!(qevicted(&engine, p));
        for width in [760.0, 800.0] {
            doc.set_viewport(wave_dom::Viewport { width, height: 720.0, hidpi_scale: 1.0 });
            doc.resolve_styles();
            let _ = engine.layout_document_incremental(&mut doc, &mut text);
            let p2 = qnode(&doc, "#p");
            assert!(qevicted(&engine, p2), "width {width} keeps the evicted fragment");
            let fresh = qfresh(&doc);
            assert_eq!(qrect(&doc, &engine, "#p"), qrect(&doc, &fresh, "#p"), "width {width}");
        }
    }
    #[test] fn evicted_edit_inside_link_invalidates() {
        let (mut doc, mut text, mut engine) = evicted_page("<div style='height:3000px'></div><p id='p' style='width:150px'>before <a id='a' href='#'>the link</a> after</p>", 800.0, 720.0);
        let p = qnode(&doc, "#p"); let a = qnode(&doc, "#a"); let tn = qtext(&doc, a);
        assert!(qevicted(&engine, p));
        assert!(doc.set_text(tn, "a much longer link text that wraps"));
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        let p2 = qnode(&doc, "#p"); let a2 = qnode(&doc, "#a");
        assert!(qevicted(&engine, p2));
        let frag = engine.fragments().fragments_for_node(p2)[0];
        assert!(engine.fragments().inline_fragments_for_node(a2).any(|id| id == frag), "edited link stays registered");
        let fresh = qfresh(&doc);
        for sel in ["#p", "#a"] {
            qshape(&doc, &mut engine, &mut text, qnode(&doc, sel));
            assert_eq!(qrect(&doc, &engine, sel), qrect(&doc, &fresh, sel), "{sel}");
        }
    }
    #[test] fn evicted_paragraphs_match_full_layout() {
        let (doc, mut text, mut engine) = evicted_page("<div style='height:3000px'></div><p id='center' style='text-align:center'>centered words in a paragraph</p><p id='wide'>ascii then 中文 then more words</p><p id='link'>a <b id='b'>bold</b> word</p>", 800.0, 720.0);
        let fresh = qfresh(&doc);
        let p = qnode(&doc, "#link");
        assert!(qevicted(&engine, p));
        for sel in ["#center", "#wide", "#link"] { assert_eq!(qrect(&doc, &engine, sel), qrect(&doc, &fresh, sel), "{sel}"); }
        qshape(&doc, &mut engine, &mut text, qnode(&doc, "#b"));
        assert_eq!(qrect(&doc, &engine, "#b"), qrect(&doc, &fresh, "#b"), "#b");
    }
    #[test] fn evicted_space_all_matches_layout_without_eviction() {
        let (doc, _text, engine) = evicted_page("<div style='height:3000px'></div><p id='p' style='width:120px;text-spacing-trim:space-all'>，，，，，，，，，，，，，，，，，，，，</p>", 800.0, 720.0);
        let p = qnode(&doc, "#p");
        assert!(qevicted(&engine, p));
        let mut fresh = crate::LayoutEngine::new();
        fresh.set_inline_eviction_enabled(false);
        let _ = fresh.layout_document(&doc, &mut TextContext::new());
        assert_eq!(qrect(&doc, &engine, "#p"), qrect(&doc, &fresh, "#p"));
    }
    #[test] fn closed_dialog_in_dom_direct_inline_does_not_recurse() {
        let (doc, _t, engine) = evicted_page("<style>.box{width:100px;height:100px}.hidden{content-visibility:hidden}</style><div id='c' class='box hidden'>content<dialog id='d'>dialog<div id='inner'></div></dialog></div>text", 800.0, 600.0);
        assert!(qrect(&doc, &engine, "#c").width >= 100.0);
        let (doc2, _t2, engine2) = evicted_page("<body>\n  <dialog id='target'></dialog>\n</body>", 800.0, 600.0);
        let _ = qrect(&doc2, &engine2, "body");
        let (doc3, _t3, engine3) = evicted_page("<dialog id='open' open>shown</dialog>", 800.0, 600.0);
        assert!(qrect(&doc3, &engine3, "#open").height > 0.0);
    }
    #[test] fn evicted_mixed_inlines_match_full_layout() {
        let mut body = String::from("<div style='height:3000px'></div>");
        for i in 0..8 {
            body.push_str(&format!("<p id='p{i}' style='width:150px'>plain <a id='a{i}' href='#'>link text wraps over lines</a> <b id='b{i}'><i id='i{i}'>nest</i></b><span id='e{i}'></span><br>tail</p>"));
            body.push_str(&format!("<p id='q{i}' style='width:150px'>code <code id='c{i}' style='padding:2px;background:#eee'>x = y()</code> wraps over more lines here</p>"));
        }
        body.push_str("<p id='pi' style='width:150px'>img <a id='wi' href='#'><img id='m' width='20' height='40'> link</a> tail</p>");
        let (doc, mut text, mut engine) = evicted_page(&body, 800.0, 720.0);
        let fresh = qfresh(&doc);
        let mut sels: Vec<String> = Vec::new();
        let mut paras: Vec<String> = Vec::new();
        for i in 0..8 {
            for prefix in ["p", "a", "b", "i", "e", "q", "c"] { sels.push(format!("#{prefix}{i}")); }
            paras.push(format!("#p{i}")); paras.push(format!("#q{i}"));
        }
        for sel in ["#pi", "#wi", "#m"] { sels.push(sel.to_string()); }
        paras.push("#pi".to_string());
        for sel in &paras {
            let node = qnode(&doc, sel);
            let (a, b) = (engine.fragments().fragments_for_node(node)[0], fresh.fragments().fragments_for_node(node)[0]);
            let (fa, fb) = (engine.fragments().get(a).expect("frag"), fresh.fragments().get(b).expect("fresh frag"));
            assert_eq!(fa.border_rect.height, fb.border_rect.height, "{sel} height");
            assert_eq!(fa.first_baseline(), fb.first_baseline(), "{sel} first baseline");
            assert_eq!(fa.last_baseline(), fb.last_baseline(), "{sel} last baseline");
            assert_eq!(engine.scroll_metrics(node), fresh.scroll_metrics(node), "{sel} scroll");
        }
        for sel in &sels {
            qshape(&doc, &mut engine, &mut text, qnode(&doc, sel));
            assert_eq!(qrect(&doc, &engine, sel), qrect(&doc, &fresh, sel), "{sel}");
        }
    }
    #[test] fn evicted_plain_links_skip_line_rendering() {
        let mut body = String::from("<div style='height:3000px'></div>");
        for i in 0..8 {
            body.push_str(&format!("<p id='p{i}' style='width:150px'><a id='a{i}' href='#'>plain link text that wraps over lines</a> <em>em</em></p>"));
        }
        let mut doc = wave_dom::Document::from_html(&format!("<!doctype html><html><head><style>body,p{{margin:0}}</style></head><body>{body}</body></html>"));
        doc.set_viewport(wave_dom::Viewport { width: 800.0, height: 720.0, hidpi_scale: 1.0 });
        doc.resolve_styles();
        let (mut text, mut engine) = (TextContext::new(), crate::LayoutEngine::new());
        engine.set_inline_eviction_enabled(true);
        RENDER_LINE_CALLS.with(|count| count.set(0));
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        assert!(qevicted(&engine, qnode(&doc, "#p7")));
        assert_eq!(RENDER_LINE_CALLS.with(|count| count.get()), 0);
    }
    fn snap(f: impl Fn() -> String) -> String {
        let run = |on| { SHORT_PATHS.with(|v| v.set(on)); let out = f(); SHORT_PATHS.with(|v| v.set(true)); out };
        let (on, off) = (run(true), run(false));
        assert_eq!(on, off);
        on
    }
    fn doc_snapshot(html: &str) -> String {
        snap(|| {
            let mut doc = wave_dom::Document::from_html(html);
            doc.resolve_styles();
            let mut engine = crate::LayoutEngine::new();
            engine.layout_document(&doc, &mut TextContext::new());
            let mut out = String::new();
            for node in doc.query_selector_all(doc.root(), "*").expect("all") {
                out.push_str(&format!("{:?}\n", engine.bounding_client_rect(node)));
                for &id in engine.fragments().fragments_for_node(node) {
                    let Some(fragment) = engine.fragments().get(id) else { continue };
                    out.push_str(&format!("{:?}\n", fragment.border_rect));
                    for line in engine.fragments().lines_for(fragment) { out.push_str(&format!("{:?} {:?}\n", line, engine.fragments().line_items(line))); }
                }
            }
            format!("{out}{:?}\n", engine.fragments().glyphs())
        })
    }
    #[test] fn single_line_fast_path_matches_general_path() {
        let (mut doc, mut engine) = (wave_dom::Document::from_html("<!doctype html><div style='font-size:10px;line-height:12px'><span id='s'>hello</span></div>"), crate::LayoutEngine::new());
        doc.resolve_styles();
        engine.layout_document(&doc, &mut TextContext::new());
        let width = engine.bounding_client_rect(query(&doc, "#s")).expect("span").width;
        doc_snapshot(&format!("<!doctype html><div id='r' style='width:{width:?}px;font-size:10px;line-height:12px'>hello</div>"));
        doc_snapshot(&format!("<!doctype html><div id='r' style='width:{:?}px;font-size:10px;line-height:12px'>hello</div>", width - 0.01));
        let style = "font-size:10px;line-height:12px";
        doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style};white-space:pre-wrap'>hello   </div>")); for ws in ["pre", "nowrap"] { doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style};white-space:{ws}'>one two</div>")); }
        doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style};text-indent:20px'>hello</div>")); doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style}'>small<span style='font-size:20px;line-height:24px'>BIG</span></div>"));
        doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style}'>a<span style='vertical-align:super'>x</span></div>")); doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style}'>a<span style='padding:0 5px'>bc</span>d</div>"));
        doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style}'>ab\u{00AD}cd</div>")); doc_snapshot(&format!("<!doctype html><div id='r' style='width:10px;{style}'>ab\u{00AD}cd</div>")); doc_snapshot(&format!("<!doctype html><div id='r' dir='rtl' style='width:200px;{style}'>שלום עולם</div>"));
        doc_snapshot(&format!("<!doctype html><div id='r' style='width:100px;{style}'><div style='float:left;width:60px;height:24px'></div>hi</div>")); doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style}'>hello<br>world</div>"));
    }
    #[test] fn short_paths_are_used_for_short_paragraphs() {
        FAST_PLAN_HITS.with(|c| c.set(0));
        BIDI_SKIP_HITS.with(|c| c.set(0));
        let mut body = String::new();
        for i in 0..8 { body.push_str(&format!("<p id='p{i}'><a href='#'>link</a> short text</p>")); }
        let _ = doc_snapshot(&format!("<!doctype html><body>{body}</body>"));
        assert!(FAST_PLAN_HITS.with(|c| c.get()) >= 8 && BIDI_SKIP_HITS.with(|c| c.get()) >= 8);
    }
}
#[cfg(test)] mod inline_ruby_tests;
}
pub(crate) use inner::PreparedInlines;
#[cfg(test)]
pub(crate) use inner::{render_line_calls, reset_render_line_calls};
pub(crate) use inner::{
    central_split, computed_unicode_bidi, control_baseline, control_text_size, has_native_look,
    leading_extents, node_language, resolve_style_font, rounded_metrics, run_font_box,
    style_font_box, style_font_metrics, style_metrics, text_field_box, text_field_metrics,
};
pub use inner::{layout_inline, measure_beside_floats, measure_inline, InlineScratch};
