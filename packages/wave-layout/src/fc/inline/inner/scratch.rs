// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reusable inline scratch buffers and their reset logic.

use crate::{BoxId, FragmentId};
use crate::box_tree::{BoxTree, StyleId};
use crate::context::OofStaticPosition;
use crate::fragment::{LineBox, LineItem};
use crate::geometry::IntrinsicSizes;
use crate::style_extract::BoxStyle;
use rustc_hash::FxHashMap;
use super::{
    ActiveSpan, Atomic, DomVisit, Edge, item_soa, Item, LanguageCache, NodeId, Part, Plan,
    push_item_soa, Raw, RelativeOwner, RubyMark, TextPiece, Visit, VisualItem,
};
use super::line_break::clone_edge_widths_into;
use super::justify;
use super::measure::Clusters;
use super::prepared::SizeUse;
use super::super::baseline::Alignment;
use super::super::first_line::FirstLineRun;
use super::super::floats::LineFloat;
use wave_text::bidi_segment::{BidiRun, BreakOpportunity};
use wave_text::shape::{ShapedBuffer, ShapedGlyph};

#[cold]
#[inline(never)]
pub(super) fn new_inline_scratch() -> Box<InlineScratch> {
    Box::new(InlineScratch::default())
}
/// Capacity in bytes above which a scratch buffer grown for a large paragraph is released.
const TRIM_BYTES: usize = 32 << 10;
/// Reusable scratch buffers shared across inline formatting contexts in one layout pass.
#[derive(Default)]
pub struct InlineScratch {
    pub(in crate::fc::inline) collapsed_buf: String,
    pub(super) text_pieces: Vec<TextPiece>,
    /// Start in `collapsed_buf` and offset in its node of each text that does not begin its node,
    /// ascending. Runs must count from the start of the node, or no DOM offset finds them.
    pub(super) source_offsets: Vec<(u32, u32)>,
    /// Start in `collapsed_buf` and box of each generated text, ascending. A side table
    /// because DOM text far outnumbers it and need not carry a box in every `Part`.
    pub(in crate::fc::inline) generated_texts: Vec<(u32, BoxId)>,
    pub(in crate::fc::inline) raw: Vec<Raw>,
    /// The ruby columns of the pass, by ascending start.
    pub(super) rubies: Vec<RubyMark>,
    pub(super) visit_stack: Vec<Visit>,
    pub(super) dom_stack: Vec<DomVisit>,
    pub(super) dom_child_buf: Vec<NodeId>,
    pub(super) child_buf: Vec<BoxId>,
    pub(in crate::fc::inline) items: Vec<Item>,
    /// The atomic boxes of the pass, by the index in `Item::Atomic`.
    pub(in crate::fc::inline) atomics_pool: Vec<Atomic>,
    /// The inline box edges of the pass, by the index in `Item::Edge`.
    pub(super) edges_pool: Vec<Edge>,
    /// Advance and flags of each item, parallel to `items` for the hot scans.
    pub(super) item_advances: Vec<f32>,
    pub(super) item_flags: Vec<u8>,
    /// Language answers of the pass, keyed by the element the walk starts from. The document
    /// cannot change during a pass, and the scratch is dropped when the pass ends.
    pub(super) language_cache: LanguageCache,
    /// Clone edge widths open at each gap between items, empty when no edge clones.
    pub(super) clone_start: Vec<f32>,
    pub(super) clone_end: Vec<f32>,
    /// Nearest raw item before and after each index that takes part in breaking.
    pub(super) next_break_text: Vec<u32>,
    pub(super) prev_break_text: Vec<u32>,
    /// Reused probe buffers for the boundary break test.
    pub(super) probe: String,
    pub(super) probe_breaks: Vec<BreakOpportunity>,
    /// Whether the pass has any non-zero bidi level or any inline box edge.
    pub(super) has_bidi: bool,
    pub(super) has_inline_edges: bool,
    pub(super) has_stand_in_edge: bool,
    pub(super) has_clone: bool,
    pub(super) floats: Vec<LineFloat>,
    pub(super) float_atoms: Vec<Atomic>,
    pub(super) float_sizes: Vec<IntrinsicSizes>,
    pub(in crate::fc::inline) parts_pool: Vec<Part>,
    pub(super) shaped: ShapedBuffer,
    pub(super) bidi: Vec<BidiRun>,
    pub(super) para_bidi: Vec<BidiRun>,
    pub(super) bidi_tmp: Vec<BidiRun>,
    pub(super) para_base: Vec<(u32, bool)>,
    pub(super) bidi_open: Vec<&'static str>,
    pub(super) breaks: Vec<BreakOpportunity>,
    pub(super) plans: Vec<Plan>,
    pub(super) lines: Vec<LineBox>,
    pub(super) children: Vec<FragmentId>,
    pub(super) oofs: Vec<(BoxId, OofStaticPosition, bool, Option<NodeId>)>,
    pub(super) open_edges: Vec<f32>,
    pub(super) oof_levels: Vec<u8>,
    pub(super) oof_widths: Vec<f32>,
    pub(super) oof_phys: Vec<Option<f32>>,
    pub(super) oof_before: Vec<Option<u8>>,
    pub(super) visuals: Vec<VisualItem>,
    /// Where the justified line at hand grows.
    pub(super) gaps: Vec<justify::Gap>,
    pub(super) levels: Vec<u8>,
    pub(super) order: Vec<usize>,
    pub(super) line_items: Vec<LineItem>,
    pub(super) glyph_tmp: Vec<ShapedGlyph>,
    pub(super) line_ranges: Vec<(usize, usize)>,
    pub(super) edge_ranges: Vec<(usize, usize)>,
    pub(super) item_extents: Vec<(f32, f32)>,
    pub(super) seen_nodes: Vec<NodeId>,
    pub(super) wide_spans: Vec<NodeId>,
    pub(super) active_spans: Vec<ActiveSpan>,
    pub(super) span_stack: Vec<ActiveSpan>,
    pub(super) edge_stack: Vec<usize>,
    pub(super) edge_pairs: Vec<(usize, usize)>,
    pub(super) relative_owners: FxHashMap<NodeId, RelativeOwner>,
    pub(super) relative_line_owners: Vec<NodeId>,
    pub(in crate::fc::inline) dom_styles: Vec<BoxStyle>,
    pub(super) dom_styles_by_computed: FxHashMap<usize, StyleId>,
    pub(super) dom_text_styles: Vec<(StyleId, StyleId)>,
    pub(super) central_baseline: bool,
    pub(super) alignment: Alignment,
    pub(super) size_use: SizeUse,
    /// Words that `overflow-wrap: anywhere` may break inside, by item index, ascending.
    pub(super) breakable: Vec<(u32, Clusters)>,
    pub(in crate::fc::inline) first_line: Option<FirstLineRun>,
    pub(in crate::fc::inline) first_line_break_inserted: bool,
    pub(in crate::fc::inline) first_line_styles: FxHashMap<NodeId, StyleId>,
    pub(in crate::fc::inline) first_line_computed:
        FxHashMap<NodeId, style::servo_arc::Arc<style::properties::ComputedValues>>,
}
impl InlineScratch {
    /// Release room that only a very large paragraph needed, so buffers grown for different
    /// paragraphs do not all stay alive until the pass ends.
    pub(super) fn trim_large(&mut self) {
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
    pub(super) fn push_atomic(&mut self, atom: Atomic) -> u32 {
        let index = u32::try_from(self.atomics_pool.len()).unwrap_or(u32::MAX);
        self.atomics_pool.push(atom);
        index
    }

    /// Store an inline edge and return its index in `Item::Edge`.
    pub(super) fn push_edge(&mut self, edge: Edge) -> u32 {
        let index = u32::try_from(self.edges_pool.len()).unwrap_or(u32::MAX);
        self.edges_pool.push(edge);
        index
    }

    pub(super) fn push_item(&mut self, item: Item) {
        push_item_soa(
            &mut self.items,
            &mut self.item_advances,
            &mut self.item_flags,
            item,
            &self.parts_pool,
            &self.atomics_pool,
            &self.edges_pool,
        );
    }

    /// Refresh the cached advance and flags of one item after it changed.
    pub(super) fn refresh_item(&mut self, index: usize) {
        if index >= self.item_advances.len() || index >= self.item_flags.len() {
            self.sync_item_soa();
            return;
        }
        let Some(&item) = self.items.get(index) else {
            return;
        };
        let (advance, flags) =
            item_soa(item, &self.parts_pool, &self.atomics_pool, &self.edges_pool);
        self.item_advances[index] = advance;
        self.item_flags[index] = flags;
    }

    /// Rebuild the clone edge widths from the items and their edges.
    pub(super) fn refresh_clone_widths(&mut self) {
        let Self {
            items,
            edges_pool,
            clone_start,
            clone_end,
            ..
        } = self;
        clone_edge_widths_into(items, edges_pool, clone_start, clone_end);
    }

    /// Refresh the per-pass bidi and inline-edge flags.
    #[inline]
    pub(super) fn refresh_pass_flags(&mut self, base_rtl: bool) {
        self.has_bidi = base_rtl
            || self.parts_pool.iter().any(|part| part.level != 0)
            || self.edges_pool.iter().any(|edge| edge.level != 0)
            || self.atomics_pool.iter().any(|atom| atom.level != 0);
        self.has_inline_edges = self.edges_pool.iter().any(|edge| edge.node_id.is_some());
        self.has_stand_in_edge = self
            .edges_pool
            .iter()
            .any(|edge| edge.node_id.is_some() && edge.stand_in);
        self.has_clone = self.edges_pool.iter().any(|edge| edge.clone);
    }

    /// Rebuild the item SoA from the items and their pools.
    pub(super) fn sync_item_soa(&mut self) {
        self.item_advances.clear();
        self.item_flags.clear();
        self.item_advances.reserve(self.items.len());
        self.item_flags.reserve(self.items.len());
        for index in 0..self.items.len() {
            let item = self.items[index];
            let (advance, flags) =
                item_soa(item, &self.parts_pool, &self.atomics_pool, &self.edges_pool);
            self.item_advances.push(advance);
            self.item_flags.push(flags);
        }
    }

    pub(super) fn clear_for_pass(&mut self) {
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
    pub(super) fn text_piece(&self, node: Option<NodeId>, start: u32) -> Option<&TextPiece> {
        let end = self
            .text_pieces
            .partition_point(|piece| piece.start <= start);
        self.text_pieces[..end]
            .iter()
            .rev()
            .take_while(|piece| piece.start == start)
            .find(|piece| Some(piece.node) == node)
    }
    pub(super) fn source_offset(&self, start: u32) -> u32 {
        let index = self
            .source_offsets
            .binary_search_by_key(&start, |&(start, _)| start);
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
    pub(in crate::fc::inline) fn cut_source_offset(&mut self, start: u32, cut: u32) {
        let offset = self
            .source_offset(start)
            .saturating_add(cut.saturating_sub(start));
        self.add_source_offset(cut, offset);
    }
    pub(super) fn generated_text_box(&self, part: &Part) -> Option<BoxId> {
        if part.node_id.is_some() {
            return self.text_piece(part.node_id, part.text_base)?.letter_box;
        }
        let index = self
            .generated_texts
            .binary_search_by_key(&part.text_base, |&(start, _)| start)
            .ok()?;
        Some(self.generated_texts[index].1)
    }
    pub(in crate::fc::inline) fn push_dom_style(
        &mut self,
        boxes: &BoxTree,
        style: BoxStyle,
    ) -> StyleId {
        let index = boxes.style_count() + self.dom_styles.len();
        self.dom_styles.push(style);
        StyleId(u32::try_from(index).unwrap_or(u32::MAX))
    }
}
