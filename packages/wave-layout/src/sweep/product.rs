// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The product bridge: lay a page out with the sweep and write its fragments in record order.

use std::sync::Arc;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use style::selector_parser::PseudoElement;
use wave_dom::element::ElementData;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Damage, Document, NodeId, NodeKind};
use wave_text::TextContext;

use super::dirty::{self, Marks};
use super::flat;
use super::generated::{HAS_AFTER, HAS_BEFORE};
use super::island::{
    live_key, preorder, BoxIdentity, ColumnIslands, Islands, KeepBand, NodeBoxes, OldLayout,
};
use super::kept::Kept;
use super::probe::{marked_below, NodeLookup};
use super::record::{
    BlockCold, BlockRecord, ParagraphOverflow, ParagraphRecord, NO_RECORD, RECORD_AFTER,
    RECORD_ANONYMOUS, RECORD_ATOMIC, RECORD_BEFORE, RECORD_ISLAND, RECORD_POSITIONED,
};
use super::styles::{
    is_special, Role, Styles, StylesCache, STYLE_BFC, STYLE_BIDI, STYLE_FIRST, STYLE_MARKER,
    STYLE_PLACES_ITEMS, STYLE_SCROLLS,
};
use super::update::{self, Outcome};
use super::walk::{Records, State, Sweep};
use super::width_store::WidthStore;
use super::Since;
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::block::{finished_block_init, resolve_edges, solve_auto_margins, ResolvedEdges};
use crate::fc::inline::{LineFinder, WordWidths};
use crate::fc::LayoutCtx;
use crate::fragment::{Fragment, FragmentInit, FragmentPayload, FragmentTree};
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::restyle::LayoutInputs;
use crate::round_grid::{self, LAYOUT_UNIT};
use crate::sort::sort_keyed;
use crate::style_extract::{extract_box_style, BoxStyle, DisplayMode, OverflowMode, PositionKind};
use crate::{BoxId, FragmentId, LayoutEngine};

/// Whether the sweep skips writing fragments, for readers that answer from the records.
const SKIP_FRAGMENT_BRIDGE: bool = false;

/// Fragments a pass reserves up front. The rare records are deduped to a handful per pass and
/// the per-node maps start small, so one slot per block reserved 528 KB that no pass wrote.
const RESERVE_FRAGMENTS: usize = 256;

/// Largest scratch buffer kept between layouts; larger ones are released after a pass.
const SCRATCH_KEEP: usize = 4096;

/// Buffers that `write_fragments` fills on each pass and keeps to avoid reallocating them.
#[derive(Debug, Default)]
struct FragScratch {
    splits: FxHashMap<NodeId, BoxId>,
    box_of: Vec<Option<BoxId>>,
    skip_duplicate: Vec<bool>,
    /// Owner record id plus one for each used box, or zero for a free box.
    used: Vec<u32>,
    para_start: Vec<u32>,
    para_list: Vec<u32>,
    cursor: Vec<u32>,
    atomic_records: Vec<u32>,
    frag_of: Vec<Option<FragmentId>>,
    content_widths: Vec<f32>,
    range_frags: Vec<Option<FragmentId>>,
    range_origins: Vec<(f32, f32)>,
    parents: Vec<FragmentId>,
    has_child: Vec<bool>,
}

impl FragScratch {
    /// Release the buffers that a large page grew, keeping small ones for the next pass.
    fn trim(&mut self) {
        if self.splits.capacity() > SCRATCH_KEEP {
            self.splits.clear();
            self.splits.shrink_to_fit();
        }
        trim_vec(&mut self.box_of);
        trim_vec(&mut self.skip_duplicate);
        trim_vec(&mut self.used);
        trim_vec(&mut self.para_start);
        trim_vec(&mut self.para_list);
        trim_vec(&mut self.cursor);
        trim_vec(&mut self.atomic_records);
        trim_vec(&mut self.frag_of);
        trim_vec(&mut self.content_widths);
        trim_vec(&mut self.range_frags);
        trim_vec(&mut self.range_origins);
        trim_vec(&mut self.parents);
        trim_vec(&mut self.has_child);
    }
}

fn trim_vec<T>(slots: &mut Vec<T>) {
    if slots.capacity() > SCRATCH_KEEP {
        slots.clear();
        slots.shrink_to_fit();
    }
}

/// Clear `slots` and fill it with `len` copies of `value`, keeping its capacity.
fn reset<T: Clone>(slots: &mut Vec<T>, len: usize, value: T) {
    slots.clear();
    if slots.capacity() < len {
        // Exact on the first fill and doubled after, so a pass keeps no spare slots.
        let want = if slots.capacity() == 0 {
            len
        } else {
            slots.capacity().saturating_mul(2).max(len)
        };
        slots.reserve_exact(want);
    }
    slots.resize(len, value);
}

/// What the sweep keeps of the page it laid out. `None` in the engine means the old layout.
#[derive(Debug)]
pub(crate) struct RecordLayout {
    pub(super) records: Records,
    pub(super) widths: Box<WordWidths>,
    pub(super) width_store: WidthStore,
    pub(super) lines: Box<Kept>,
    pub(super) inputs: LayoutInputs,
    pub(super) generation: u32,
    /// Node to first box of the last layout, refilled in place on the next one.
    box_ids: NodeBoxes,
    /// The box tree `box_ids` was filled from, kept while the tree is untouched.
    box_identity: Option<BoxIdentity>,
    /// The style table of the last layout, kept while the document style epoch stays the same.
    styles: Option<Box<StylesCache>>,
    /// Whether the document was in print media at the last layout.
    print_media: bool,
    /// Whether the box tree holds only the leaves that the old engine lays out.
    leaf_boxes: bool,
    /// Compact fragments of column islands from the last layout.
    column_islands: ColumnIslands,
    /// The dirty mark buffer, reused between layouts so only touched records clear.
    marks: Marks,
    scratch: Box<FragScratch>,
}

impl RecordLayout {
    /// Whether the box tree of this layout holds only the leaves the old engine lays out.
    pub(crate) fn has_leaf_boxes(&self) -> bool {
        self.leaf_boxes
    }
}

impl LayoutEngine {
    /// Turn the sweep on or off for the pages after this call. It is off by default.
    pub fn set_record_layout(&mut self, enabled: bool) {
        self.record_layout = enabled;
        if !enabled {
            self.records = None;
        }
    }

    /// Lay the page out with the sweep and write its fragments. `Err` runs the old layout.
    #[inline(never)]
    pub(crate) fn layout_with_records(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        inputs: LayoutInputs,
        viewport: PhysicalSize,
    ) -> Result<(), String> {
        let generation = text.fonts.generation();
        let mut old = self.records.take();
        let can_keep = old
            .as_ref()
            .is_some_and(|layout| layout.inputs == inputs && layout.generation == generation);
        let identity = BoxIdentity::of(&self.boxes, doc, generation);
        // A clean document with the same style epoch, fonts and quirks keeps its box tree, and
        // only a replaced text or changed control metadata can touch the node to box map.
        let keep_box_ids = old.as_ref().is_some_and(|layout| {
            layout.box_identity == Some(identity)
                && is_clean(doc)
                && doc.replaced_texts().next().is_none()
                && !crate::box_builder::form_control_metadata_changed(
                    &self.boxes,
                    doc,
                    Some(&text.fonts),
                )
        });
        let mut styles = take_styles(doc, &mut old);
        let mut layout = prepare_layout(old, can_keep, inputs, generation, doc);
        self.prepare_boxes(
            doc,
            text,
            &mut *styles,
            &mut *layout,
            keep_box_ids,
            generation,
        );
        let mut missing: Vec<Option<Arc<BoxStyle>>> = Vec::new();
        layout_phase(
            doc,
            text,
            styles,
            &self.boxes,
            &mut *layout,
            can_keep,
            generation,
            &mut missing,
        )?;
        if SKIP_FRAGMENT_BRIDGE {
            skip_bridge(self, doc, viewport, &mut *layout);
            self.records = Some(layout);
            return Ok(());
        }
        self.write_layout(doc, text, viewport, &mut *layout, &missing)?;
        self.records = Some(layout);
        Ok(())
    }

    #[inline(never)]
    fn prepare_boxes(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        styles: &mut Styles<'_>,
        layout: &mut RecordLayout,
        keep_box_ids: bool,
        generation: u32,
    ) {
        if self.boxes.root().is_none() {
            // The sweep owns the block tree and needs boxes only for the leaves it hands out.
            // A flipped auto set needs new leaf boxes so their styles skip the new contents.
            if !keep_box_ids || !layout.leaf_boxes || layout.box_ids.is_empty() || self.auto_pending
            {
                self.boxes = BoxTree::new();
                self.boxes.set_auto_skipped(self.auto_skipped.clone());
                self.boxes.set_auto_sizes(self.auto_sizes.clone());
                layout.box_ids.clear();
                build_leaf_boxes(doc, text, styles, &mut self.boxes, &mut layout.box_ids);
                self.auto_skipped_applied = self.auto_skipped.clone();
                self.auto_pending = false;
            }
            layout.leaf_boxes = true;
        } else {
            if !keep_box_ids {
                layout.box_ids.refill(&self.boxes);
            }
            layout.leaf_boxes = false;
        }
        layout.box_identity = Some(BoxIdentity::of(&self.boxes, doc, generation));
    }

    #[inline(never)]
    fn write_layout(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        viewport: PhysicalSize,
        layout: &mut RecordLayout,
        missing: &[Option<Arc<BoxStyle>>],
    ) -> Result<(), String> {
        let keep = KeepBand::new(
            self.inline_eviction_disabled,
            doc.is_print_media(),
            viewport.height,
            self.inline_keep_extent,
        );
        let scratch = &mut *layout.scratch;
        let root = self.write_fragments(
            doc,
            text,
            &layout.records,
            viewport,
            scratch,
            &mut layout.column_islands,
            missing,
            keep,
        )?;
        layout.scratch.trim();
        layout.print_media = doc.is_print_media();
        self.finish_tree(doc, viewport, root);
        self.fragments.shrink_to_fit();
        Ok(())
    }

    #[inline(never)]
    fn finish_tree(&mut self, doc: &Document, viewport: PhysicalSize, root: FragmentId) {
        self.fragments.set_root(root);
        self.fragments.set_viewport(viewport);
        self.first_line_sources =
            crate::fc::inline::first_line::collect_first_line_sources(doc, &self.boxes);
        round_grid::round_tree(
            &mut self.fragments,
            &self.boxes,
            self.round_grid.unwrap_or(LAYOUT_UNIT),
            &mut self.round_backup,
        );
        self.record_fallback = None;
    }

    /// The last layout's engine, reason, block count and leaf counts as JSON.
    pub fn layout_report(&self) -> String {
        let (used, reason) = match &self.records {
            Some(_) => ("records", ""),
            None => ("old", self.record_fallback.as_deref().unwrap_or_default()),
        };
        let (blocks, leaves) = match &self.records {
            Some(layout) => (
                layout.records.blocks.live().count(),
                json_map(&layout.records.stats.leaves),
            ),
            None => (0, String::from("{}")),
        };
        let mut out = String::from("{\"used\":\"");
        out.push_str(used);
        out.push_str("\",\"reason\":\"");
        escape(reason, &mut out);
        out.push_str("\",\"blocks\":");
        push_number(&mut out, blocks);
        out.push_str(",\"leaves\":");
        out.push_str(&leaves);
        out.push('}');
        out
    }

    #[inline(never)]
    fn write_fragments(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        records: &Records,
        viewport: PhysicalSize,
        scratch: &mut FragScratch,
        column_islands: &mut ColumnIslands,
        missing: &[Option<Arc<BoxStyle>>],
        keep: KeepBand,
    ) -> Result<FragmentId, String> {
        self.fragments
            .reserve_fragments((records.blocks.len() as usize).min(RESERVE_FRAGMENTS));
        column_islands.begin_pass();
        let boxes = &self.boxes;
        let mut skip_until = 0u32;
        let mut root = None;
        {
            let mut ctx =
                LayoutCtx::new(Some(doc), boxes, text, &mut self.fragments, &mut self.cache);
            ctx.cache_enabled = false;
            ctx.suppress_cache = true;
            for (id, block) in records.blocks.live() {
                let Some(cold) = records.blocks.cold(id) else {
                    continue;
                };
                if id < skip_until {
                    continue;
                }
                if scratch
                    .skip_duplicate
                    .get(id as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    skip_until = block.end.max(id + 1);
                    continue;
                }
                let parent = if block.parent == NO_RECORD {
                    None
                } else {
                    scratch
                        .frag_of
                        .get(block.parent as usize)
                        .copied()
                        .flatten()
                };
                if block.flags & (RECORD_ISLAND | RECORD_ATOMIC | RECORD_POSITIONED) != 0 {
                    match write_island_fragment(
                        &mut ctx,
                        boxes,
                        doc,
                        records,
                        scratch,
                        column_islands,
                        id,
                        block,
                        parent,
                        viewport,
                        keep,
                        &mut root,
                    ) {
                        Ok(Some(frag)) => {
                            if let Some(slot) = scratch.frag_of.get_mut(id as usize) {
                                *slot = Some(frag);
                            }
                            skip_until = block.end.max(id + 1);
                            continue;
                        }
                        Ok(None) => {}
                        Err(reason) => return Err(reason),
                    }
                }
                let box_id = scratch.box_of.get(id as usize).copied().flatten();
                let box_node = box_id.and_then(|id| boxes.get(id).map(|node| (id, node)));
                let style: &BoxStyle = match box_node {
                    Some((_, node)) => boxes.style_by_id(node.style_id),
                    None => match missing.get(id as usize).and_then(|style| style.as_deref()) {
                        Some(style) => style,
                        None => return Err(refusal("style")),
                    },
                };
                let node_id = box_node.and_then(|(_, node)| node.node_id).or_else(|| {
                    (block.flags & (RECORD_ANONYMOUS | RECORD_BEFORE | RECORD_AFTER) == 0)
                        .then_some(block.node)
                });
                let frag_box = box_id.unwrap_or(BoxId::NONE);
                let parent_w = parent_width(block, &scratch.content_widths);
                let cb_width = parent_w.unwrap_or(viewport.width);
                let edges = resolve_edges(style, cb_width, style.writing_mode, style.direction);
                if let Some(slot) = scratch.content_widths.get_mut(id as usize) {
                    *slot = content_width(&edges, block.width);
                }
                let margin = record_margin(style, block, cold, cb_width);
                let mut rect = block.rect();
                let split_node = box_id.and_then(|id| boxes.split_block_node(id));
                if split_node.is_some() {
                    if let Some(width) = parent_w {
                        rect.width = width;
                    }
                }
                let is_inline = match box_node {
                    Some((id, _)) => ctx.has_only_inline_children(id),
                    None => !scratch.has_child.get(id as usize).copied().unwrap_or(false),
                };
                let list = paragraph_slice(&scratch.para_start, &scratch.para_list, id);
                let para = list.first().and_then(|&p| records.paragraphs.get(p));
                let payload = match para {
                    Some(para) if is_inline && para.lines > 0 => FragmentPayload::EvictedInline {
                        line_count: para.lines,
                    },
                    _ => FragmentPayload::None,
                };
                let stacking = match box_node {
                    Some((id, _)) => ctx.creates_stacking_context(id),
                    None => style.creates_stacking_context(false),
                };
                let frag = alloc_block_fragment(
                    &mut ctx,
                    doc,
                    box_node.map(|(id, _)| id),
                    frag_box,
                    node_id,
                    rect,
                    &edges,
                    margin,
                    style,
                    stacking,
                    payload,
                    cold,
                );
                if let Some(inline_node) = split_node {
                    ctx.fragments.register_split_block(inline_node, frag);
                }
                if let Some(slot) = scratch.frag_of.get_mut(id as usize) {
                    *slot = Some(frag);
                }
                scratch.parents.push(frag);
                if style.position == PositionKind::Sticky {
                    record_sticky_fragment(&mut ctx, box_id, parent, frag, style, block, &edges);
                }
                if block.flags & RECORD_ATOMIC != 0 {
                    // Attached to the paragraph fragment once it exists.
                } else if let Some(parent) = parent {
                    ctx.fragments.append_child(parent, frag);
                } else if block.parent == NO_RECORD {
                    root.get_or_insert(frag);
                } else {
                    return Err(refusal("parent"));
                }
                if is_inline {
                    if let (Some(&p_index), Some(para)) = (list.first(), para) {
                        write_inline_block_fragment(
                            &mut ctx, doc, records, scratch, id, p_index, frag, style, block,
                            &edges, cb_width, para,
                        );
                    }
                    continue;
                }
                if list.is_empty() {
                    continue;
                }
                if let Err(reason) = emit_paragraph_fragments(
                    &mut ctx, boxes, doc, records, scratch, id, frag_box, style, block, &edges,
                    cb_width, frag,
                ) {
                    return Err(reason);
                }
            }
            attach_atomic_ranges(&mut ctx, records, scratch);
            let Some(root) = root else {
                return Err(refusal("root"));
            };
            order_children(&mut ctx, scratch);
            column_islands.finish_pass(ctx.fragments);
            return Ok(root);
        }
    }
}

/// A refused layout with a short reason, kept out of the hot fragment loop.
#[cold]
#[inline(never)]
fn refusal(reason: &'static str) -> String {
    reason.to_string()
}

/// Lay out an old-engine island leaf and attach its fragment to the record tree.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_island_fragment(
    ctx: &mut LayoutCtx<'_>,
    boxes: &BoxTree,
    doc: &Document,
    records: &Records,
    scratch: &mut FragScratch,
    column_islands: &mut ColumnIslands,
    id: u32,
    block: &BlockRecord,
    parent: Option<FragmentId>,
    viewport: PhysicalSize,
    keep: KeepBand,
    root: &mut Option<FragmentId>,
) -> Result<Option<FragmentId>, String> {
    let stored =
        leaf_space_for(records, boxes, id, block).map(|(leaf, space)| (leaf, space.clone()));
    if stored.is_none() && block.flags & RECORD_ISLAND == 0 {
        return Ok(None);
    }
    let (leaf_box, mut space) = match stored {
        Some(entry) => entry,
        None => {
            let Some(box_id) = scratch.box_of.get(id as usize).copied().flatten() else {
                return Err(refusal("box"));
            };
            let Some(node) = boxes.get(box_id) else {
                return Err(refusal("box"));
            };
            let style = boxes.style_by_id(node.style_id);
            let parent_width =
                parent_width(block, &scratch.content_widths).unwrap_or(viewport.width);
            (
                box_id,
                island_space(doc, style, block, parent_width, viewport),
            )
        }
    };
    keep.place(&mut space, record_y(records, id));
    let leaf_box = split_leaf_box(boxes, &scratch.splits, leaf_box);
    let cached_key = column_island_key(boxes, block, leaf_box);
    let mut copied = false;
    let frag = match cached_key.and_then(|(node, box_id)| {
        column_islands.copy_out(node, box_id, &space, &mut ctx.fragments)
    }) {
        Some(frag) => {
            copied = true;
            frag
        }
        None => {
            let frag = ctx.layout(leaf_box, &space);
            ctx.oof_candidates.clear();
            if let Some((node, box_id)) = cached_key {
                column_islands.miss();
                let columns = ctx.fragments.get(frag).is_some_and(|fragment| {
                    matches!(fragment.payload(), FragmentPayload::Columns(_))
                });
                if columns {
                    column_islands.note(node, box_id, space.clone(), frag);
                }
            }
            frag
        }
    };
    if copied {
        ctx.oof_candidates.clear();
        if let Some((node, box_id)) = cached_key {
            column_islands.note(node, box_id, space, frag);
        }
    }
    if block.parent != NO_RECORD {
        if let Some(fragment) = ctx.fragments.get_mut(frag) {
            fragment.border_rect.x = block.x;
            fragment.border_rect.y = block.y;
        }
    } else {
        root.get_or_insert(frag);
    }
    if block.flags & RECORD_ATOMIC == 0 {
        if let Some(parent) = parent {
            ctx.fragments.append_child(parent, frag);
        } else if block.parent != NO_RECORD {
            return Err(refusal("parent"));
        }
    }
    Ok(Some(frag))
}

/// The key under which a column island's fragment is cached, when its flags allow it.
fn column_island_key(
    boxes: &BoxTree,
    block: &BlockRecord,
    leaf_box: BoxId,
) -> Option<(NodeId, BoxId)> {
    let skipped =
        RECORD_ATOMIC | RECORD_POSITIONED | RECORD_ANONYMOUS | RECORD_BEFORE | RECORD_AFTER;
    if block.flags & RECORD_ISLAND == 0 || block.flags & skipped != 0 || block.parent == NO_RECORD {
        return None;
    }
    let node = boxes.get(leaf_box)?.node_id?;
    (node == block.node).then_some((node, leaf_box))
}

/// Copy the old island measurements of unmarked leaves into the new records, so the sweep
/// does not lay them out again.
fn seed_live_memo(records: &mut Records, kept: &Kept, marks: &Marks, old: OldLayout<'_>) {
    if kept.records.live_memo.is_empty() {
        return;
    }
    for &(record, box_id, handle) in kept.records.leaf_spaces.entries() {
        if marks.bytes.get(record as usize) != Some(&0) {
            continue;
        }
        let Some(space) = kept.records.leaf_spaces.space(handle) else {
            continue;
        };
        let Some(block) = kept.records.blocks.get(record) else {
            continue;
        };
        if block.flags & (RECORD_ISLAND | RECORD_ATOMIC | RECORD_POSITIONED) == 0 {
            continue;
        }
        if old.boxes.get(box_id).and_then(|node| node.node_id) != Some(block.node) {
            continue;
        }
        let key = live_key(box_id, space);
        if let Some(&island) = kept.records.live_memo.get(&key) {
            records.live_memo.insert(key, island);
        }
    }
}

/// Build, allocate and style one block fragment.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn alloc_block_fragment(
    ctx: &mut LayoutCtx<'_>,
    doc: &Document,
    box_node_id: Option<BoxId>,
    frag_box: BoxId,
    node_id: Option<NodeId>,
    rect: PhysicalRect,
    edges: &ResolvedEdges,
    margin: PhysicalEdges,
    style: &BoxStyle,
    stacking: bool,
    payload: FragmentPayload,
    cold: &BlockCold,
) -> FragmentId {
    let init = finished_block_init(
        frag_box,
        node_id,
        rect,
        edges.padding,
        edges.border,
        margin,
        style,
        stacking,
        style.overflow_x != OverflowMode::Visible
            || style.overflow_y != OverflowMode::Visible
            || style.clips_paint_contain(),
    )
    .baselines(baseline(cold.first_baseline), baseline(cold.last_baseline))
    .payload(payload);
    let frag = ctx.fragments.alloc_fragment(init);
    match box_node_id {
        Some(id) => ctx.apply_style_flags(id, frag),
        None => apply_block_style_flags(&mut ctx.fragments, doc, style, node_id, frag),
    }
    frag
}

/// Evict the lines of an inline block and keep its overflow.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_inline_block_fragment(
    ctx: &mut LayoutCtx<'_>,
    doc: &Document,
    records: &Records,
    scratch: &mut FragScratch,
    id: u32,
    p_index: u32,
    frag: FragmentId,
    style: &BoxStyle,
    block: &BlockRecord,
    edges: &ResolvedEdges,
    cb_width: f32,
    para: &ParagraphRecord,
) {
    let space = paragraph_space(doc, style, block, cb_width, edges);
    ctx.fragments
        .keep_evicted_layout(frag, &space, para.y + para.height);
    let shift = para.y - (edges.border[0] + edges.padding[0]);
    if shift != 0.0 {
        ctx.fragments
            .shift_lines_and_items(frag, shift, style.writing_mode);
    }
    if let Some(slot) = atomic_slot(records, p_index) {
        if let Some(entry) = scratch.range_frags.get_mut(slot) {
            *entry = Some(frag);
        }
    }
    let list = paragraph_slice(&scratch.para_start, &scratch.para_list, id);
    if let Some(node) = paragraph_node(scratch, block, list, id, false) {
        ctx.fragments.set_evicted_node(frag, node);
    }
    let (ink, scroll) = block_overflow(records, list, block, edges, style);
    ctx.fragments.set_ink_overflow(frag, ink);
    ctx.fragments.set_scroll_overflow(frag, scroll);
}

/// The element whose box lays a paragraph out again: one that is all of its block.
fn paragraph_node(
    scratch: &FragScratch,
    block: &BlockRecord,
    list: &[u32],
    id: u32,
    picked_anon: bool,
) -> Option<NodeId> {
    let has_child = scratch.has_child.get(id as usize).copied().unwrap_or(false);
    let plain = block.flags & (RECORD_ANONYMOUS | RECORD_BEFORE | RECORD_AFTER) == 0;
    if picked_anon || has_child || list.len() != 1 || !plain {
        return None;
    }
    Some(block.node)
}

/// Keep a sticky block's scroll constraint on its fragment.
#[cold]
#[inline(never)]
fn record_sticky_fragment(
    ctx: &mut LayoutCtx<'_>,
    box_id: Option<BoxId>,
    parent: Option<FragmentId>,
    frag: FragmentId,
    style: &BoxStyle,
    block: &BlockRecord,
    edges: &ResolvedEdges,
) {
    let content = PhysicalSize {
        width: content_width(edges, block.width),
        height: block.height,
    };
    if let Some(id) = box_id {
        crate::fc::block::record_sticky(ctx, id, frag, style, content);
        return;
    }
    // The leaf-only box tree has no box for this block, so the fragments give the constraint:
    // the parent is the containing block, and the nearest clipping ancestor scrolls.
    let cb_rect = parent
        .and_then(|id| ctx.fragments.get(id))
        .map(|ancestor| {
            let border = ancestor.border(ctx.fragments);
            let padding = ancestor.padding_rect(ctx.fragments);
            PhysicalRect {
                x: border.left,
                y: border.top,
                width: padding.width,
                height: padding.height,
            }
        })
        .unwrap_or(PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: content.width,
            height: content.height,
        });
    let scroll = scroll_container_above(ctx, frag);
    let payload = ctx.fragments.get(frag).map(|fragment| fragment.payload());
    if matches!(
        payload,
        Some(FragmentPayload::LineRange { .. } | FragmentPayload::EvictedInline { .. })
    ) {
        keep_sticky_text_in_child(ctx, frag);
    }
    let constraint =
        crate::fc::replaced_oof::sticky_constraint(ctx, frag, style, cb_rect, parent, scroll);
    let index = ctx.fragments.push_sticky(constraint);
    if let Some(fragment) = ctx.fragments.get_mut(frag) {
        fragment.set_payload(FragmentPayload::Sticky(index));
        fragment.set_positioned(true);
    }
}

/// The nearest ancestor fragment that clips, or `None` for the viewport.
#[cold]
#[inline(never)]
fn scroll_container_above(ctx: &LayoutCtx<'_>, frag: FragmentId) -> Option<FragmentId> {
    let mut current = ctx.fragments.get(frag).and_then(|fragment| fragment.parent);
    while let Some(id) = current {
        let ancestor = ctx.fragments.get(id)?;
        if ancestor.clips_overflow() {
            return Some(id);
        }
        current = ancestor.parent;
    }
    None
}

/// Sticky text keeps its lines in a child fragment, as the old engine leaves them.
#[cold]
#[inline(never)]
fn keep_sticky_text_in_child(ctx: &mut LayoutCtx<'_>, frag: FragmentId) {
    let Some(fragment) = ctx.fragments.get(frag).copied() else {
        return;
    };
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: fragment.border_rect.width,
        height: fragment.border_rect.height,
    };
    let init = FragmentInit::new(fragment.box_id, None, rect).payload(fragment.payload());
    let text = ctx.fragments.alloc_fragment(init);
    ctx.fragments
        .set_padding(text, fragment.padding(ctx.fragments));
    ctx.fragments
        .set_border(text, fragment.border(ctx.fragments));
    ctx.fragments
        .set_visibility_hidden(text, fragment.visibility_hidden());
    ctx.fragments
        .set_pointer_events_none(text, fragment.pointer_events_none());
    ctx.fragments.set_ink_overflow(text, rect);
    ctx.fragments.append_child(frag, text);
}

/// Attach atomic fragments to the paragraph fragment that owns them.
#[cold]
#[inline(never)]
fn attach_atomic_ranges(ctx: &mut LayoutCtx<'_>, records: &Records, scratch: &mut FragScratch) {
    for (slot, range) in records.atomic_ranges.iter().enumerate() {
        if slot > 0 && records.atomic_ranges[slot - 1].paragraph == range.paragraph {
            continue;
        }
        let Some(paragraph_frag) = scratch.range_frags.get(slot).copied().flatten() else {
            continue;
        };
        let (ox, oy) = scratch
            .range_origins
            .get(slot)
            .copied()
            .unwrap_or((0.0, 0.0));
        let specs = range.start as usize..range.start as usize + range.len as usize;
        for spec in specs {
            let Some(record) = scratch.atomic_records.get(spec).copied() else {
                continue;
            };
            let Some(frag) = scratch.frag_of.get(record as usize).copied().flatten() else {
                continue;
            };
            if let Some(fragment) = ctx.fragments.get_mut(frag) {
                fragment.border_rect.x -= ox;
                fragment.border_rect.y -= oy;
            }
            ctx.fragments.append_child(paragraph_frag, frag);
        }
    }
}

/// Take the styles cache of the old layout, or start a new table for this document.
#[inline(never)]
fn take_styles<'a>(doc: &'a Document, old: &mut Option<Box<RecordLayout>>) -> Box<Styles<'a>> {
    let matches = old
        .as_ref()
        .and_then(|layout| layout.styles.as_deref())
        .is_some_and(|cache| cache.matches(doc));
    if matches {
        if let Some(boxed) = old.as_mut().and_then(|layout| layout.styles.take()) {
            return Box::new(Styles::with_cache(doc, *boxed));
        }
    } else if let Some(layout) = old.as_mut() {
        layout.styles = None;
    }
    Box::new(Styles::new(doc))
}

/// Reuse the layout of the last pass, or start a new one for the changed inputs.
#[inline(never)]
fn prepare_layout(
    old: Option<Box<RecordLayout>>,
    can_keep: bool,
    inputs: LayoutInputs,
    generation: u32,
    doc: &Document,
) -> Box<RecordLayout> {
    match old {
        Some(layout) if can_keep => layout,
        Some(mut layout) => {
            let scratch = std::mem::take(&mut layout.scratch);
            Box::new(RecordLayout {
                records: Records::default(),
                widths: Box::default(),
                width_store: WidthStore::default(),
                lines: Box::default(),
                inputs,
                generation,
                box_ids: std::mem::take(&mut layout.box_ids),
                box_identity: layout.box_identity,
                styles: None,
                print_media: doc.is_print_media(),
                leaf_boxes: layout.leaf_boxes,
                column_islands: ColumnIslands::default(),
                marks: Marks::default(),
                scratch,
            })
        }
        None => Box::new(RecordLayout {
            records: Records::default(),
            widths: Box::default(),
            width_store: WidthStore::default(),
            lines: Box::default(),
            inputs,
            generation,
            box_ids: NodeBoxes::default(),
            box_identity: None,
            styles: None,
            print_media: doc.is_print_media(),
            leaf_boxes: false,
            column_islands: ColumnIslands::default(),
            marks: Marks::default(),
            scratch: Box::default(),
        }),
    }
}

/// A fresh record set, built outside the hot function to keep its body small.
#[inline(never)]
fn empty_records() -> Records {
    Records::default()
}

/// Install the sweep's records, dropping the previous ones out of the hot function.
#[inline(never)]
fn install_records(slot: &mut Records, records: Records) {
    *slot = records;
}

/// Clear the kept records of the last pass, dropping them out of the hot function.
#[inline(never)]
fn clear_kept(kept: &mut Kept) {
    *kept = Kept::default();
}

/// Take the records of a covered update and drop the kept ones it replaced.
#[cold]
#[inline(never)]
fn cover_records(slot: &mut Records, kept: &mut Kept, records: &mut Records) {
    slot.reuse = Default::default();
    slot.live_memo.clear();
    *records = std::mem::take(slot);
    *kept = Kept::default();
}

/// Restart the records of a layout whose counters moved.
#[cold]
#[inline(never)]
fn reset_records(slot: &mut Records, kept: &mut Kept) {
    *slot = Records::default();
    *kept = Kept::default();
}

/// Reset the per-block style slots, dropping the old styles out of the hot function.
#[inline(never)]
fn reset_missing(missing: &mut Vec<Option<Arc<BoxStyle>>>, len: usize) {
    reset(missing, len, None);
}

/// Update the records, sweep, and map the records to boxes and styles for the bridge.
#[inline(never)]
fn layout_phase<'a>(
    doc: &'a Document,
    text: &'a mut TextContext,
    styles: Box<Styles<'a>>,
    boxes: &'a BoxTree,
    layout: &'a mut RecordLayout,
    can_keep: bool,
    generation: u32,
    missing: &mut Vec<Option<Arc<BoxStyle>>>,
) -> Result<(), String> {
    let mut styles = styles;
    let mut marks = std::mem::take(&mut layout.marks);
    let since = since_for(
        doc,
        &mut *styles,
        &layout.records,
        &mut layout.width_store,
        &mut marks,
        can_keep,
        layout.print_media,
    );
    layout.width_store.reset_stats();
    let old = OldLayout {
        boxes,
        box_ids: &layout.box_ids,
    };
    let widths = std::mem::take(&mut *layout.widths);
    let mut finder = LineFinder::with_widths(text, widths);
    let mut records = empty_records();
    let mut updated = false;
    let mut since = since;
    match since {
        Since::Marked(marked) if marked.counters => layout.column_islands.clear(),
        Since::Marked(marked) => layout
            .column_islands
            .retain_unmarked(&layout.records, marked),
        Since::Unknown => layout.column_islands.clear(),
        Since::Unchanged => {}
    }
    if let Since::Marked(marked) = since {
        if update::apply(
            &mut layout.records,
            doc,
            &mut *styles,
            &mut finder,
            marked,
            None,
            Some(old),
        ) == Outcome::Covered
        {
            cover_records(&mut layout.records, &mut *layout.lines, &mut records);
            updated = true;
        } else if marked.counters {
            reset_records(&mut layout.records, &mut *layout.lines);
            since = Since::Unknown;
        } else {
            let last = std::mem::take(&mut layout.records);
            layout.lines.start(last, generation);
        }
    } else {
        let last = std::mem::take(&mut layout.records);
        layout.lines.start(last, generation);
    }
    if !updated {
        run_sweep(
            doc,
            &mut *styles,
            &mut finder,
            old,
            &mut records,
            &mut *layout.lines,
            since,
            &mut layout.width_store,
        )?;
    }
    // Keep the mark buffer for the next edit so its bytes need no full zeroing.
    layout.marks = marks;
    clear_kept(&mut layout.lines);
    *layout.widths = finder.into_widths();
    install_records(&mut layout.records, records);
    if SKIP_FRAGMENT_BRIDGE {
        store_styles(&mut layout.styles, &mut layout.widths, styles, updated);
        return Ok(());
    }
    reset_missing(missing, layout.records.blocks.len() as usize);
    map_blocks(
        boxes,
        &layout.records,
        &layout.box_ids,
        &mut *layout.scratch,
    )?;
    prepare_paragraphs(&mut layout.records, &mut *layout.scratch)?;
    fill_missing_styles(
        doc,
        &mut *styles,
        &layout.records,
        boxes,
        &layout.scratch.box_of,
        missing,
    );
    store_styles(&mut layout.styles, &mut layout.widths, styles, updated);
    Ok(())
}

/// A style table larger than this costs more live memory than it saves.
const MAX_CACHED_STYLES: usize = 1024;

/// Keep the style table when the pass did not leave stale entries and it fits the budget.
#[inline(never)]
fn store_styles(
    styles_slot: &mut Option<Box<StylesCache>>,
    widths: &mut Box<WordWidths>,
    styles: Box<Styles<'_>>,
    updated: bool,
) {
    if (updated || !styles.has_stale()) && styles.len() <= MAX_CACHED_STYLES {
        *styles_slot = Some(Box::new((*styles).into_cache()));
    } else {
        *styles_slot = None;
        *widths = Box::default();
    }
}

/// Clear the fragments and keep the layout without a fragment bridge.
#[inline(never)]
fn skip_bridge(
    engine: &mut LayoutEngine,
    doc: &Document,
    viewport: PhysicalSize,
    layout: &mut RecordLayout,
) {
    engine.fragments.clear();
    engine.fragments.set_viewport(viewport);
    engine.first_line_sources.clear();
    layout.print_media = doc.is_print_media();
}

#[inline(never)]
fn map_blocks(
    boxes: &BoxTree,
    records: &Records,
    box_ids: &NodeBoxes,
    scratch: &mut FragScratch,
) -> Result<(), String> {
    scratch.splits.clear();
    for id in all_boxes(boxes) {
        if let Some(node) = boxes.split_block_node(id) {
            scratch.splits.entry(node).or_insert(id);
        }
    }
    let block_count = records.blocks.len() as usize;
    reset(&mut scratch.box_of, block_count, None);
    reset(&mut scratch.skip_duplicate, block_count, false);
    reset(&mut scratch.used, boxes.len(), 0u32);
    let mut skip_boxes = 0u32;
    for (id, block) in records.blocks.live() {
        if id < skip_boxes {
            continue;
        }
        if let Some((leaf_box, _)) = leaf_space_for(records, boxes, id, block) {
            scratch.box_of[id as usize] = Some(leaf_box);
            mark_used(&mut scratch.used, leaf_box, id);
            skip_boxes = block.end.max(id + 1);
            continue;
        }
        let found = match find_box(
            boxes,
            box_ids,
            &scratch.box_of,
            &scratch.used,
            &scratch.splits,
            block,
        ) {
            Some(found) => found,
            None => {
                let taken = box_ids.get(block.node).is_some_and(|id| {
                    let owner = scratch.used.get(id.index() as usize).copied().unwrap_or(0);
                    owner != 0
                        && records
                            .blocks
                            .get(owner - 1)
                            .is_some_and(|previous| previous.node == block.node)
                });
                if taken {
                    scratch.skip_duplicate[id as usize] = true;
                    skip_boxes = block.end.max(id + 1);
                    continue;
                }
                if block.flags & (RECORD_ISLAND | RECORD_ATOMIC) != 0 {
                    return Err("box".to_string());
                }
                continue;
            }
        };
        mark_used(&mut scratch.used, found, id);
        scratch.box_of[id as usize] = Some(found);
    }
    Ok(())
}

/// Build the paragraph index and reset the per-pass fragment scratch.
#[inline(never)]
fn prepare_paragraphs(records: &mut Records, scratch: &mut FragScratch) -> Result<(), String> {
    let block_count = records.blocks.len() as usize;
    reset(&mut scratch.para_start, block_count + 1, 0);
    for paragraph in records.paragraphs.iter() {
        if let Some(slot) = scratch.para_start.get_mut(paragraph.block as usize + 1) {
            *slot += 1;
        }
    }
    for index in 1..scratch.para_start.len() {
        scratch.para_start[index] += scratch.para_start[index - 1];
    }
    let para_count = scratch.para_start[block_count] as usize;
    reset(&mut scratch.para_list, para_count, 0);
    scratch.cursor.clear();
    scratch
        .cursor
        .extend_from_slice(&scratch.para_start[..block_count]);
    for (index, paragraph) in records.paragraphs.iter().enumerate() {
        if let Some(slot) = scratch.cursor.get_mut(paragraph.block as usize) {
            let at = *slot as usize;
            *slot += 1;
            scratch.para_list[at] = index as u32;
        }
    }
    scratch.atomic_records.clear();
    scratch.atomic_records.extend(
        records
            .blocks
            .live()
            .filter(|(_, block)| block.flags & RECORD_ATOMIC != 0)
            .map(|(id, _)| id),
    );
    if scratch.atomic_records.len() != records.atomics.len() {
        return Err("atomic".to_string());
    }
    reset(&mut scratch.has_child, block_count, false);
    let mut prev: Option<u32> = None;
    let mut nodes = std::mem::take(&mut records.nodes);
    nodes.clear();
    for (id, block) in records.blocks.live() {
        nodes.entry(block.node).or_insert(id);
        if let Some(parent) = prev {
            if block.parent == parent {
                if block.flags & (RECORD_ATOMIC | RECORD_POSITIONED) != 0 {
                    continue;
                }
                scratch.has_child[parent as usize] = true;
            }
        }
        prev = Some(id);
    }
    records.nodes = nodes;
    records.nodes_ready = true;
    reset(&mut scratch.frag_of, block_count, None);
    reset(&mut scratch.content_widths, block_count, 0.0);
    // Only paragraphs with an atomic range need a fragment and origin; key them by range.
    let range_count = records.atomic_ranges.len();
    reset(&mut scratch.range_frags, range_count, None);
    reset(&mut scratch.range_origins, range_count, (0.0, 0.0));
    scratch.parents.clear();
    Ok(())
}

/// Emit one anonymous fragment per paragraph of a block with mixed children.
#[inline(never)]
fn emit_paragraph_fragments(
    ctx: &mut LayoutCtx<'_>,
    boxes: &BoxTree,
    doc: &Document,
    records: &Records,
    scratch: &mut FragScratch,
    id: u32,
    box_id: BoxId,
    style: &BoxStyle,
    block: &BlockRecord,
    edges: &ResolvedEdges,
    cb_width: f32,
    frag: FragmentId,
) -> Result<(), String> {
    let list = paragraph_slice(&scratch.para_start, &scratch.para_list, id);
    let anon_boxes: SmallVec<[BoxId; 4]> = boxes
        .children(box_id)
        .filter(|&child| {
            boxes
                .get(child)
                .is_some_and(|node| node.node_id.is_none() && boxes.pseudo_box(child).is_none())
        })
        .collect();
    let mut used_anon: SmallVec<[bool; 4]> = SmallVec::from_elem(false, anon_boxes.len());
    let x = edges.border[3] + edges.padding[3];
    let width = content_width(edges, block.width);
    for &p_index in list {
        let para = records
            .paragraphs
            .get(p_index)
            .ok_or_else(|| "paragraph".to_string())?;
        let picked = anon_boxes
            .iter()
            .enumerate()
            .find(|&(slot, &child)| !used_anon[slot] && box_contains_node(boxes, child, para.first))
            .or_else(|| {
                anon_boxes
                    .iter()
                    .enumerate()
                    .find(|(slot, _)| !used_anon[*slot])
            })
            .map(|(slot, &child)| {
                used_anon[slot] = true;
                child
            });
        let picked_anon = picked.is_some();
        let (anon_box, anon_node, anon_style, padding, border) = match picked {
            Some(child) => {
                let node = boxes.get(child).ok_or_else(|| "box".to_string())?;
                let style = boxes.style_by_id(node.style_id);
                let anon_edges =
                    resolve_edges(style, cb_width, style.writing_mode, style.direction);
                (
                    child,
                    node.node_id,
                    style,
                    anon_edges.padding,
                    anon_edges.border,
                )
            }
            None => (box_id, None, style, [0.0; 4], [0.0; 4]),
        };
        let anon_rect = PhysicalRect {
            x,
            y: para.y,
            width,
            height: para.height,
        };
        let init = finished_block_init(
            anon_box,
            anon_node,
            anon_rect,
            padding,
            border,
            PhysicalEdges::default(),
            anon_style,
            false,
            false,
        )
        .baselines(baseline(para.first_baseline), None)
        .payload(FragmentPayload::EvictedInline {
            line_count: para.lines,
        });
        let afrag = ctx.fragments.alloc_fragment(init);
        if boxes.get(anon_box).is_some() {
            ctx.apply_style_flags(anon_box, afrag);
        } else {
            apply_block_style_flags(&mut ctx.fragments, doc, anon_style, anon_node, afrag);
        }
        let space = paragraph_space(doc, style, block, cb_width, edges);
        ctx.fragments
            .keep_evicted_layout(afrag, &space, para.height);
        if let Some(node) = paragraph_node(scratch, block, list, id, picked_anon) {
            ctx.fragments.set_evicted_node(afrag, node);
        }
        let (ink, scroll) = anon_overflow(records, p_index, width, para);
        ctx.fragments.set_ink_overflow(afrag, ink);
        ctx.fragments.set_scroll_overflow(afrag, scroll);
        ctx.fragments.append_child(frag, afrag);
        if picked_anon {
            register_paragraph_nodes(boxes, anon_box, &mut ctx.fragments, afrag);
        } else {
            ctx.fragments.register_inline_node_extra(para.first, afrag);
        }
        scratch.parents.push(afrag);
        if let Some(slot) = atomic_slot(records, p_index) {
            scratch.range_frags[slot] = Some(afrag);
            scratch.range_origins[slot] = (x, para.y);
        }
    }
    let (ink, scroll) = block_overflow(records, list, block, edges, style);
    ctx.fragments.set_ink_overflow(frag, ink);
    ctx.fragments.set_scroll_overflow(frag, scroll);
    Ok(())
}

/// Order each parent's fragments by positioning and the order they were written.
#[inline(never)]
fn order_children(ctx: &mut LayoutCtx<'_>, scratch: &mut FragScratch) {
    let mut children: SmallVec<[FragmentId; 8]> = SmallVec::new();
    for parent in scratch.parents.iter().copied() {
        children.clear();
        children.extend(ctx.fragments.children(parent));
        sort_keyed(&mut children, &mut |&child| {
            let fragment = ctx.fragments.get(child);
            let positioned = fragment.is_some_and(Fragment::is_positioned);
            (usize::from(positioned), child.index() as usize)
        });
        ctx.fragments.set_children(parent, &children);
    }
}

/// Above this many dirty nodes, marking the old records costs more than a full sweep.
const MAX_DIRTY_MARKS: usize = 256;

#[inline(never)]
fn since_for<'a, 'b>(
    doc: &'a Document,
    styles: &mut Styles<'a>,
    records: &Records,
    width_store: &mut WidthStore,
    marks: &'b mut Marks,
    can_keep: bool,
    print_media: bool,
) -> Since<'b> {
    if !can_keep || doc.is_print_media() != print_media {
        return Since::Unknown;
    }
    if is_clean(doc) {
        return Since::Unchanged;
    }
    if doc.layout_dirty_nodes().len() > MAX_DIRTY_MARKS {
        return Since::Unknown;
    }
    let lookup = NodeLookup::new(records);
    let emptied = doc.emptied_lists();
    dirty::build(
        doc,
        styles,
        records,
        |node| lookup.get(node),
        0,
        emptied.as_deref(),
        doc.raw_damage(),
        &records.counter_pieces,
        marks,
    );
    if !(marks.roots.is_empty() && !marks.counters) {
        width_store.retain(|node| !marked_below(doc, node, marks, &lookup));
    }
    Since::Marked(marks)
}

#[inline(never)]
fn run_sweep<'a>(
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    old: OldLayout<'a>,
    records: &mut Records,
    kept: &mut Kept,
    since: Since<'_>,
    width_store: &mut WidthStore,
) -> Result<(), String> {
    if let Since::Marked(marked) = since {
        seed_live_memo(records, kept, marked, old);
    }
    let mut islands = Islands::new(old);
    let mut state = State::default();
    let (done, refusal) = {
        let mut sweep = Sweep::new(
            doc,
            styles,
            finder,
            &mut islands,
            records,
            &mut state,
            width_store,
        );
        sweep.kept = Some(kept);
        if let Since::Marked(marked) = since {
            sweep.marks = Some(marked);
        }
        let done = sweep.run(f32::INFINITY);
        (done, sweep.refusal)
    };
    drop(islands);
    if let Some(reason) = refusal {
        return Err(reason.key());
    }
    if !done {
        return Err("incomplete".to_string());
    }
    Ok(())
}

fn parent_width(block: &BlockRecord, widths: &[f32]) -> Option<f32> {
    if block.parent == NO_RECORD {
        return None;
    }
    widths.get(block.parent as usize).copied()
}

/// The document block offset of a record, summing the parent-relative y of its chain.
fn record_y(records: &Records, mut id: u32) -> f32 {
    let mut y = 0.0;
    while let Some(block) = records.blocks.get(id) {
        y += block.y;
        if block.parent == NO_RECORD {
            break;
        }
        id = block.parent;
    }
    y
}

fn paragraph_slice<'a>(para_start: &[u32], para_list: &'a [u32], block: u32) -> &'a [u32] {
    let start = para_start.get(block as usize).copied().unwrap_or(0) as usize;
    let end = para_start.get(block as usize + 1).copied().unwrap_or(0) as usize;
    para_list.get(start..end).unwrap_or(&[])
}

fn find_by_key<T>(list: &[T], key: u32, key_of: impl Fn(&T) -> u32) -> Option<(usize, &T)> {
    let at = list.partition_point(|item| key_of(item) < key);
    let item = list.get(at)?;
    (key_of(item) == key).then_some((at, item))
}

fn atomic_slot(records: &Records, paragraph: u32) -> Option<usize> {
    find_by_key(&records.atomic_ranges, paragraph, |range| range.paragraph).map(|(at, _)| at)
}

fn register_paragraph_nodes(
    boxes: &BoxTree,
    root: BoxId,
    fragments: &mut FragmentTree,
    fragment: FragmentId,
) {
    let mut steps = 0usize;
    for id in preorder(boxes, root) {
        steps += 1;
        if steps > 4096 {
            return;
        }
        let Some(node) = boxes.get(id) else {
            continue;
        };
        if let Some(node_id) = node.node_id {
            fragments.register_inline_node_extra(node_id, fragment);
        }
    }
}

fn baseline(value: f32) -> Option<f32> {
    (!value.is_nan()).then_some(value)
}

fn content_width(edges: &ResolvedEdges, border_width: f32) -> f32 {
    (border_width - edges.border[1] - edges.border[3] - edges.padding[1] - edges.padding[3])
        .max(0.0)
}

#[inline(never)]
fn record_margin(
    style: &BoxStyle,
    block: &BlockRecord,
    cold: &BlockCold,
    basis: f32,
) -> PhysicalEdges {
    let mut margin = style.margin.map(|value| value.resolve(Some(basis)));
    if !style.writing_mode.is_vertical() {
        let free = basis - block.width - margin[1].unwrap_or(0.0) - margin[3].unwrap_or(0.0);
        let (start, end) = solve_auto_margins(margin[3], margin[1], free, style.direction);
        let rtl = style.direction == Direction::Rtl;
        margin[3] = Some(if rtl { end } else { start });
        margin[1] = Some(if rtl { start } else { end });
    }
    PhysicalEdges {
        top: cold.margin_top,
        right: margin[1].unwrap_or(0.0),
        bottom: cold.margin_bottom,
        left: margin[3].unwrap_or(0.0),
    }
}

fn paragraph_space(
    doc: &Document,
    style: &BoxStyle,
    block: &BlockRecord,
    basis: f32,
    edges: &ResolvedEdges,
) -> ConstraintSpace {
    let quirks = doc.quirks_mode() == style::context::QuirksMode::Quirks;
    let width = content_width(edges, block.width);
    let height =
        (block.height - edges.border[0] - edges.border[2] - edges.padding[0] - edges.padding[2])
            .max(0.0);
    let mut space =
        ConstraintSpace::for_viewport(width, height, style.writing_mode, style.direction, quirks);
    space.available.inline = width;
    space.available.block = height;
    space.pct_inline = Some(basis);
    space.fixed_inline = Some(width);
    space.used_inline = Some(width);
    space.pct_block = (!style.height.is_auto_sizing()).then_some(height);
    space.fixed_block = None;
    space.definite_block = false;
    space.is_new_bfc = false;
    space
}

fn leaf_space_at(records: &Records, record: u32) -> Option<(BoxId, &ConstraintSpace)> {
    let (box_id, handle) = records.leaf_spaces.get(record)?;
    records
        .leaf_spaces
        .space(handle)
        .map(|space| (box_id, space))
}

fn paragraph_overflow(records: &Records, paragraph: u32) -> Option<&ParagraphOverflow> {
    find_by_key(&records.paragraph_overflows, paragraph, |o| o.paragraph)
        .map(|(_, overflow)| overflow)
}

fn union(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    PhysicalRect {
        x,
        y,
        width: (a.x + a.width).max(b.x + b.width) - x,
        height: (a.y + a.height).max(b.y + b.height) - y,
    }
}

fn block_overflow(
    records: &Records,
    list: &[u32],
    block: &BlockRecord,
    edges: &ResolvedEdges,
    style: &BoxStyle,
) -> (PhysicalRect, PhysicalSize) {
    let mut ink = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: block.width,
        height: block.height,
    };
    let mut scroll = PhysicalSize {
        width: block.width,
        height: block.height,
    };
    let content_x = edges.border[3] + edges.padding[3];
    let content_y = edges.border[0] + edges.padding[0];
    let content_w = content_width(edges, block.width);
    let left = style
        .text_indent()
        .resolve_or_zero(Some(content_w))
        .min(0.0);
    for &p_index in list {
        let Some(para) = records.paragraphs.get(p_index) else {
            continue;
        };
        ink = union(
            ink,
            PhysicalRect {
                x: content_x + left,
                y: para.y,
                width: (content_w - left).max(0.0),
                height: para.height,
            },
        );
        let Some(overflow) = paragraph_overflow(records, p_index) else {
            continue;
        };
        let delta = para.y - content_y;
        for one in [overflow.scroll, overflow.ink] {
            ink = union(
                ink,
                PhysicalRect {
                    x: content_x + one.x,
                    y: delta + one.y,
                    width: one.width,
                    height: one.height,
                },
            );
        }
        scroll.width = scroll
            .width
            .max(content_x + overflow.scroll.x + overflow.scroll.width);
        scroll.height = scroll
            .height
            .max(delta + overflow.scroll.y + overflow.scroll.height);
    }
    (ink, scroll)
}

fn anon_overflow(
    records: &Records,
    paragraph: u32,
    width: f32,
    para: &ParagraphRecord,
) -> (PhysicalRect, PhysicalSize) {
    let mut ink = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width,
        height: para.height,
    };
    let mut scroll = PhysicalSize {
        width,
        height: para.height,
    };
    let Some(overflow) = paragraph_overflow(records, paragraph) else {
        return (ink, scroll);
    };
    for one in [overflow.scroll, overflow.ink] {
        ink = union(ink, one);
    }
    scroll.width = scroll.width.max(overflow.scroll.x + overflow.scroll.width);
    scroll.height = scroll
        .height
        .max(overflow.scroll.y + overflow.scroll.height);
    (ink, scroll)
}

fn is_clean(doc: &Document) -> bool {
    let damage = doc.damage();
    (damage.is_empty() || damage == Damage::PAINT)
        && doc.child_changes().is_none()
        && doc.emptied_lists().is_some_and(|list| list.is_empty())
        && !doc.has_unstyled_change()
        && !doc.is_layout_dirty(doc.root())
        && !doc.has_dirty_layout_descendants(doc.root())
}

/// Push a quoted JSON string with its control characters escaped.
pub(super) fn escape(text: &str, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let hex = b"0123456789abcdef";
                let value = c as u32;
                out.push_str("\\u00");
                out.push(hex[(value >> 4) as usize & 15] as char);
                out.push(hex[value as usize & 15] as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_map(map: &std::collections::BTreeMap<String, usize>) -> String {
    let mut out = String::from("{");
    for (index, (key, value)) in map.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('"');
        escape(key, &mut out);
        out.push_str("\":");
        push_number(&mut out, *value);
    }
    out.push('}');
    out
}

/// Push a number in decimal without the formatting machinery.
pub(super) fn push_number(out: &mut String, value: usize) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    let mut left = value;
    loop {
        at -= 1;
        digits[at] = b'0' + (left % 10) as u8;
        left /= 10;
        if left == 0 {
            break;
        }
    }
    for &digit in &digits[at..] {
        out.push(digit as char);
    }
}

fn all_boxes(boxes: &BoxTree) -> impl Iterator<Item = BoxId> + '_ {
    (0..boxes.len() as u32).filter_map(BoxId::from_index)
}

fn box_contains_node(boxes: &BoxTree, root: BoxId, node: NodeId) -> bool {
    let mut steps = 0usize;
    for id in preorder(boxes, root) {
        steps += 1;
        if steps > 4096 {
            return false;
        }
        let Some(box_node) = boxes.get(id) else {
            continue;
        };
        if box_node.node_id == Some(node) {
            return true;
        }
    }
    false
}

fn island_space(
    doc: &Document,
    style: &BoxStyle,
    block: &BlockRecord,
    parent_width: f32,
    viewport: PhysicalSize,
) -> ConstraintSpace {
    let quirks = doc.quirks_mode() == style::context::QuirksMode::Quirks;
    let edges = resolve_edges(style, parent_width, style.writing_mode, style.direction);
    let mut space = ConstraintSpace::for_viewport(
        viewport.width,
        viewport.height,
        style.writing_mode,
        style.direction,
        quirks,
    );
    space.is_new_bfc = false;
    space.available.inline = block.width;
    space.pct_inline = Some(parent_width);
    space.fixed_inline = Some(block.width);
    space.used_inline = Some(content_width(&edges, block.width));
    space.pct_block = None;
    space.fixed_block = None;
    space.abs_block_y = 0.0;
    space
}

fn split_leaf_box(boxes: &BoxTree, splits: &FxHashMap<NodeId, BoxId>, id: BoxId) -> BoxId {
    let node = boxes.get(id).and_then(|node| node.node_id);
    if boxes
        .get(id)
        .is_some_and(|node| node.kind == BoxKind::Inline)
    {
        if let Some(found) = node.and_then(|node| splits.get(&node).copied()) {
            return found;
        }
    }
    id
}

fn mark_used(used: &mut [u32], id: BoxId, record: u32) {
    if let Some(slot) = used.get_mut(id.index() as usize) {
        *slot = record.saturating_add(1);
    }
}

/// The leaf space of a record, only when the record and box still match.
fn leaf_space_for<'a>(
    records: &'a Records,
    boxes: &BoxTree,
    record: u32,
    block: &BlockRecord,
) -> Option<(BoxId, &'a ConstraintSpace)> {
    if block.flags & (RECORD_ISLAND | RECORD_ATOMIC | RECORD_POSITIONED) == 0 {
        return None;
    }
    let (leaf, space) = leaf_space_at(records, record)?;
    let owner = boxes.get(leaf).and_then(|node| node.node_id);
    let matches = match owner {
        Some(node) => node == block.node,
        None => block.flags & RECORD_ANONYMOUS != 0,
    };
    matches.then_some((leaf, space))
}

/// Scan every box only for a full tree; a leaf-only tree has detached roots.
fn find_in_all_boxes(boxes: &BoxTree, matches: impl Fn(BoxId) -> bool) -> Option<BoxId> {
    boxes.root()?;
    all_boxes(boxes).find(|&id| matches(id))
}

#[inline(never)]
fn find_box(
    boxes: &BoxTree,
    box_ids: &NodeBoxes,
    box_of: &[Option<BoxId>],
    used: &[u32],
    splits: &FxHashMap<NodeId, BoxId>,
    block: &BlockRecord,
) -> Option<BoxId> {
    let parent = (block.parent != NO_RECORD)
        .then(|| box_of.get(block.parent as usize).copied().flatten())
        .flatten()
        .or_else(|| boxes.root());
    let free = |id: &BoxId| used.get(id.index() as usize).copied().unwrap_or(0) == 0;
    if block.flags & (RECORD_BEFORE | RECORD_AFTER) != 0 {
        let pseudo = if block.flags & RECORD_BEFORE != 0 {
            PseudoElement::Before
        } else {
            PseudoElement::After
        };
        let matches = |id: BoxId| {
            free(&id)
                && boxes
                    .pseudo_box(id)
                    .is_some_and(|source| source.origin == block.node && source.pseudo == pseudo)
        };
        return parent
            .and_then(|parent| boxes.children(parent).find(|&id| matches(id)))
            .or_else(|| find_in_all_boxes(boxes, matches));
    }
    if block.flags & RECORD_ANONYMOUS != 0 {
        let matches = |id: BoxId| {
            free(&id)
                && boxes
                    .get(id)
                    .is_some_and(|node| node.node_id.is_none() && boxes.pseudo_box(id).is_none())
        };
        return parent
            .and_then(|parent| boxes.children(parent).find(|&id| matches(id)))
            .or_else(|| find_in_all_boxes(boxes, matches));
    }
    if let Some(id) = splits.get(&block.node).copied().filter(free) {
        return Some(id);
    }
    let Some(id) = box_ids.get(block.node) else {
        return None;
    };
    if free(&id) {
        return Some(id);
    }
    all_boxes(boxes)
        .find(|&id| free(&id) && boxes.get(id).and_then(|node| node.node_id) == Some(block.node))
}

/// Two bits per node: zero unknown, one without inline content, two with.
struct InlineMemo {
    bits: Vec<u8>,
}

impl InlineMemo {
    fn new(nodes: usize) -> Self {
        Self {
            bits: vec![0u8; nodes.div_ceil(4)],
        }
    }

    fn get(&self, at: usize) -> u8 {
        self.bits
            .get(at >> 2)
            .map_or(0, |byte| (byte >> ((at & 3) * 2)) & 3)
    }

    fn set(&mut self, at: usize, value: u8) {
        if let Some(byte) = self.bits.get_mut(at >> 2) {
            let shift = (at & 3) * 2;
            *byte = (*byte & !(3 << shift)) | ((value & 3) << shift);
        }
    }
}

/// Build box subtrees only for the nodes that the sweep hands to the old engine.
#[inline(never)]
fn build_leaf_boxes(
    doc: &Document,
    text: &mut TextContext,
    styles: &mut Styles<'_>,
    boxes: &mut BoxTree,
    box_ids: &mut NodeBoxes,
) {
    let mut candidates: Vec<(u32, NodeId)> = Vec::with_capacity(doc.node_count() / 16 + 4);
    let mut inline_memo = InlineMemo::new(doc.node_count());
    for (node, _) in doc.iter_nodes() {
        let Some(el) = doc.element(node) else {
            continue;
        };
        let Some(style_id) = styles.of(el) else {
            continue;
        };
        let (role, pseudos) = {
            let entry = styles.get(style_id);
            (entry.role, entry.pseudos)
        };
        let target = if leaf_candidate(doc, styles, el, node, &mut inline_memo) {
            node
        } else {
            let pseudo =
                pseudos & (HAS_BEFORE | HAS_AFTER) != 0 && pseudo_needs_old(styles, style_id, node);
            // The old engine lays out an inline element whose pseudo the sweep cannot, and a block
            // inside an inline element; either way it needs the box of the block that holds them.
            let split = role == Role::Block;
            if !pseudo && !split {
                continue;
            }
            let Some((block, in_inline)) = block_above(doc, styles, node) else {
                continue;
            };
            if !pseudo && !in_inline {
                continue;
            }
            block
        };
        let depth = std::iter::successors(flat_parent(doc, target), |&node| flat_parent(doc, node))
            .count() as u32;
        candidates.push((depth, target));
    }
    sort_keyed(&mut candidates, &mut |candidate| (candidate.0 as usize, 0));
    box_ids.reserve(doc.node_count());
    for (_, node) in candidates {
        if box_ids.get(node).is_some() {
            continue;
        }
        build_leaf_subtree(doc, text, boxes, box_ids, node);
    }
}

/// Build the box subtree of one leaf candidate and record its nodes.
#[inline(never)]
fn build_leaf_subtree(
    doc: &Document,
    text: &mut TextContext,
    boxes: &mut BoxTree,
    box_ids: &mut NodeBoxes,
    node: NodeId,
) {
    if let Some(root) = boxes.build_subtree(doc, node, text) {
        box_ids.insert_subtree(boxes, root);
    }
}

/// Whether the old engine lays out the box of this element as a leaf of the sweep.
fn leaf_candidate(
    doc: &Document,
    styles: &mut Styles<'_>,
    el: &ElementData,
    node: NodeId,
    inline_memo: &mut InlineMemo,
) -> bool {
    let Some(style_id) = styles.of(el) else {
        return false;
    };
    let (role, flags, display, pseudos, flat) = {
        let entry = styles.get(style_id);
        (
            entry.role,
            entry.flags,
            entry.style.display,
            entry.pseudos,
            entry.flat,
        )
    };
    match role {
        Role::Island | Role::OutOfFlow | Role::Float => true,
        Role::Inline => is_special(el) || display != DisplayMode::Inline,
        Role::Block => {
            if flags & (STYLE_PLACES_ITEMS | STYLE_MARKER) != 0
                || (el.ns.is_html()
                    && &*el.local_name == "details"
                    && details_needs_island(doc, node))
                || (pseudos & (HAS_BEFORE | HAS_AFTER) != 0
                    && pseudo_needs_old(styles, style_id, node))
            {
                return true;
            }
            flags & (STYLE_BFC | STYLE_SCROLLS | STYLE_FIRST | STYLE_BIDI) != 0
                && subtree_has_inline_content(doc, styles, node, flat, inline_memo)
        }
        _ => false,
    }
}

/// Whether a subtree has text or an element that is not a plain block, which alone can make
/// the old engine lay out one of its blocks.
fn subtree_has_inline_content(
    doc: &Document,
    styles: &mut Styles<'_>,
    node: NodeId,
    flat: bool,
    memo: &mut InlineMemo,
) -> bool {
    let at = node.index() as usize;
    let known = memo.get(at);
    if known != 0 {
        return known == 2;
    }
    let mut found = false;
    let mut child = flat::first_child(doc, node, flat);
    while let Some(id) = child {
        let Some(kind) = doc.links(id).map(|links| links.kind) else {
            found = true;
            break;
        };
        match kind {
            NodeKind::Text => {
                if doc.text(id).is_some_and(|text| !text.is_empty()) {
                    found = true;
                    break;
                }
            }
            NodeKind::Element => {
                let Some(style_id) = doc.element(id).and_then(|el| styles.of(el)) else {
                    found = true;
                    break;
                };
                let (role, child_flat) = {
                    let entry = styles.get(style_id);
                    (entry.role, entry.flat)
                };
                match role {
                    Role::Block => {
                        if subtree_has_inline_content(doc, styles, id, child_flat, memo) {
                            found = true;
                            break;
                        }
                    }
                    Role::None => {}
                    _ => {
                        found = true;
                        break;
                    }
                }
            }
            _ => {
                found = true;
                break;
            }
        }
        child = flat::after(doc, node, id, flat);
    }
    memo.set(at, if found { 2 } else { 1 });
    found
}

#[cold]
#[inline(never)]
fn details_needs_island(doc: &Document, node: NodeId) -> bool {
    flat::is_details_island(doc, node) || flat::is_closed(doc, node)
}

/// Whether the sweep cannot lay out the `::before` or `::after` of `node` in the lines of its
/// block. An inline pseudo with text is a piece of the lines; one without text, or with a box of
/// its own, needs the old engine.
#[cold]
#[inline(never)]
fn pseudo_needs_old(styles: &mut Styles<'_>, style_id: u32, node: NodeId) -> bool {
    [PseudoElement::Before, PseudoElement::After]
        .into_iter()
        .any(|pseudo| match styles.pseudo_of(style_id, node, pseudo) {
            None => false,
            Some(Role::Inline) => styles
                .piece(style_id, node, pseudo == PseudoElement::Before)
                .is_none(),
            Some(_) => true,
        })
}

/// The nearest block above `node`, and whether an inline element lies between them.
#[cold]
#[inline(never)]
fn block_above(doc: &Document, styles: &mut Styles<'_>, node: NodeId) -> Option<(NodeId, bool)> {
    let mut in_inline = false;
    let mut current = flat_parent(doc, node);
    while let Some(id) = current {
        let style_id = styles.of(doc.element(id)?)?;
        match styles.get(style_id).role {
            Role::Block => return Some((id, in_inline)),
            Role::Inline => {
                in_inline = true;
                current = flat_parent(doc, id);
            }
            Role::Contents => current = flat_parent(doc, id),
            _ => return None,
        }
    }
    None
}

/// Styles for the blocks whose records have no box in the leaf-only box tree.
#[inline(never)]
fn fill_missing_styles(
    doc: &Document,
    styles: &mut Styles<'_>,
    records: &Records,
    boxes: &BoxTree,
    box_of: &[Option<BoxId>],
    missing: &mut [Option<Arc<BoxStyle>>],
) {
    for (id, block) in records.blocks.live() {
        if box_of.get(id as usize).copied().flatten().is_some() {
            continue;
        }
        if block.flags & (RECORD_BEFORE | RECORD_AFTER) != 0 {
            fill_pseudo_style(doc, block, id, missing);
            continue;
        }
        let anonymous = block.flags & RECORD_ANONYMOUS != 0;
        let el = doc.element(block.node);
        let text = !anonymous && el.is_none() && doc.text(block.node).is_some();
        if anonymous || text {
            fill_generated_style(boxes, box_of, missing, id, block, anonymous);
            continue;
        }
        if let Some(el) = el {
            if let Some(style) = styles.of(el) {
                missing[id as usize] = Some(styles.get(style).style.clone());
            }
        }
    }
}

#[cold]
#[inline(never)]
fn fill_pseudo_style(
    doc: &Document,
    block: &BlockRecord,
    id: u32,
    missing: &mut [Option<Arc<BoxStyle>>],
) {
    let pseudo = if block.flags & RECORD_BEFORE != 0 {
        PseudoElement::Before
    } else {
        PseudoElement::After
    };
    if let Some(computed) = doc.probe_pseudo_style(block.node, pseudo) {
        missing[id as usize] = Some(Arc::new(extract_box_style(&computed)));
    }
}

#[cold]
#[inline(never)]
fn fill_generated_style(
    boxes: &BoxTree,
    box_of: &[Option<BoxId>],
    missing: &mut [Option<Arc<BoxStyle>>],
    id: u32,
    block: &BlockRecord,
    anonymous: bool,
) {
    let parent = block.parent;
    let parent_style = match box_of.get(parent as usize).copied().flatten() {
        Some(box_id) => boxes
            .get(box_id)
            .map(|node| Arc::new(boxes.style_by_id(node.style_id).clone())),
        None => missing.get(parent as usize).and_then(|style| style.clone()),
    };
    let Some(parent) = parent_style else {
        return;
    };
    let style = if anonymous {
        BoxStyle::inherited_for_anonymous(&parent, DisplayMode::Block)
    } else {
        super::generated::inline_text_style(&parent)
    };
    missing[id as usize] = Some(Arc::new(style));
}

/// Style flags of a block fragment whose block has no box in the box tree.
fn apply_block_style_flags(
    fragments: &mut FragmentTree,
    doc: &Document,
    style: &BoxStyle,
    node_id: Option<NodeId>,
    frag: FragmentId,
) {
    if style.has_transform() {
        if let Some(fragment) = fragments.get(frag) {
            style.resolve_deferred_transform(
                fragment.border_rect.width,
                fragment.border_rect.height,
            );
        }
        if !style.display.is_ruby_part() {
            let origin = style.transform_origin_pct();
            fragments.set_transform(frag, style.transform(), origin);
            fragments.set_perspective_transform(frag, style.transform_perspective(), origin);
        }
    } else if !style.display.is_ruby_part() {
        if fragments.has_transforms() {
            fragments.set_transform(frag, None, [0.5, 0.5]);
        }
        if fragments.has_perspective() {
            fragments.set_perspective_transform(frag, None, [0.5, 0.5]);
        }
    }
    let el = node_id.and_then(|id| doc.element(id));
    let is_root_element = el.is_some_and(|el| &*el.local_name == "html");
    let is_body = el.is_some_and(|el| &*el.local_name == "body");
    let fixed = style.position == PositionKind::Fixed;
    if let Some(fragment) = fragments.get_mut(frag) {
        fragment.set_visibility_hidden(style.visibility_hidden());
        fragment.set_pointer_events_none(style.pointer_events_none());
        fragment.set_skips_contents(style.skips_contents());
        fragment.set_offset_root(fixed || is_root_element || is_body);
        fragment.set_is_body(is_body);
        fragment.set_fixed_position(fixed);
    }
}

#[cfg(test)]
mod tests {
    use crate::fragment::FragmentPayload;
    use crate::geometry::PhysicalPoint;
    use crate::LayoutEngine;
    use wave_dom::{Document, NodeId};
    use wave_text::TextContext;

    const STYLE: &str = "<style>body,p{margin:0;font:20px/30px monospace}#x{width:400px}\
        .pin{position:sticky;top:10px}.pin .pin{top:20px}</style>";

    fn page(body: &str, sweep: bool) -> (Document, TextContext, LayoutEngine) {
        let mut doc = Document::from_html(&format!("<!doctype html>{STYLE}{body}"));
        doc.resolve_styles();
        let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
        engine.set_record_layout(sweep);
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        (doc, text, engine)
    }

    fn node(doc: &Document, selector: &str) -> NodeId {
        doc.query_selector(doc.root(), selector)
            .expect("valid selector")
            .expect("element found")
    }

    /// The lines or the count of the paragraph fragment that holds the text of `node`.
    fn payload_of(engine: &LayoutEngine, node: NodeId) -> Option<FragmentPayload> {
        let tree = engine.fragments();
        tree.fragments_for_node(node).iter().find_map(|&id| {
            let payload = tree.get(id)?.payload();
            let text = matches!(
                payload,
                FragmentPayload::LineRange { .. } | FragmentPayload::EvictedInline { .. }
            );
            text.then_some(payload)
        })
    }

    const TEXT: &str = "<p id=x>hello <b id=b>bold</b> world</p>";

    #[test]
    fn sweep_text_in_view_gets_the_rects_of_the_old_layout() {
        let (doc, _, sweep) = page(TEXT, true);
        let (old_doc, _, old) = page(TEXT, false);
        let (b, old_b) = (node(&doc, "#b"), node(&old_doc, "#b"));
        let rects = sweep.client_rects(b);
        assert!(rects[0].width > 0.0, "the box of <b> has no room");
        assert_eq!(rects, old.client_rects(old_b));
        let text = doc.links(node(&doc, "#x")).and_then(|l| l.first_child());
        let old_text = old_doc
            .links(node(&old_doc, "#x"))
            .and_then(|l| l.first_child());
        assert_eq!(
            sweep.client_rects(text.expect("text node")),
            old.client_rects(old_text.expect("text node"))
        );
        let point = PhysicalPoint { x: 8.0, y: 2.0 };
        assert_eq!(
            sweep.caret_from_point(&doc, point),
            old.caret_from_point(&old_doc, point)
        );
    }

    #[test]
    fn sweep_text_far_below_the_view_gets_its_lines_when_scrolled_to() {
        let body = format!("<div style='height:5000px'></div>{TEXT}");
        let (doc, mut text, mut sweep) = page(&body, true);
        let x = node(&doc, "#x");
        let evicted = payload_of(&sweep, x);
        assert!(
            matches!(evicted, Some(FragmentPayload::EvictedInline { .. })),
            "{evicted:?}"
        );
        assert!(sweep.set_page_scroll(0.0, 5000.0));
        assert!(sweep.ensure_visible_inline_shaped(&doc, &mut text) > 0);
        let shaped = payload_of(&sweep, x);
        assert!(
            matches!(shaped, Some(FragmentPayload::LineRange { .. })),
            "{shaped:?}"
        );
        let (old_doc, _, old) = page(&body, false);
        let (b, old_b) = (node(&doc, "#b"), node(&old_doc, "#b"));
        assert_eq!(sweep.client_rects(b), old.client_rects(old_b));
    }

    #[test]
    fn sweep_sticky_offsets_come_from_the_style_of_the_record() {
        let body = "<div style='height:400px'></div>\
            <div id=a class=pin><div id=b class=pin>text</div></div>\
            <div style='height:800px'></div>";
        let (doc, _, mut sweep) = page(body, true);
        let (old_doc, _, mut old) = page(body, false);
        for engine in [&mut sweep, &mut old] {
            assert!(engine.set_page_scroll(0.0, 450.0));
        }
        let offset = |engine: &LayoutEngine, selector: &str, doc: &Document| {
            let id = engine.fragments().fragments_for_node(node(doc, selector))[0];
            crate::query::compute_sticky_offset(engine.fragments(), id, engine.scroll())
        };
        let (a, b) = (offset(&sweep, "#a", &doc), offset(&sweep, "#b", &doc));
        assert_ne!(a, PhysicalPoint::default(), "the sticky box did not stick");
        assert_eq!(a, offset(&old, "#a", &old_doc));
        assert_eq!(b, offset(&old, "#b", &old_doc));
    }

    #[test]
    fn sweep_a_thousand_paragraphs_build_boxes_only_near_the_view() {
        let mut body = String::new();
        for index in 0..1000 {
            body.push_str(&format!("<p id=p{index}>text of paragraph {index}</p>"));
        }
        let (doc, mut text, mut sweep) = page(&body, true);
        let (_, _, old) = page(&body, false);
        assert!(old.boxes().len() > 2000, "{} boxes", old.boxes().len());
        let near = sweep.boxes().len();
        assert!(near < 400, "{near} boxes for 1000 paragraphs");
        let middle = node(&doc, "#p500");
        let evicted = payload_of(&sweep, middle);
        assert!(
            matches!(evicted, Some(FragmentPayload::EvictedInline { .. })),
            "{evicted:?}"
        );
        assert!(sweep.set_page_scroll(0.0, 15000.0));
        assert!(sweep.ensure_visible_inline_shaped(&doc, &mut text) > 0);
        let shaped = payload_of(&sweep, middle);
        assert!(
            matches!(shaped, Some(FragmentPayload::LineRange { .. })),
            "{shaped:?}"
        );
        assert!(sweep.boxes().len() > near, "no box was built on demand");
        assert!(sweep.boxes().len() < 400, "{} boxes", sweep.boxes().len());
    }
}
