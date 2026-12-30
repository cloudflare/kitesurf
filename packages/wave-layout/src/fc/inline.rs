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
mod alignment;
mod bidi;
mod collect;
mod controls;
mod emit;
mod first_line_layout;
mod fonts;
mod geometry;
mod layout;
mod line_break;
mod line_metrics;
mod measure;
mod render;
mod replay;
mod root_sizing;
mod ruby;
mod scratch;
mod shape;
use super::baseline::{Alignment, BaselineShift, BoxExtents, ParentMetrics};
use super::floats::LineFloat;
use std::cell::Cell;
use rustc_hash::FxHashMap;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{text_buf::InternedStr, NamespaceId};
use wave_text::bidi_segment::BidiRun;
use wave_text::fonts::FontId;
use wave_text::shape::{ShapedBuffer, ShapedGlyph, ShapedRun};
use crate::fc::ruby::BaseContent;
use crate::box_tree::{BoxKind, BoxNode, BoxTree, StyleId};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::LayoutCtx;
use crate::geometry::{LogicalEdges, LogicalSize, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, ClearSide, FloatSide, PositionKind, TextAlign, TextWrapStyle, VerticalAlign};
use crate::{BoxId, FragmentId};
use wave_text::font_choice::FontChoices;
pub(crate) use prepared::PreparedInlines;
use alignment::{hanging_space, line_align};
use collect::collect;
use emit::trailing_only_items;
use line_break::{after_end_edges, make_plans};
pub(super) use line_break::local_band;
use measure::Clusters;
use ruby::{apply_ruby_overhang, ruby_column_space, ruby_mark, ruby_overhang, see_tabs};
use shape::{is_collapsible_space, shape_items, FontDataMemo, FontMetricsMemo};
pub(crate) use bidi::computed_unicode_bidi;
pub(crate) use controls::{control_baseline, control_text_size, has_native_look, text_field_box, text_field_metrics};
pub(crate) use fonts::{resolve_style_font, rounded_metrics, run_font_box, style_font_box, style_font_metrics, style_metrics};
pub(crate) use geometry::central_split;
pub(crate) use shape::leading_extents;
#[cfg(test)]
pub(crate) use render::{render_line_calls, reset_render_line_calls};
pub use layout::layout_inline;
pub use measure::{measure_beside_floats, measure_inline};
pub use scratch::InlineScratch;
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
/// Advance and flags of a text item over `slice`, from the flags every item of its span shares.
#[inline(always)]
fn text_item_soa(text: &TextAtom, slice: &[Part], base: u8) -> (f32, u8) {
    let all_bidi = match slice {
        [part] => part.bidi_only,
        [] => false,
        many => many.iter().all(|part| part.bidi_only),
    };
    let mut flags = base | if all_bidi { ITEM_BIDI } else { 0 };
    if let [part] = slice {
        if !text.conditional_hyphen && part.tab.is_none() {
            return (part.run.advance, flags | ITEM_TEXT1);
        }
    }
    let direct = text.conditional_hyphen;
    let breaks = !direct && text.part_len == 0 && text.break_after && !text.mandatory;
    flags |= if direct { ITEM_DIRECT } else if breaks { ITEM_BREAK_CHANCE } else { 0 };
    (0.0, flags)
}
/// The cached advance and flags of one item for the width and line scans.
#[inline(always)]
fn item_soa(item: Item, parts: &[Part], atomics: &[Atomic], edges: &[Edge]) -> (f32, u8) {
    match item {
        Item::Text(text) => {
            let start = text.part_start as usize;
            let slice = parts.get(start..start.saturating_add(text.part_len as usize)).unwrap_or(&[]);
            let base = if text.visible { ITEM_VISIBLE } else { 0 };
            text_item_soa(&text, slice, base)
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
#[inline]
fn push_item_soa(items: &mut Vec<Item>, advances: &mut Vec<f32>, flags: &mut Vec<u8>, item: Item, parts: &[Part], atomics: &[Atomic], edges: &[Edge]) {
    let (advance, flag) = item_soa(item, parts, atomics, edges);
    items.push(item);
    advances.push(advance);
    flags.push(flag);
}
/// Push text items for `start..end` parts, splitting past `u16::MAX` so no part is lost.
fn push_text_split(items: &mut Vec<Item>, advances: &mut Vec<f32>, flags: &mut Vec<u8>, parts: &[Part], template: TextAtom, start: u32, end: u32) {
    let total = (end as usize).saturating_sub(start as usize);
    let chunks = total.div_ceil(u16::MAX as usize).max(1);
    if chunks > 1 {
        items.reserve(chunks);
        advances.reserve(chunks);
        flags.reserve(chunks);
    }
    let base = if template.visible { ITEM_VISIBLE } else { 0 };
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
        let slice = parts.get(at..at.saturating_add(take)).unwrap_or(&[]);
        let (advance, flag) = text_item_soa(&atom, slice, base);
        items.push(Item::Text(atom));
        advances.push(advance);
        flags.push(flag);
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








pub(crate) fn node_language(
    doc: Option<&wave_dom::Document>,
    node_id: Option<NodeId>,
) -> Option<&str> {
    let mut cache = LanguageCache::default();
    cache.scattered = Some(true);
    find_language(doc, node_id, &markup5ever::LocalName::from("lang"), &mut cache)
}
/// A trimmed `lang` value: the interned text and the byte range kept for it.
type LangAnswer = (InternedStr, usize, usize);
/// Answers of the `lang` walk, by the element the walk starts from. The scratch owns one for
/// a whole layout pass; the document is immutable during it, and the next pass starts a new one.
#[derive(Default)]
struct LanguageCache {
    /// `None` until the pass checks whether any element but the root has a language;
    /// `Some(false)` means only the root element can carry one.
    scattered: Option<bool>,
    root: Option<NodeId>,
    root_answer: Option<LangAnswer>,
    answers: FxHashMap<NodeId, Option<LangAnswer>>,
    trimmed: FxHashMap<InternedStr, Option<(usize, usize)>>,
    /// Whether every element is in the root element's flat subtree, so every answer is the root's.
    all_below: bool,
}
impl LanguageCache {
    fn trimmed_answer(&mut self, doc: &wave_dom::Document, value: InternedStr) -> Option<LangAnswer> {
        let range = *self.trimmed.entry(value).or_insert_with(|| {
            let text = doc.strings().get(value);
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| (text.len() - text.trim_start().len(), trimmed.len()))
        });
        range.map(|(start, len)| (value, start, len))
    }
}
fn answer_str<'a>(doc: &'a wave_dom::Document, answer: Option<LangAnswer>) -> Option<&'a str> {
    let (value, start, len) = answer?;
    Some(&doc.strings().get(value)[start..start + len])
}
/// The interned no-namespace `lang` value of `node`, as `Document::attr` reads it.
fn lang_interned(doc: &wave_dom::Document, node: NodeId, lang: &markup5ever::LocalName) -> Option<InternedStr> {
    let pool = doc.attr_pool();
    pool.attrs(doc.element(node)?)
        .iter()
        .find(|attr| attr.name.ns() == NamespaceId::None && pool.names.name(attr.name) == lang)
        .map(|attr| attr.value)
}
/// Whether `node` is in `root`'s flat subtree.
fn is_below_root(doc: &wave_dom::Document, mut node: NodeId, root: NodeId) -> bool {
    while node != root {
        let Some(parent) = flat_parent(doc, node) else { return false };
        node = parent;
    }
    true
}
/// Find whether any element but the root element has `lang` or `xml:lang`, once per pass.
fn scan_language(doc: &wave_dom::Document, lang: &markup5ever::LocalName, cache: &mut LanguageCache) {
    let root = doc.children(doc.root()).into_iter().find(|&id| doc.element(id).is_some());
    let pool = doc.attr_pool();
    let mut total = 0usize;
    let mut scattered = root.is_none();
    for (id, links) in doc.iter_nodes() {
        if links.kind != wave_dom::NodeKind::Element || Some(id) == root {
            continue;
        }
        total += 1;
        if doc.element(id).is_some_and(|el| {
            pool.attrs(el).iter().any(|attr| {
                matches!(attr.name.ns(), NamespaceId::None | NamespaceId::Xml)
                    && pool.names.name(attr.name) == lang
            })
        }) {
            scattered = true;
            break;
        }
    }
    let answer = root
        .filter(|_| !scattered)
        .and_then(|id| lang_interned(doc, id, lang))
        .and_then(|v| cache.trimmed_answer(doc, v));
    cache.scattered = Some(scattered);
    cache.root = root;
    cache.root_answer = answer;
    cache.all_below = answer.is_some() && root.is_some_and(|id| all_below_root(doc, id, total));
}
/// Whether every element other than `root` is reachable in `root`'s flat subtree.
fn all_below_root(doc: &wave_dom::Document, root: NodeId, total: usize) -> bool {
    let mut stack = vec![root];
    let mut reached = 0usize;
    while let Some(node) = stack.pop() {
        if node != root && doc.element(node).is_some() {
            reached += 1;
        }
        wave_dom::flat_tree::for_each_flat_child(doc, node, |child| stack.push(child));
    }
    reached == total
}
/// The language of `node_id`. Every element the walk passes through gets the same answer.
fn find_language<'a>(
    doc: Option<&'a wave_dom::Document>,
    node_id: Option<NodeId>,
    lang: &markup5ever::LocalName,
    cache: &mut LanguageCache,
) -> Option<&'a str> {
    let (Some(doc), Some(node)) = (doc, node_id) else { return None };
    let start = if doc.element(node).is_some() { node } else { flat_parent(doc, node)? };
    if doc.element(start).is_none() { return None; }
    if cache.scattered.is_none() {
        scan_language(doc, lang, cache);
    }
    if cache.scattered == Some(false) {
        let (Some(root), answer) = (cache.root, cache.root_answer) else { return None };
        if answer.is_none() { return None; }
        if start == root || cache.all_below {
            return answer_str(doc, answer);
        }
        let entry = *cache.answers.entry(start).or_insert(is_below_root(doc, start, root).then_some(answer).flatten());
        return answer_str(doc, entry);
    }
    if let Some(&cached) = cache.answers.get(&start) {
        return answer_str(doc, cached);
    }
    let mut node = start;
    let answer = loop {
        if let Some(&known) = cache.answers.get(&node) {
            break known;
        }
        if let Some(value) = lang_interned(doc, node, lang) {
            break cache.trimmed_answer(doc, value);
        }
        match flat_parent(doc, node) {
            Some(parent) => node = parent,
            None => break None,
        }
    };
    cache.answers.insert(start, answer);
    answer_str(doc, answer)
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
mod tests;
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
