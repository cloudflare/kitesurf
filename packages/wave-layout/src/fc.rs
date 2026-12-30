// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Formatting context dispatch and shared mutable layout context.

pub(crate) mod align;
pub(crate) mod anchor;
pub mod block;
pub(crate) mod block_flow;
mod box_geometry;
mod box_queries;
mod cache;
mod context;
mod dispatch;
mod evicted_columns;
mod expansion;
pub mod fieldset;
pub(crate) mod file_input;
pub mod flex;
pub mod fragmentation;
pub(crate) mod given_height;
pub mod grid;
pub mod inline;
mod inline_block_baseline;
mod intrinsic_measure;
pub(crate) mod keyword_limits;
mod list_marker;
pub(crate) mod measure_cache;
pub mod multicol;
mod oof;
mod overflow;
mod probe;
pub mod replaced_oof;
pub(crate) mod replay;
mod rollback;
pub mod ruby;
mod split_inline;
mod stack;
mod style_flags;
pub mod table;
pub(crate) mod text_box;
pub(crate) mod text_sizes;
#[cfg(test)]
mod viewport_overflow_tests;
pub(crate) mod waiting;

use wave_dom::Document;
use wave_text::TextContext;

use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate};
use crate::fragment::{FragmentTree, LayoutCache};
use crate::style_extract::DisplayMode;
use crate::{BoxId, FragmentId};
use multicol::ColumnTrial;

pub(crate) use box_geometry::{
    border_box_size, box_border_size, content_box_size, physical_edges, rect, relative_offset,
    union_rect,
};
pub(crate) use box_queries::is_out_of_flow;
pub(crate) use cache::{
    CACHE_FLAG_EVICTED, CACHE_FLAG_SHAPED, CACHE_FLAG_SOLID, CACHE_FLAG_UNRESOLVED_OOF,
};
use cache::{combine_cache_hash, has_evicted_in_band, has_shaped_out_of_band, is_as_laid_out};
pub(crate) use list_marker::DISCLOSURE_MARKER_EM;
pub(crate) use overflow::{
    body_overflow_propagates, clips_own_overflow, overflow_establishes_bfc, ScrollEnd,
};
pub(crate) use rollback::LayoutMark;
pub(crate) use stack::stack_is_low;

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

impl<'a> LayoutCtx<'a> {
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
        let float_key = if clear_of_floats {
            0
        } else {
            combine_cache_hash(
                exclusions.fingerprint(),
                u64::from(space.fragmentainer_offset.to_bits()),
            )
        };
        let cache_hash = combine_cache_hash(
            self.cache_hash_of(box_id, style_id, Some(node), space),
            float_key,
        );
        if let Some(kept) = self.kept_child(box_id, cache_hash, float_key, space) {
            return kept;
        }
        self.note_trial(box_id, style_id, space);
        let style_changed = self.cache_enabled && self.box_style_changed(node_id);
        let invalidate_descendants = self.invalidate_descendant_cache || style_changed;
        let clean = self.cache_enabled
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
            added_uncontained_floats,
            block_solid,
            oof_mark,
        );
        self.invalidate_descendant_cache = prev_invalidate;
        frag_id
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static MARKER_STRUTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    pub(crate) static LAID_OUT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
