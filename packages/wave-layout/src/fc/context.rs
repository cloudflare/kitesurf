//! Layout context construction and per-feature scratch pools.

use super::{flex, replay, table, LayoutCtx};
use crate::box_tree::BoxTree;
use crate::fragment::{FragmentTree, LayoutCache};
use wave_dom::Document;
use wave_text::TextContext;

const MAX_SCRATCH_DEPTH: usize = 16;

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
}
