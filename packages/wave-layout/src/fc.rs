// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Formatting context dispatch and shared mutable layout context.

pub(crate) mod align;
pub(crate) mod anchor;
pub mod block;
pub(crate) mod block_flow;
mod expansion;
pub mod fieldset;
pub(crate) mod file_input;
pub mod flex;
pub mod fragmentation;
pub(crate) mod given_height;
pub mod grid;
pub mod inline;
mod inline_block_baseline;
pub(crate) mod keyword_limits;
pub(crate) mod measure_cache;
pub mod multicol;
mod probe;
pub mod replaced_oof;
pub(crate) mod replay;
pub mod ruby;
mod split_inline;
pub mod table;
pub(crate) mod text_box;
pub(crate) mod text_sizes;
#[cfg(test)]
mod viewport_overflow_tests;
pub(crate) mod waiting;

use wave_dom::Document;
use wave_text::TextContext;

use crate::box_tree::{is_inline_level_box, BoxKind, BoxNode, BoxTree, StyleId};
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate, OuterHeights};
use crate::fragment::{
    Fragment, FragmentInit, FragmentMark, FragmentPayload, FragmentTree, LayoutCache, SubtreeFlags,
};
use crate::geometry::{
    Direction, IntrinsicSizes, LogicalPoint, LogicalRect, PhysicalEdges, PhysicalRect,
    PhysicalSize, WritingMode,
};
use crate::round_grid::LAYOUT_UNIT;
use crate::style_extract::{
    BoxSizing, BoxStyle, DisplayMode, ListStyleType, OverflowMode, PositionKind,
};
use crate::{BoxId, FragmentId, LayoutCacheEntry};
use measure_cache::Question;
use multicol::ColumnTrial;

const MAX_SCRATCH_DEPTH: usize = 16;

/// Tells the key of what a table measures in a cell apart from the one of the intrinsic sizes of
/// the cell. The two have the same constraints.
const CELL_SIZES: u64 = 0x9e37_79b9_7f4a_7c15;
/// Keys of answers that did not read the room around the box.
const FREE_SIZES: u64 = 0xd1b5_4a32_d192_ed03;
const FREE_CELL_SIZES: u64 = 0x94d0_49bb_1331_11eb;
const SYMBOL_MARKER_GAP: f32 = 8.0; // A 7px marker padding plus one.
pub(crate) const DISCLOSURE_MARKER_EM: f32 = 0.66;
pub(crate) const CACHE_FLAG_EVICTED: u32 = 1;
pub(crate) const CACHE_FLAG_SHAPED: u32 = 2;
pub(crate) const CACHE_FLAG_UNRESOLVED_OOF: u32 = 4;
pub(crate) const CACHE_FLAG_SOLID: u32 = 8;

/// How far a pass had got before a layout that its caller may have to take back, because the box
/// turns out to need other constraints.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LayoutMark {
    fragments: FragmentMark,
    copied: usize,
    cached: usize,
    waiting: usize,
}

/// Shared layout pass state threaded through every formatting context.
pub struct LayoutCtx<'a> {
    pub doc: Option<&'a Document>,
    pub boxes: &'a BoxTree,
    pub text: &'a mut TextContext,
    pub fragments: &'a mut FragmentTree,
    pub cache: &'a mut LayoutCache,
    pub prev_fragments: Option<&'a FragmentTree>,
    pub suppress_cache: bool,
    pub(crate) is_trying: bool, // The layout is a trial that can still be the one on the page.
    /// Whether this is for a box that is on the page already. Nothing around the box reads what
    /// comes out, so there is nothing to note.
    pub(crate) is_rerun: bool,
    pub(crate) in_place: Option<Box<block_flow::InPlace>>,
    pub cache_enabled: bool,
    pub invalidate_descendant_cache: bool,
    pub cache_hits: u32,
    pub cache_misses: u32,
    /// Fragments of the last pass and their copies. The cache follows them once, after the pass,
    /// because looking up the entries of each one costs more than the copy.
    pub(crate) copied: Vec<(FragmentId, FragmentId)>,
    pub oof_candidates: Vec<OofCandidate>,
    float_replay: replay::FloatReplay,
    pub first_line_sources:
        rustc_hash::FxHashMap<BoxId, crate::fc::inline::first_line::FirstLineSource>,
    pub last_block_is_solid: bool,
    pub(crate) has_cell_rows: bool,
    pub(crate) inline_scratch: Option<Box<inline::InlineScratch>>,
    flag_scratch: Vec<FragmentId>,
    flex_scratch_pool: Vec<flex::FlexScratch>,
    table_scratch_pool: Vec<table::TableScratch>,
    cell_scratch_pool: Vec<table::CellScratch>,
    /// Anchor names of the box tree, built on the first anchor query of a pass.
    pub(crate) anchors: std::cell::OnceCell<anchor::AnchorMap>,
    /// Own and outer height answers of boxes in this pass, keyed by box id.
    height_memo: std::cell::RefCell<Vec<u8>>,
    pub(crate) column_trial: Option<ColumnTrial>,
    /// How many multi-column boxes are around the box that is laid out now.
    pub(crate) columns_depth: u32,
    /// Whether that layout balanced columns that ask to be filled one after the other.
    pub(crate) ignored_column_fill: bool,
    /// Columns of tables measured or laid out in this pass, by table and inputs.
    pub(crate) table_columns: rustc_hash::FxHashMap<(BoxId, u64), table::Columns>,
    /// Whether the measurement being taken read a size of its space. Sticky until the caller
    /// saves and clears it.
    pub(crate) reads_room: bool,
    /// The inline roots of the freed block being laid out, sorted by box id.
    pub(crate) text_sizes: Box<[text_sizes::InlineSize]>,
}

/// Whether too little stack is left to lay out one more level of boxes. The linker puts the stack
/// at the start of the memory and it grows down, so an address in it is the number of bytes left.
/// V8 has a stack of its own for the calls, which layout fills long before this one of 2 MiB.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn stack_is_low() -> bool {
    const RESERVE: usize = 1648 * 1024;
    let marker = 0u8;
    (std::hint::black_box(&raw const marker) as usize) < RESERVE
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn stack_is_low() -> bool {
    false
}

/// Resolve a deferred transform and store the transform and perspective of a fragment.
#[cold]
#[inline(never)]
fn apply_transform_style_flags(
    fragments: &mut FragmentTree,
    style: &BoxStyle,
    frag_id: FragmentId,
) {
    if style.display.is_ruby_part() {
        if style.has_transform() {
            if let Some(fragment) = fragments.get(frag_id) {
                style.resolve_deferred_transform(
                    fragment.border_rect.width,
                    fragment.border_rect.height,
                );
            }
        }
        return;
    }
    if style.has_transform() {
        if let Some(fragment) = fragments.get(frag_id) {
            style.resolve_deferred_transform(
                fragment.border_rect.width,
                fragment.border_rect.height,
            );
        }
        let origin = style.transform_origin_pct();
        fragments.set_transform(frag_id, style.transform(), origin);
        fragments.set_perspective_transform(frag_id, style.transform_perspective(), origin);
        return;
    }
    if fragments.has_transforms() {
        fragments.set_transform(frag_id, None, [0.5, 0.5]);
    }
    if fragments.has_perspective() {
        fragments.set_perspective_transform(frag_id, None, [0.5, 0.5]);
    }
}

impl<'a> LayoutCtx<'a> {
    /// Construct a layout context over an existing box tree and arenas.
    pub fn new(
        doc: Option<&'a Document>,
        boxes: &'a BoxTree,
        text: &'a mut TextContext,
        fragments: &'a mut FragmentTree,
        cache: &'a mut LayoutCache,
    ) -> Self {
        Self {
            doc,
            boxes,
            text,
            fragments,
            cache,
            prev_fragments: None,
            suppress_cache: false,
            is_trying: false,
            is_rerun: false,
            in_place: None,
            cache_enabled: true,
            invalidate_descendant_cache: false,
            cache_hits: 0,
            cache_misses: 0,
            copied: Vec::new(),
            oof_candidates: Vec::new(),
            float_replay: replay::FloatReplay::default(),
            first_line_sources: rustc_hash::FxHashMap::default(),
            last_block_is_solid: false,
            has_cell_rows: false,
            inline_scratch: None,
            flag_scratch: Vec::new(),
            flex_scratch_pool: Vec::new(),
            table_scratch_pool: Vec::new(),
            cell_scratch_pool: Vec::new(),
            anchors: std::cell::OnceCell::new(),
            height_memo: std::cell::RefCell::new(Vec::new()),
            column_trial: None,
            columns_depth: 0,
            ignored_column_fill: false,
            table_columns: rustc_hash::FxHashMap::default(),
            reads_room: false,
            text_sizes: Box::default(),
        }
    }

    /// Attach the previous fragment tree for incremental subtree reuse.
    pub fn with_prev_fragments(mut self, prev: &'a FragmentTree) -> Self {
        self.prev_fragments = Some(prev);
        self
    }

    pub(crate) fn mark(&mut self) -> LayoutMark {
        LayoutMark {
            fragments: self.fragments.mark(),
            copied: self.copied.len(),
            cached: self.cache.mark(),
            waiting: self.oof_candidates.len(),
        }
    }

    /// Free the fragments of all layouts since `mark`, and forget everything that names one. Other
    /// boxes get their ids next.
    pub(crate) fn take_back(&mut self, mark: LayoutMark) {
        for (from, _) in &self.copied[mark.copied..] {
            if let Some(copied) = self.prev_fragments.and_then(|prev| prev.get(*from)) {
                self.cache.measures.lose_requests(copied.box_id);
            }
        }
        self.free_since(mark);
    }

    fn has_sticky_since(&self, mark: LayoutMark) -> bool {
        self.fragments.has_sticky_since(mark.fragments)
    }

    fn free_since(&mut self, mark: LayoutMark) {
        for fragment in self.cache.fragments_since(mark.cached) {
            self.note_layout(fragment);
        }
        self.cache.take_back(mark.cached);
        self.copied.truncate(mark.copied);
        self.oof_candidates.truncate(mark.waiting);
        self.fragments.rollback(mark.fragments);
    }

    /// Borrow a cleared flex scratch set from the pool, or allocate a fresh one.
    pub(crate) fn take_flex_scratch(&mut self) -> flex::FlexScratch {
        let mut scratch = self.flex_scratch_pool.pop().unwrap_or_default();
        scratch.clear();
        scratch
    }

    /// Return a flex scratch set to the pool up to the depth cap.
    pub(crate) fn return_flex_scratch(&mut self, scratch: flex::FlexScratch) {
        if self.flex_scratch_pool.len() < MAX_SCRATCH_DEPTH {
            self.flex_scratch_pool.push(scratch);
        }
    }

    /// Borrow a cleared table scratch set from the pool, or allocate a fresh one.
    pub(crate) fn take_table_scratch(&mut self) -> table::TableScratch {
        let mut scratch = self.table_scratch_pool.pop().unwrap_or_default();
        scratch.clear();
        scratch
    }

    /// Return a table scratch set to the pool up to the depth cap.
    pub(crate) fn return_table_scratch(&mut self, scratch: table::TableScratch) {
        if self.table_scratch_pool.len() < MAX_SCRATCH_DEPTH {
            self.table_scratch_pool.push(scratch);
        }
    }

    /// Borrow a cleared cell scratch set from the pool, or allocate a fresh one.
    pub(crate) fn take_cell_scratch(&mut self) -> table::CellScratch {
        let mut scratch = self.cell_scratch_pool.pop().unwrap_or_default();
        scratch.clear();
        scratch
    }

    /// Return a cell scratch set to the pool up to the depth cap.
    pub(crate) fn return_cell_scratch(&mut self, scratch: table::CellScratch) {
        if self.cell_scratch_pool.len() < MAX_SCRATCH_DEPTH {
            self.cell_scratch_pool.push(scratch);
        }
    }

    /// Intrinsic sizes that resolve the preferred inline size `value` of the box itself. A
    /// `calc-size()` needs them without its own effect. Out of line to keep recursive frames small.
    #[inline(never)]
    pub(crate) fn measure_for_width(
        &mut self,
        box_id: BoxId,
        space: &ConstraintSpace,
        value: crate::style_extract::LengthPctAuto,
    ) -> IntrinsicSizes {
        if !matches!(value, crate::style_extract::LengthPctAuto::CalcSize { .. }) {
            return self.measure_intrinsic(box_id, space);
        }
        let mut space = space.clone();
        space.ignore_preferred_inline = true;
        self.measure_intrinsic(box_id, &space)
    }

    fn cache_hash(&self, box_id: BoxId, style_id: StyleId, space: &ConstraintSpace) -> u64 {
        self.cache_hash_of(box_id, style_id, self.boxes.get(box_id), space)
    }

    /// The cache key of a box whose node the caller already holds.
    fn cache_hash_of(
        &self,
        box_id: BoxId,
        style_id: StyleId,
        node: Option<&BoxNode>,
        space: &ConstraintSpace,
    ) -> u64 {
        let style_hash = self.boxes.style_hash(style_id);
        let first_line_hash = self.first_line_hash(box_id);
        let space_hash = space.layout_cache_hash(self.outer_heights_of(node, space));
        combine_cache_hash(combine_cache_hash(space_hash, style_hash), first_line_hash)
    }

    fn first_line_hash(&self, box_id: BoxId) -> u64 {
        if self.first_line_sources.is_empty() {
            return 0;
        }
        self.first_line_sources.get(&box_id).map_or(0, |source| {
            (source.pseudo_box.raw() as u64) ^ (&*source.style as *const _ as usize as u64)
        })
    }

    /// Lines of vertical text are as long as the room below them, and in quirks mode heights go
    /// through any box. Otherwise a block only passes on a height that it has itself.
    fn outer_heights_of(&self, node: Option<&BoxNode>, space: &ConstraintSpace) -> OuterHeights {
        if self.reads_free_height(space) {
            return OuterHeights::All;
        }
        let is_plain_block = node.is_some_and(|node| {
            let style = self.boxes.style_by_id(node.style_id);
            node.kind == BoxKind::Block && !given_height::follows_container(style)
        });
        if is_plain_block && !space.definite_block {
            OuterHeights::None
        } else {
            OuterHeights::Percentages
        }
    }

    /// A key for an answer that did not read the room around the box. Only what the measurement
    /// still depends on goes in: style, writing mode, direction, quirks and cell borders.
    fn room_free_hash(&self, box_id: BoxId, style_id: StyleId, space: &ConstraintSpace) -> u64 {
        let style_hash = self.boxes.style_hash(style_id);
        let first_line_hash = self.first_line_hash(box_id);
        let mut bits = (space.writing_mode as u8 as u64)
            | ((space.direction as u8 as u64) << 8)
            | ((space.quirks_mode as u64) << 16)
            | ((space.ignore_preferred_inline as u64) << 17);
        if let Some(border) = space.border_override {
            bits = combine_cache_hash(bits, 1);
            for (i, value) in border.iter().enumerate() {
                bits = combine_cache_hash(bits, value.to_bits() as u64 ^ i as u64);
            }
        }
        let hash = combine_cache_hash(style_hash, first_line_hash);
        combine_cache_hash(hash, bits)
    }

    /// Compute intrinsic min/max-content inline sizes for `box_id`.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn measure_intrinsic(&mut self, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        let Some(node) = self.boxes.get(box_id) else {
            return IntrinsicSizes::default();
        };
        if matches!(node.kind, BoxKind::Text | BoxKind::Replaced) {
            return self.measure_intrinsic_uncached(box_id, space);
        }
        self.measure_cached(box_id, space, false, Self::measure_intrinsic_limited)
    }

    /// Measure the content of a table cell. Every layout of the table does that again, but an edit
    /// in the cell compares its new content with what the last one found.
    pub(crate) fn measure_cell(&mut self, id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        self.measure_cached(id, space, true, table::measure_cell_content)
    }

    /// Look up an intrinsic answer, measure it on a miss, and note what it read. A cell keeps its
    /// sizes apart from the box's own and never applies keyword limits.
    fn measure_cached(
        &mut self,
        id: BoxId,
        space: &ConstraintSpace,
        cell: bool,
        measure: fn(&mut Self, BoxId, &ConstraintSpace) -> IntrinsicSizes,
    ) -> IntrinsicSizes {
        if stack_is_low() {
            return IntrinsicSizes::default();
        }
        let Some(style_id) = self.boxes.get(id).map(|node| node.style_id) else {
            return IntrinsicSizes::default();
        };
        let free_salt = if cell { FREE_CELL_SIZES } else { FREE_SIZES };
        let free_hash = self.room_free_hash(id, style_id, space) ^ free_salt;
        if let Some(sizes) = self.cache.measures.get_intrinsic(id, free_hash) {
            return sizes;
        }
        let full_salt = if cell { CELL_SIZES } else { 0 };
        let hash = self.cache_hash(id, style_id, space) ^ full_salt;
        if let Some(sizes) = self.cache.measures.get_intrinsic(id, hash) {
            // Only an answer that read the room is kept under this key.
            self.reads_room = true;
            return sizes;
        }
        #[cfg(test)]
        {
            if !cell {
                self.cache.measures.misses += 1;
            }
        }
        let saved = self.reads_room;
        self.reads_room = false;
        let sizes = measure(self, id, space);
        let read = self.reads_room;
        self.reads_room = saved || read;
        let key = if read { hash } else { free_hash };
        let question = if cell {
            Question::CellSizes(key)
        } else {
            Question::Sizes(key)
        };
        self.note_sizes(id, question, space, sizes);
        sizes
    }

    fn measure_intrinsic_limited(&mut self, id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        let sizes = self.measure_intrinsic_uncached(id, space);
        self.limit_sizes(id, space, sizes)
    }

    fn note_sizes(
        &mut self,
        id: BoxId,
        question: Question,
        space: &ConstraintSpace,
        sizes: IntrinsicSizes,
    ) {
        if let Question::Sizes(hash) | Question::CellSizes(hash) = question {
            self.cache.measures.insert_intrinsic(id, hash, sizes);
        }
        self.cache.measures.note(id, question, space);
    }

    /// Note what a text looked like in a layout that is not going to be on the page. What is around
    /// it has read that, and an edit has to come to the same.
    fn note_layout(&mut self, id: FragmentId) {
        let (Some(fragment), Some(look)) = (self.fragments.get(id), self.fragments.look_of(id))
        else {
            return;
        };
        let box_id = fragment.box_id;
        let Some(layout) = self.fragments.evicted_layout(id) else {
            self.cache.measures.lose_requests(box_id);
            return;
        };
        self.cache
            .measures
            .note(box_id, Question::Layout(Box::new(look)), &layout.space);
    }

    /// Measure `box_id` without consulting the cross-pass measurement cache.
    #[inline(never)]
    fn measure_intrinsic_uncached(
        &mut self,
        box_id: BoxId,
        space: &ConstraintSpace,
    ) -> IntrinsicSizes {
        let Some(node) = self.boxes.get(box_id) else {
            return IntrinsicSizes::default();
        };
        let kind = node.kind;
        self.reads_room |= matches!(
            kind,
            BoxKind::Ruby
                | BoxKind::Flex
                | BoxKind::Grid
                | BoxKind::Table
                | BoxKind::AnonymousTableWrapper
                | BoxKind::Replaced
        );
        match kind {
            BoxKind::Block
            | BoxKind::AnonymousBlock
            | BoxKind::InlineBlock
            | BoxKind::TableCell
            | BoxKind::TableCaption
            | BoxKind::TableRow
            | BoxKind::TableRowGroup
            | BoxKind::TableHeaderGroup
            | BoxKind::TableFooterGroup => {
                if self.has_only_inline_children(box_id) {
                    inline::measure_inline(self, box_id, space)
                } else {
                    block::measure_block(self, box_id, space)
                }
            }
            BoxKind::Inline | BoxKind::Text => inline::measure_inline(self, box_id, space),
            BoxKind::Ruby => ruby::measure_ruby(self, box_id, space),
            BoxKind::Flex => flex::measure_flex(self, box_id, space),
            BoxKind::Grid => grid::measure_grid(self, box_id, space),
            BoxKind::Table | BoxKind::AnonymousTableWrapper => {
                table::measure_table(self, box_id, space)
            }
            BoxKind::TableColumn | BoxKind::TableColumnGroup => IntrinsicSizes::default(),
            BoxKind::Replaced => replaced_oof::measure_replaced(self, box_id, space),
        }
    }

    /// Lay out `box_id` within `space` and return its allocated fragment id.
    pub fn layout_child(
        &mut self,
        box_id: BoxId,
        space: &ConstraintSpace,
        exclusions: &mut ExclusionSpace,
    ) -> FragmentId {
        if stack_is_low() {
            return self.alloc_empty_fragment(box_id);
        }
        let Some(node) = self.boxes.get(box_id) else {
            return self.alloc_empty_fragment(box_id);
        };
        let (kind, node_id, style_id, parent) =
            (node.kind, node.node_id, node.style_id, node.parent);
        let exclusions_before = exclusions.len();
        let clear_of_floats = exclusions.ends_above(space.fragmentainer_offset);
        let cache_hash = self.cache_hash_of(box_id, style_id, Some(node), space);
        if let Some(kept) = self.kept_child(box_id, cache_hash, space) {
            return kept;
        }
        self.note_trial(box_id, style_id, space);
        let style_changed = self.cache_enabled && self.box_style_changed(node_id);
        let invalidate_descendants = self.invalidate_descendant_cache || style_changed;
        let clean = clear_of_floats
            && self.cache_enabled
            && !invalidate_descendants
            && !self.is_moved_by_ruby(box_id)
            && self.doc.is_some_and(|doc| self.is_clean(doc, box_id));
        if clean {
            if let Some(root) = self.try_cache_hit(box_id, cache_hash, space) {
                return root;
            }
            if self.prev_fragments.is_some() {
                self.cache_misses += 1;
            }
        }
        #[cfg(test)]
        LAID_OUT.with(|count| count.set(count.get() + 1));
        let oof_mark = self.oof_candidates.len();
        let prev_invalidate = self.invalidate_descendant_cache;
        self.invalidate_descendant_cache = invalidate_descendants;
        self.last_block_is_solid = false;
        let frag_id = match kind {
            BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::InlineBlock => {
                self.layout_block_like(box_id, kind, space, exclusions)
            }
            BoxKind::Inline | BoxKind::Text => {
                self.layout_inline_dispatch(box_id, kind, space, exclusions)
            }
            BoxKind::Flex => flex::layout_flex(self, box_id, space),
            BoxKind::Ruby
            | BoxKind::Grid
            | BoxKind::Table
            | BoxKind::AnonymousTableWrapper
            | BoxKind::TableRowGroup
            | BoxKind::TableHeaderGroup
            | BoxKind::TableFooterGroup
            | BoxKind::TableRow
            | BoxKind::TableCell
            | BoxKind::TableCaption
            | BoxKind::TableColumn
            | BoxKind::TableColumnGroup
            | BoxKind::Replaced => self.layout_cold_fc(box_id, kind, space, exclusions),
        };
        let block_solid =
            matches!(kind, BoxKind::Block | BoxKind::AnonymousBlock) && self.last_block_is_solid;
        if let Some(node) = self.boxes.split_block_node(box_id) {
            self.fragments.register_split_block(node, frag_id);
        }
        if self.oof_candidates.len() > oof_mark {
            self.finish_oof(box_id, kind, style_id, parent, frag_id, oof_mark, space);
        }
        if matches!(kind, BoxKind::Block | BoxKind::InlineBlock) {
            let style = self.boxes.style_by_id(style_id);
            let has_outside_list_marker = (kind == BoxKind::Block
                && style.display == DisplayMode::ListItem)
                || (kind == BoxKind::InlineBlock && style.is_inline_list_item());
            if has_outside_list_marker {
                self.layout_outside_marker(box_id, frag_id, space);
            }
        }
        // The boxes placed since then have set it for themselves.
        self.last_block_is_solid = block_solid;
        self.apply_style_flags_of(style_id, node_id, kind, frag_id);
        if self.fragments.has_evicted() {
            self.keep_evicted_columns(frag_id, space);
        }
        let added_uncontained_floats = exclusions.len() > exclusions_before;
        self.finish_child_cache(
            box_id,
            frag_id,
            cache_hash,
            clear_of_floats,
            added_uncontained_floats,
            block_solid,
            oof_mark,
        );
        self.invalidate_descendant_cache = prev_invalidate;
        frag_id
    }

    /// Lay out a block-like box, through inline layout when its children are all inline.
    fn layout_block_like(
        &mut self,
        box_id: BoxId,
        kind: BoxKind,
        space: &ConstraintSpace,
        exclusions: &mut ExclusionSpace,
    ) -> FragmentId {
        if self.has_only_inline_children(box_id) {
            self.layout_inline_dispatch(box_id, kind, space, exclusions)
        } else {
            block::layout_block(self, box_id, space, exclusions)
        }
    }

    /// Rare formatting contexts and table parts, kept out of the hot dispatch.
    #[cold]
    #[inline(never)]
    fn layout_cold_fc(
        &mut self,
        box_id: BoxId,
        kind: BoxKind,
        space: &ConstraintSpace,
        exclusions: &mut ExclusionSpace,
    ) -> FragmentId {
        match kind {
            BoxKind::Ruby => ruby::layout_ruby(self, box_id, space),
            BoxKind::Grid => grid::layout_grid(self, box_id, space),
            BoxKind::Table | BoxKind::AnonymousTableWrapper => {
                table::layout_table(self, box_id, space)
            }
            BoxKind::TableColumn | BoxKind::TableColumnGroup => self.alloc_empty_fragment(box_id),
            BoxKind::Replaced => replaced_oof::layout_replaced(self, box_id, space),
            BoxKind::TableRowGroup
            | BoxKind::TableHeaderGroup
            | BoxKind::TableFooterGroup
            | BoxKind::TableRow
            | BoxKind::TableCell
            | BoxKind::TableCaption
            | BoxKind::Block
            | BoxKind::AnonymousBlock
            | BoxKind::InlineBlock => self.layout_block_like(box_id, kind, space, exclusions),
            BoxKind::Inline | BoxKind::Text => {
                self.layout_inline_dispatch(box_id, kind, space, exclusions)
            }
            BoxKind::Flex => flex::layout_flex(self, box_id, space),
        }
    }

    /// Place the out-of-flow boxes that this layout started, once its fragment is known.
    #[cold]
    #[inline(never)]
    fn finish_oof(
        &mut self,
        box_id: BoxId,
        kind: BoxKind,
        style_id: StyleId,
        parent: Option<BoxId>,
        frag_id: FragmentId,
        mark: usize,
        space: &ConstraintSpace,
    ) {
        for candidate in &mut self.oof_candidates[mark..] {
            candidate.origin.get_or_insert(frag_id);
        }
        if self.boxes.has_split_inlines() && self.oof_candidates.len() > mark {
            self.resolve_split_inline_oofs(box_id, frag_id, mark, space);
        }
        let is_cb = {
            let style = self.boxes.style_by_id(style_id);
            let is_split_block = self.boxes.split_block_node(box_id).is_some();
            (style.is_abs_cb() && !is_split_block) || parent.is_none()
        };
        // A positioned cell places its out-of-flow boxes once the row has given it its size.
        if is_cb && kind != BoxKind::TableCell && self.oof_candidates.len() > mark {
            self.resolve_oof_for_cb(box_id, frag_id, mark, space);
        }
    }

    /// Keep the space of columns whose text was evicted.
    #[cold]
    #[inline(never)]
    fn keep_evicted_columns(&mut self, frag_id: FragmentId, space: &ConstraintSpace) {
        let payload = self.fragments.get(frag_id).map(Fragment::payload);
        if matches!(payload, Some(FragmentPayload::Columns(_))) {
            self.fragments.keep_evicted_layout(frag_id, space, 0.0);
        }
    }

    /// Note the layout in the cache, or drop what it read when it cannot be reused.
    #[inline(never)]
    fn finish_child_cache(
        &mut self,
        box_id: BoxId,
        frag_id: FragmentId,
        cache_hash: u64,
        clear_of_floats: bool,
        added_uncontained_floats: bool,
        block_solid: bool,
        oof_mark: usize,
    ) {
        if self.cache_enabled
            && !self.suppress_cache
            && clear_of_floats
            && !self.fragments.has_subgrid_baselines(frag_id)
        {
            let mut flags = self.flags_of_layout(box_id, frag_id);
            if added_uncontained_floats {
                flags |= SubtreeFlags::CONTAINS_UNCONTAINED_FLOAT;
            }
            if self.oof_candidates.len() > oof_mark {
                flags |= CACHE_FLAG_UNRESOLVED_OOF;
            }
            if block_solid {
                flags |= CACHE_FLAG_SOLID;
            }
            if let Some(first) = self.cache.other_fragment(box_id, cache_hash) {
                self.note_layout(first);
            }
            // The container keeps what it found in a trial. If the box gets another layout later,
            // nothing on the page tells what that was.
            if self.is_trying && !self.is_rerun {
                self.note_layout(frag_id);
            }
            let (width, height) = self.fragments.get(frag_id).map_or((0.0, 0.0), |fragment| {
                (fragment.border_rect.width, fragment.border_rect.height)
            });
            self.cache.insert(
                box_id,
                LayoutCacheEntry {
                    constraint_hash: cache_hash,
                    width,
                    height,
                    flags,
                    prev_frag_id: Some(frag_id),
                },
            );
        } else if self.suppress_cache && !self.is_rerun {
            self.note_layout(frag_id);
        } else if !self.suppress_cache && self.fragments.look_of(frag_id).is_some() {
            // The next layout of this text in the same pass would not know that there was one.
            // Floats beside the text decide about it, which no question covers either.
            self.cache.measures.lose_requests(box_id);
        }
    }

    /// Whether the box is a ruby column or a part of one. The line around a column narrows it and
    /// moves its parts after their layout, so an old fragment is not what a new layout starts from.
    fn is_moved_by_ruby(&self, box_id: BoxId) -> bool {
        if !self.boxes.has_ruby() {
            return false;
        }
        let is_column = |id: BoxId| {
            self.boxes
                .get(id)
                .is_some_and(|node| node.kind == BoxKind::Ruby)
        };
        let parent = self.boxes.get(box_id).and_then(|node| node.parent);
        is_column(box_id) || parent.is_some_and(is_column)
    }

    /// Whether nothing in the box needs layout. A box without a node of its own is as clean as
    /// the boxes in it.
    fn is_clean(&self, doc: &wave_dom::Document, box_id: BoxId) -> bool {
        match self.boxes.get(box_id).and_then(|node| node.node_id) {
            Some(node) => !doc.is_layout_dirty(node) && !doc.has_dirty_layout_descendants(node),
            None => self
                .boxes
                .children(box_id)
                .all(|child| self.is_clean(doc, child)),
        }
    }

    fn try_cache_hit(
        &mut self,
        box_id: BoxId,
        cache_hash: u64,
        space: &ConstraintSpace,
    ) -> Option<FragmentId> {
        let prev = self.prev_fragments?;
        let entry = self.cache.lookup(box_id, cache_hash)?;
        self.try_reuse_cached(prev, entry, space)
    }

    fn box_style_changed(&self, node_id: Option<wave_dom::NodeId>) -> bool {
        let (Some(node), Some(doc)) = (node_id, self.doc) else {
            return false;
        };
        // A node that still waits for a restyle keeps its old style here. While a stylesheet loads
        // nothing is restyled, and such a mark on the root would lay out all of the page each time.
        doc.is_layout_dirty(node)
    }

    fn layout_inline_dispatch(
        &mut self,
        box_id: BoxId,
        kind: BoxKind,
        space: &ConstraintSpace,
        exclusions: &mut ExclusionSpace,
    ) -> FragmentId {
        let establishes = self
            .boxes
            .get(box_id)
            .is_some_and(|node| inline_establishes_bfc(self.boxes.style_by_id(node.style_id)))
            || (!matches!(kind, BoxKind::Inline | BoxKind::Text)
                && fieldset::is_fieldset(self, box_id));
        if !establishes {
            return inline::layout_inline(self, box_id, space, exclusions);
        }
        self.layout_inline_bfc(box_id, space)
    }

    /// Lay out an inline container that establishes its own formatting context.
    #[cold]
    #[inline(never)]
    fn layout_inline_bfc(&mut self, box_id: BoxId, space: &ConstraintSpace) -> FragmentId {
        let mut local_exclusions = ExclusionSpace::new();
        let mut local_space = space.clone();
        local_space.bfc_inline_offset = 0.0;
        local_space.set_fragmentainer_offset(0.0);
        local_space.is_new_bfc = true;
        inline::layout_inline(self, box_id, &local_space, &mut local_exclusions)
    }

    #[inline(never)]
    fn try_reuse_cached(
        &mut self,
        prev: &FragmentTree,
        entry: LayoutCacheEntry,
        space: &ConstraintSpace,
    ) -> Option<FragmentId> {
        let prev_id = entry.prev_frag_id?;
        let evicted_in_band = entry.flags & CACHE_FLAG_EVICTED != 0
            && space.keeps_inline_block(space.abs_block_y, entry.height)
            && has_evicted_in_band(prev, prev_id, space);
        if evicted_in_band
            || !is_as_laid_out(prev, prev_id, &entry)
            || !self.can_replay(prev, prev_id, entry.flags)
        {
            return None;
        }
        let mark = self.fragments.mark();
        let Some((root, copied)) = self.fragments.copy_subtree_from(prev, prev_id) else {
            self.fragments.release();
            return None;
        };
        if !self.replay(root, entry.flags, &copied) {
            self.fragments.rollback(mark);
            self.fragments.release();
            return None;
        }
        if self.suppress_cache || self.is_trying {
            let box_id = prev.get(prev_id).map(|fragment| fragment.box_id);
            self.cache.note_trial_copy(box_id, entry.constraint_hash);
        }
        // The copy that a probe makes is thrown away, so the entries keep the old fragments. If a
        // trial does not stay either, its copies are forgotten with it.
        if !self.suppress_cache {
            self.copied.extend(copied);
        }
        self.last_block_is_solid = entry.flags & CACHE_FLAG_SOLID != 0;
        self.cache_hits += 1;
        self.fragments.release();
        Some(root)
    }

    #[inline(never)]
    fn apply_style_flags_of(
        &mut self,
        style_id: StyleId,
        node_id: Option<wave_dom::NodeId>,
        kind: BoxKind,
        frag_id: FragmentId,
    ) {
        let style: &BoxStyle = self.boxes.style_by_id(style_id);
        apply_transform_style_flags(self.fragments, style, frag_id);
        let element_name = node_id
            .zip(self.doc)
            .and_then(|(node_id, doc)| doc.element(node_id).map(|el| &**doc.tag_name(el)));
        let is_body = element_name == Some("body");
        let fixed = style.position == PositionKind::Fixed;
        let offset_root = fixed || is_body || element_name == Some("html");
        let table_part = matches!(
            kind,
            BoxKind::TableCell | BoxKind::Table | BoxKind::TableRow
        );
        let inline_level = is_inline_level_box(kind, style.display);
        if let Some(fragment) = self.fragments.get_mut(frag_id) {
            fragment.set_visibility_hidden(style.visibility_hidden());
            fragment.set_pointer_events_none(style.pointer_events_none());
            fragment.set_skips_contents(style.skips_contents());
            fragment.set_offset_root(offset_root);
            fragment.set_is_body(is_body);
            fragment.set_table_part(table_part);
            fragment.set_fixed_position(fixed);
            fragment.set_inline_level(inline_level);
        }
    }

    /// What to check before the layout of `root` is reused. A float in it only matters if it grew
    /// the exclusions around it, which the caller knows. This also keeps the boxes that wait.
    fn subtree_flags(&mut self, root: FragmentId) -> u32 {
        self.keep_pending(root);
        let mut flags = 0u32;
        self.flag_scratch.clear();
        self.flag_scratch.push(root);
        while let Some(id) = self.flag_scratch.pop() {
            #[cfg(test)]
            crate::fragment_visits::visit();
            let Some(fragment) = self.fragments.get(id) else {
                continue;
            };
            match fragment.payload() {
                FragmentPayload::EvictedInline { .. } => flags |= CACHE_FLAG_EVICTED,
                FragmentPayload::LineRange { .. } => flags |= CACHE_FLAG_SHAPED,
                FragmentPayload::Sticky(_) => flags |= SubtreeFlags::CONTAINS_STICKY,
                _ => {}
            }
            if fragment.is_freed_block() {
                flags |= CACHE_FLAG_EVICTED;
            }
            for child_id in self.fragments.children(id) {
                self.flag_scratch.push(child_id);
            }
        }
        flags
    }

    /// Take the candidates past `mark` that a containing block resolves, in one pass because a
    /// removal per box would shift the rest of the queue each time.
    pub(crate) fn take_oof_candidates(
        &mut self,
        mark: usize,
        is_fixed_cb: bool,
    ) -> Vec<OofCandidate> {
        let (owned, kept): (Vec<_>, Vec<_>) = self
            .oof_candidates
            .drain(mark..)
            .partition(|candidate| is_fixed_cb || !candidate.is_fixed);
        self.oof_candidates.extend(kept);
        owned
    }

    #[cold]
    #[inline(never)]
    fn resolve_oof_for_cb(
        &mut self,
        box_id: BoxId,
        cb_frag: FragmentId,
        oof_mark: usize,
        space: &ConstraintSpace,
    ) {
        let is_root = self.boxes.get(box_id).is_some_and(|b| b.parent.is_none());
        let is_fixed_cb = is_root || self.boxes.style(box_id).is_some_and(|s| s.is_fixed_cb());
        let owned = self.take_oof_candidates(oof_mark, is_fixed_cb);
        if owned.is_empty() {
            return;
        }
        let Some(fragment) = self.fragments.get(cb_frag) else {
            return;
        };
        let border = fragment.border(self.fragments);
        let padding = fragment.padding_rect(self.fragments);
        let cb_padding_rect = PhysicalRect {
            x: border.left,
            y: border.top,
            width: padding.width,
            height: padding.height,
        };
        let viewport = match self.doc {
            Some(doc) => PhysicalSize {
                width: doc.viewport().width,
                height: doc.viewport().height,
            },
            None => PhysicalSize {
                width: space.available.inline,
                height: space.available.block,
            },
        };
        replaced_oof::layout_oof_candidates(self, cb_frag, cb_padding_rect, viewport, owned);
    }

    /// The item lays its marker out after its own content, because the marker follows the first
    /// line; keeping it out of the out-of-flow candidates lets a clean item be reused whole.
    #[cold]
    #[inline(never)]
    fn layout_outside_marker(
        &mut self,
        item: BoxId,
        item_frag: FragmentId,
        space: &ConstraintSpace,
    ) {
        let boxes = self.boxes;
        let Some(marker) = self.outside_marker(item) else {
            return;
        };
        let (Some(item_style), Some(style)) = (boxes.style(item), boxes.style(marker)) else {
            return;
        };
        let Some(item_fragment) = self.fragments.get(item_frag) else {
            return;
        };
        let (mode, direction) = (item_style.writing_mode, item_style.direction);
        let container = item_fragment.border_size();
        let content = content_origin(item_fragment, self.fragments, mode, direction);
        let line = self.first_marker_line(item_frag, mode, direction);
        let mut marker_space = ConstraintSpace::for_viewport(
            container.width,
            container.height,
            mode,
            style.direction,
            space.quirks_mode,
        );
        let inline_size = self.measure_intrinsic(marker, &marker_space).max_content;
        marker_space.used_inline = Some(inline_size);
        let frag = self.layout_child(marker, &marker_space, &mut ExclusionSpace::new());
        let image = self.marker_image(marker);
        let own_baseline = match image {
            Some((above, _)) => Some(above),
            None => self
                .first_marker_line(frag, mode, direction)
                .map(|line| line.baseline),
        };
        let lead = match (image, line) {
            (Some((above, _)), None) => self.marker_strut(marker).ascent - above,
            _ => 0.0,
        };
        let gap = self.fragments.get(frag).map_or(0.0, |fragment| {
            let margin = fragment.margin(self.fragments);
            margin.to_logical(mode, direction).inline_end
        });
        let edge = line.map_or(content.inline, |line| content.inline.max(line.float_edge));
        let inline = match symbol_marker_box(style, &self.text.fonts) {
            Some((distance, width)) => edge - distance + (width - inline_size) * 0.5,
            None => edge - gap - inline_size,
        };
        let Some(fragment) = self.fragments.get_mut(frag) else {
            return;
        };
        let origin = LogicalPoint {
            inline,
            block: content.block + lead,
        };
        let size = fragment.border_size().to_logical(mode);
        let placed = LogicalRect { origin, size }.to_physical(container, mode, direction);
        fragment.border_rect.x = placed.x;
        fragment.border_rect.y = placed.y;
        if let (Some(line), Some(own_baseline)) = (line, own_baseline) {
            let block = line.baseline - own_baseline;
            if mode.is_vertical() {
                fragment.border_rect.x = block;
            } else {
                fragment.border_rect.y = block;
            }
        }
        self.fragments.prepend_child(item_frag, frag);
    }

    fn outside_marker(&self, item: BoxId) -> Option<BoxId> {
        let boxes = self.boxes;
        boxes
            .children(item)
            .find(|&id| boxes.get(id).is_some_and(BoxNode::is_outside_marker))
    }

    /// The outside marker that takes part in the first line of `item`. Terminal rows all have the
    /// height of a cell, so there a marker must not change the height of its item.
    fn line_marker(&self, item: BoxId) -> Option<BoxId> {
        let node = self.boxes.get(item)?;
        let display = self.boxes.style_by_id(node.style_id).display;
        let is_item = node.kind == BoxKind::Block && display == DisplayMode::ListItem;
        if self.has_cell_rows || !is_item {
            return None;
        }
        self.outside_marker(item)
    }

    /// Whether lines of `marker` and `other` have the same strut, so that the marker fits without
    /// being measured. Most markers inherit their font and line height, and lists are common.
    fn shares_strut(&self, marker: BoxId, other: BoxId) -> bool {
        let (Some(a), Some(b)) = (self.boxes.style(marker), self.boxes.style(other)) else {
            return false;
        };
        let node = self.boxes.get(marker);
        if node.is_some_and(BoxNode::is_marker_image) {
            return false;
        }
        a.font_size == b.font_size
            && a.line_height == b.line_height
            && a.font_weight == b.font_weight
            && a.font_style == b.font_style
            && a.font_stretch() == b.font_stretch()
            && a.generic_family == b.generic_family
            && a.font_families == b.font_families
    }

    /// Measure the line box of `marker` from its own font and line height. Fallback fonts do not
    /// count: finding them takes a layout of the marker, which no item should have to wait for.
    fn marker_strut(&self, marker: BoxId) -> MarkerStrut {
        #[cfg(test)]
        MARKER_STRUTS.with(|count| count.set(count.get() + 1));
        let Some(style) = self.boxes.style(marker) else {
            return MarkerStrut::default();
        };
        let (ascent, _, size) = inline::style_metrics(&self.text.fonts, style);
        let ascent = if style.writing_mode.is_vertical() {
            size * 0.5
        } else {
            ascent
        };
        let Some((above, image)) = self.marker_image(marker) else {
            return MarkerStrut { ascent, size };
        };
        let below = (size - ascent).max(image - above);
        let ascent = ascent.max(above);
        MarkerStrut {
            ascent,
            size: ascent + below,
        }
    }

    /// Height of the line that `marker` makes when the item has no other: as high over the
    /// baseline as the taller of marker and item, and as far under it as the item.
    pub(crate) fn marker_line_size(&self, marker: BoxId) -> f32 {
        let strut = self.marker_strut(marker);
        let item = self.boxes.get(marker).and_then(|node| node.parent);
        let Some(item) = item.and_then(|item| self.boxes.style(item)) else {
            return strut.size;
        };
        if item.writing_mode.is_vertical() || self.marker_image(marker).is_some() {
            return strut.size;
        }
        let (over, under, _) = inline::style_metrics(&self.text.fonts, item);
        over.max(strut.ascent) + under
    }

    /// Find the line an outside marker of `id` aligns with. Replaced blocks have no line, and
    /// relative positioning moves a child without moving the marker.
    fn first_marker_line(
        &self,
        id: FragmentId,
        mode: WritingMode,
        direction: Direction,
    ) -> Option<MarkerLine> {
        let fragment = self.fragments.get(id)?;
        let size = fragment.border_size();
        if let Some(line) = self.fragments.lines_for(fragment).first() {
            let start = line.rect.to_logical(size, mode, direction).origin.inline;
            let content = content_origin(fragment, self.fragments, mode, direction);
            let is_beside_float = start > content.inline + 1e-3;
            return Some(MarkerLine {
                baseline: if mode.is_vertical() {
                    line.rect.x + line.rect.width * 0.5
                } else {
                    line.rect.y + line.ascent
                },
                float_edge: if is_beside_float { start } else { 0.0 },
                strut_of: (!mode.is_vertical()).then_some(fragment.box_id),
            });
        }
        let kind = self.boxes.get(fragment.box_id)?.kind;
        let is_evicted = matches!(fragment.payload(), FragmentPayload::EvictedInline { .. });
        if is_evicted || !matches!(kind, BoxKind::Block | BoxKind::AnonymousBlock) {
            if mode.is_vertical() || kind == BoxKind::Replaced {
                return None;
            }
            return fragment.first_baseline().map(|baseline| MarkerLine {
                baseline,
                float_edge: 0.0,
                strut_of: is_evicted.then_some(fragment.box_id),
            });
        }
        self.fragments.children(id).find_map(|child_id| {
            let child = self.fragments.get(child_id)?;
            let style = self.boxes.style(child.box_id)?;
            if child.is_float()
                || matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
            {
                return None;
            }
            let mut line = self.first_marker_line(child_id, mode, direction)?;
            let rect = child.border_rect;
            let (shift_x, shift_y) =
                relative_offset(style, Some(size.width), None, style.direction);
            let offset = if mode.is_vertical() {
                rect.x - shift_x
            } else {
                rect.y - shift_y
            };
            line.baseline += offset;
            if offset < 0.0 {
                line.strut_of = None;
            }
            if line.float_edge > 0.0 {
                line.float_edge += rect.to_logical(size, mode, direction).origin.inline;
            }
            Some(line)
        })
    }

    /// Extent above the baseline and block size of a marker image, `None` for marker text. An image
    /// stands on the baseline, except in vertical text, where the baseline is central.
    fn marker_image(&self, marker: BoxId) -> Option<(f32, f32)> {
        let node = self.boxes.get(marker)?;
        if !node.is_marker_image() {
            return None;
        }
        let style = self.boxes.style_by_id(node.style_id);
        let meta = *self.boxes.meta_of(marker, node);
        let meta = replaced_oof::marker_image_metadata(meta, style, &self.text.fonts);
        if style.writing_mode.is_vertical() {
            let width = meta.natural_width?;
            return Some((width * 0.5, width));
        }
        let height = meta.natural_height?;
        Some((height, height))
    }

    /// Allocate an empty leaf fragment when a stale or missing `BoxId` is passed.
    pub(crate) fn alloc_empty_fragment(&mut self, box_id: BoxId) -> FragmentId {
        self.fragments
            .alloc_fragment(FragmentInit::new(box_id, None, PhysicalRect::default()))
    }

    /// Resolve text string for a `BoxKind::Text` box from its override or `Document`.
    pub fn box_text(&self, box_id: BoxId) -> &str {
        let Some(node) = self.boxes.get(box_id) else {
            return "";
        };
        if let Some(s) = self.boxes.synthetic_text_of(box_id, node) {
            return s;
        }
        self.doc
            .and_then(|doc| self.boxes.text_of(box_id, node, doc))
            .unwrap_or("")
    }

    /// Helper predicate checking whether `box_id` establishes an inline-only container.
    pub fn has_only_inline_children(&self, box_id: BoxId) -> bool {
        let boxes = self.boxes;
        if boxes
            .get(box_id)
            .is_some_and(crate::box_tree::BoxNode::is_inline_dom_direct)
        {
            return true;
        }
        let mut saw_any = false;
        let all_inline = boxes.children(box_id).all(|id| {
            let Some(child) = boxes.get(id) else {
                return true;
            };
            let style = boxes.style_by_id(child.style_id);
            if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) {
                return true;
            }
            // A float after inline content belongs to its line. One before it does not need one.
            if style.float != crate::style_extract::FloatSide::None {
                return saw_any;
            }
            saw_any = true;
            is_inline_level_box(child.kind, style.display)
        });
        all_inline && saw_any
    }

    /// Whether `box_id` is a direct flex or grid item.
    pub fn is_flex_or_grid_item(&self, box_id: BoxId) -> bool {
        let Some(parent) = self.boxes.get(box_id).and_then(|node| node.parent) else {
            return false;
        };
        self.boxes
            .get(parent)
            .is_some_and(|node| matches!(node.kind, BoxKind::Flex | BoxKind::Grid))
    }

    /// Whether `box_id` establishes a stacking context.
    pub fn creates_stacking_context(&self, box_id: BoxId) -> bool {
        self.boxes
            .style(box_id)
            .is_some_and(|style| style.creates_stacking_context(self.is_flex_or_grid_item(box_id)))
    }

    /// Nearest scroll container along the containing-block chain, or the root fragment.
    pub fn scroll_container_fragment(&self, box_id: BoxId) -> Option<FragmentId> {
        let mut current = self.boxes.get(box_id).and_then(|node| node.parent);
        while let Some(ancestor) = current {
            let Some(node) = self.boxes.get(ancestor) else {
                break;
            };
            let style = self.boxes.style_by_id(node.style_id);
            let clips = style.overflow_x != OverflowMode::Visible
                || style.overflow_y != OverflowMode::Visible
                || style.clips_paint_contain();
            if clips {
                if let Some(frag) = self.box_fragment(ancestor) {
                    return Some(frag);
                }
            }
            current = self.containing_block_parent(node.parent, style);
        }
        self.fragments.root()
    }

    fn box_fragment(&self, box_id: BoxId) -> Option<FragmentId> {
        let node = self.boxes.get(box_id)?;
        let node_id = node.node_id?;
        self.fragments.fragments_for_node(node_id).first().copied()
    }

    fn containing_block_parent(&self, parent: Option<BoxId>, style: &BoxStyle) -> Option<BoxId> {
        match style.position {
            PositionKind::Fixed => self.nearest_cb_ancestor(parent, BoxStyle::is_fixed_cb),
            PositionKind::Absolute => self.nearest_cb_ancestor(parent, BoxStyle::is_abs_cb),
            _ => parent,
        }
    }

    fn nearest_cb_ancestor(
        &self,
        mut current: Option<BoxId>,
        establishes: impl Fn(&BoxStyle) -> bool,
    ) -> Option<BoxId> {
        while let Some(id) = current {
            let node = self.boxes.get(id)?;
            if establishes(self.boxes.style_by_id(node.style_id)) {
                return Some(id);
            }
            current = node.parent;
        }
        None
    }

    /// Nearest ancestor box fragment that acts as the containing block.
    pub fn ancestor_fragment(&self, box_id: BoxId) -> Option<FragmentId> {
        let mut current = self.boxes.get(box_id).and_then(|node| node.parent);
        while let Some(ancestor) = current {
            let Some(node) = self.boxes.get(ancestor) else {
                break;
            };
            if let Some(node_id) = node.node_id {
                if let Some(&frag) = self.fragments.fragments_for_node(node_id).first() {
                    return Some(frag);
                }
            }
            current = node.parent;
        }
        self.fragments.root()
    }
}

/// The line an outside marker aligns with: its baseline, or centre in vertical text, on the
/// physical block axis, and its logical start when a float narrows it, else zero.
#[derive(Clone, Copy)]
struct MarkerLine {
    baseline: f32,
    float_edge: f32,
    strut_of: Option<BoxId>, // Set if the strut of this box is known to fit above `baseline`.
}

/// The line box of an outside marker on the block axis: the extent above its baseline, which is
/// central in vertical text, and its size. It merges into the first line of the item.
#[derive(Clone, Copy, Default)]
struct MarkerStrut {
    ascent: f32,
    size: f32,
}

#[cfg(test)]
thread_local! {
    pub(crate) static MARKER_STRUTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    pub(crate) static LAID_OUT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn content_origin(
    fragment: &Fragment,
    fragments: &FragmentTree,
    mode: WritingMode,
    direction: Direction,
) -> LogicalPoint {
    let padding = fragment.padding(fragments).to_logical(mode, direction);
    let border = fragment.border(fragments).to_logical(mode, direction);
    LogicalPoint {
        inline: padding.inline_start + border.inline_start,
        block: padding.block_start + border.block_start,
    }
}

/// Distance before the content edge and inline size of the box a symbol is drawn in. The
/// glyph is centred there because fonts disagree on a bullet's advance and side bearings.
fn symbol_marker_box(
    style: &BoxStyle,
    fonts: &wave_text::fonts::FontRegistry,
) -> Option<(f32, f32)> {
    let (offset, size) = match style.list_style_type() {
        ListStyleType::Disc | ListStyleType::Circle | ListStyleType::Square => {
            let ascent = inline::style_font_metrics(fonts, style).ascent.round();
            let offset = (ascent * 2.0 / 3.0).floor();
            (offset, ((offset + 1.0) / 2.0).floor() + 2.0)
        }
        ListStyleType::DisclosureOpen | ListStyleType::DisclosureClosed => {
            let size = style.font_size * DISCLOSURE_MARKER_EM;
            (size, size)
        }
        _ => return None,
    };
    Some((offset + SYMBOL_MARKER_GAP, size))
}

/// Whether other boxes at most moved the fragment after its layout. A table also stretches, aligns
/// and pins its cells, and columns cut their blocks, so a copy is not what a layout returns.
fn is_as_laid_out(prev: &FragmentTree, id: FragmentId, entry: &LayoutCacheEntry) -> bool {
    // A read can lay the box out again. The old fragment has lost what it knew by then.
    let Some(fragment) = prev.get(id).filter(|_| !prev.is_detached(id)) else {
        return false;
    };
    let is_in_pieces = fragment
        .node_id
        .is_some_and(|node| prev.fragments_for_node(node).len() > 1);
    let is_close = |a: f32, b: f32| (a - b).abs() < LAYOUT_UNIT.0;
    !is_in_pieces
        && !fragment.is_sliced()
        && !fragment.has_moved_content()
        && is_close(fragment.border_rect.width, entry.width)
        && is_close(fragment.border_rect.height, entry.height)
}

/// Whether text without lines in `root` is now where text keeps them. A tall box or a scroller
/// reaches in there with other text on every layout, and can be reused all the same.
fn has_evicted_in_band(prev: &FragmentTree, root: FragmentId, space: &ConstraintSpace) -> bool {
    // The position of the box is along its block axis, and the ones below count down the page.
    // They cannot be added up in vertical text.
    if space.writing_mode.is_vertical() {
        return true;
    }
    let mut stack = vec![(root, space.abs_block_y)];
    while let Some((id, y)) = stack.pop() {
        let Some(fragment) = prev.get(id) else {
            continue;
        };
        if matches!(fragment.payload(), FragmentPayload::EvictedInline { .. })
            && space.keeps_inline_block(y, fragment.border_rect.height)
        {
            return true;
        }
        if fragment.is_freed_block() {
            let ink = fragment.ink_overflow(prev);
            let height = ink.height.max(fragment.border_rect.height);
            if space.keeps_inline_block(y + ink.y, height) {
                return true;
            }
        }
        stack.extend(
            prev.children(id)
                .filter_map(|child| Some((child, y + prev.get(child)?.border_rect.y))),
        );
    }
    false
}

fn combine_cache_hash(constraint_hash: u64, style_hash: u64) -> u64 {
    let mut hash = constraint_hash ^ style_hash.rotate_left(32);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51afd7ed558ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ceb9fe1a85ec53);
    hash ^ (hash >> 33)
}

/// Whether an overflow value makes a box the root of a block formatting context.
pub(crate) fn overflow_establishes_bfc(mode: OverflowMode) -> bool {
    matches!(
        mode,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    )
}

/// Whether `position` takes the box out of the flow of its parent.
#[inline]
pub(crate) fn is_out_of_flow(style: &BoxStyle) -> bool {
    matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
}

/// How far `position: relative` moves a box, from its insets and containing block.
pub(crate) fn relative_offset(
    style: &BoxStyle,
    cb_inline: Option<f32>,
    cb_block: Option<f32>,
    dir: Direction,
) -> (f32, f32) {
    if style.position != PositionKind::Relative {
        return (0.0, 0.0);
    }
    let [top, right, bottom, left] = style.inset();
    let (left, right) = (left.resolve(cb_inline), right.resolve(cb_inline));
    let (top, bottom) = (top.resolve(cb_block), bottom.resolve(cb_block));
    let x = match dir {
        Direction::Ltr => left.or(right.map(|value| -value)),
        Direction::Rtl => right.map(|value| -value).or(left),
    }
    .unwrap_or(0.0);
    let y = top.or(bottom.map(|value| -value)).unwrap_or(0.0);
    (x, y)
}

/// A physical rect from its origin and size.
#[inline]
pub(crate) fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

/// The smallest rect that holds both of two rects.
#[inline]
pub(crate) fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = (
        (a.x + a.width).max(b.x + b.width),
        (a.y + a.height).max(b.y + b.height),
    );
    rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// Physical edges from top, right, bottom and left values.
#[inline]
pub(crate) fn physical_edges([top, right, bottom, left]: [f32; 4]) -> PhysicalEdges {
    PhysicalEdges {
        top,
        right,
        bottom,
        left,
    }
}

/// A border-box size from a content-box size and the edges that box adds.
#[inline]
pub(crate) fn border_box_size(value: f32, inset: f32, sizing: BoxSizing) -> f32 {
    match sizing {
        BoxSizing::BorderBox => value.max(inset),
        BoxSizing::ContentBox => value + inset,
    }
}

/// A content-box size from a border-box size and the edges that box adds.
#[inline]
pub(crate) fn content_box_size(value: f32, inset: f32, sizing: BoxSizing) -> f32 {
    match sizing {
        BoxSizing::BorderBox => (value.max(0.0) - inset).max(0.0),
        BoxSizing::ContentBox => value.max(0.0),
    }
}

/// A border-box size from a style's box sizing and the edges its box adds.
#[inline]
pub(crate) fn box_border_size(style: &BoxStyle, value: f32, inset: f32) -> f32 {
    border_box_size(value, inset, style.box_sizing)
}

/// Whether a `body` box hands its overflow to the viewport, which then takes the root's.
pub(crate) fn body_overflow_propagates(ctx: &LayoutCtx<'_>, node: &BoxNode) -> bool {
    let (Some(node_id), Some(doc), Some(parent)) = (node.node_id, ctx.doc, node.parent) else {
        return false;
    };
    if !doc
        .element(node_id)
        .is_some_and(|el| &**doc.tag_name(el) == "body")
    {
        return false;
    }
    let Some(parent_node) = ctx.boxes.get(parent) else {
        return false;
    };
    let parent_is_root = Some(parent) == ctx.boxes.root()
        || parent_node
            .node_id
            .and_then(|id| doc.element(id))
            .is_some_and(|el| &**doc.tag_name(el) == "html");
    if !parent_is_root {
        return false;
    }
    let style = ctx.boxes.style_by_id(parent_node.style_id);
    style.overflow_x == OverflowMode::Visible && style.overflow_y == OverflowMode::Visible
}

/// Whether the box cuts its own overflow. That of the root element, and of a `body` below a root
/// without any, belongs to the viewport, however small their boxes are.
pub(crate) fn clips_own_overflow(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle) -> bool {
    if style.overflow_x == OverflowMode::Visible && style.overflow_y == OverflowMode::Visible {
        return false;
    }
    let Some(node) = ctx.boxes.get(box_id) else {
        return true;
    };
    let is_root_element = node.node_id.zip(ctx.doc).is_some_and(|(id, doc)| {
        let links = doc.links(id);
        links.is_some_and(|links| links.parent == Some(doc.root()))
    });
    !is_root_element && !body_overflow_propagates(ctx, node)
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ScrollEnd {
    padding_x: f32,
    padding_y: f32,
    pub(crate) include_margins: bool,
}

impl ScrollEnd {
    pub(crate) fn new(style: &BoxStyle, padding_x: f32, padding_y: f32) -> Self {
        Self {
            padding_x,
            padding_y,
            include_margins: overflow_establishes_bfc(style.overflow_x)
                || overflow_establishes_bfc(style.overflow_y)
                || style.has_contain_cb(),
        }
    }

    pub(crate) fn extent(
        self,
        clips: bool,
        scroll: PhysicalSize,
        border: PhysicalSize,
        margin: (f32, f32),
        shift: (f32, f32),
    ) -> PhysicalSize {
        let (margin_x, margin_y) = margin;
        let mut size = border;
        if !clips {
            size.width = size.width.max(scroll.width);
            size.height = size.height.max(scroll.height);
        }
        // End padding follows the direct child's flow margin edge and only a
        // scroller extends it; a relative offset does not move that edge.
        let margin = |m: f32| if self.include_margins { m } else { m.min(0.0) };
        let pad = |p: f32| if self.include_margins { p } else { 0.0 };
        size.width = size
            .width
            .max(border.width + margin(margin_x) + pad(self.padding_x) - shift.0);
        size.height = size
            .height
            .max(border.height + margin(margin_y) + pad(self.padding_y) - shift.1);
        size
    }

    fn child_size(
        self,
        child: &crate::fragment::Fragment,
        tree: &FragmentTree,
        margin_x: f32,
        margin_y: f32,
        shift: (f32, f32),
    ) -> PhysicalSize {
        self.extent(
            child.clips_overflow(),
            child.scroll_overflow(tree),
            child.border_size(),
            (margin_x, margin_y),
            shift,
        )
    }
}

fn inline_establishes_bfc(style: &BoxStyle) -> bool {
    block::establishes_bfc(style, style.is_multicol())
}
