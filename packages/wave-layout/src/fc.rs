// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Formatting context dispatch and shared mutable layout context.

pub mod block;
pub mod flex;
pub mod fragmentation;
pub mod grid;
pub mod inline;
pub mod replaced_oof;
pub mod table;

use wave_dom::Document;
use wave_text::TextContext;

use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate};
use crate::fragment::{FragmentInit, FragmentTree, LayoutCache};
use crate::geometry::{IntrinsicSizes, PhysicalSize};
use crate::style_extract::PositionKind;
use crate::{BoxId, FragmentId};

const MAX_FLEX_SCRATCH_DEPTH: usize = 16;

/// Shared layout pass state threaded through every formatting context.
pub struct LayoutCtx<'a> {
    pub doc: Option<&'a Document>,
    pub boxes: &'a BoxTree,
    pub text: &'a mut TextContext,
    pub fragments: &'a mut FragmentTree,
    pub cache: &'a mut LayoutCache,
    pub oof_candidates: Vec<OofCandidate>,
    pub(crate) inline_scratch: Option<Box<inline::InlineScratch>>,
    flex_scratch_pool: Vec<flex::FlexScratch>,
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
            oof_candidates: Vec::new(),
            inline_scratch: Some(Box::default()),
            flex_scratch_pool: Vec::new(),
        }
    }

    /// Borrow a cleared flex scratch set from the pool, or allocate a fresh one.
    pub(crate) fn take_flex_scratch(&mut self) -> flex::FlexScratch {
        let mut scratch = self.flex_scratch_pool.pop().unwrap_or_default();
        scratch.clear();
        scratch
    }

    /// Return a flex scratch set to the pool up to the depth cap.
    pub(crate) fn return_flex_scratch(&mut self, scratch: flex::FlexScratch) {
        if self.flex_scratch_pool.len() < MAX_FLEX_SCRATCH_DEPTH {
            self.flex_scratch_pool.push(scratch);
        }
    }

    /// Compute intrinsic min/max-content inline sizes for `box_id`.
    pub fn measure_intrinsic(&mut self, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        let Some(node) = self.boxes.get(box_id) else {
            return IntrinsicSizes::default();
        };
        match node.kind {
            BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::InlineBlock => {
                if self.has_only_inline_children(box_id) {
                    inline::measure_inline(self, box_id, space)
                } else {
                    block::measure_block(self, box_id, space)
                }
            }
            BoxKind::Inline | BoxKind::Text => inline::measure_inline(self, box_id, space),
            BoxKind::Flex => flex::measure_flex(self, box_id, space),
            BoxKind::Grid => grid::measure_grid(self, box_id, space),
            BoxKind::Table | BoxKind::AnonymousTableWrapper => {
                table::measure_table(self, box_id, space)
            }
            BoxKind::Replaced => replaced_oof::measure_replaced(self, box_id, space),
            BoxKind::TableCell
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
        }
    }

    /// Lay out `box_id` within `space` and return its allocated fragment id.
    pub fn layout_child(
        &mut self,
        box_id: BoxId,
        space: &ConstraintSpace,
        exclusions: &mut ExclusionSpace,
    ) -> FragmentId {
        let Some(kind) = self.boxes.get(box_id).map(|b| b.kind) else {
            return self.alloc_empty_fragment(box_id);
        };
        let is_cb = self.boxes.get(box_id).is_some_and(|b| {
            let style = self.boxes.style_by_id(b.style_id);
            style.position != PositionKind::Static
                || style.has_transform
                || style.has_backdrop_filter
                || b.parent.is_none()
        });
        let oof_mark = self.oof_candidates.len();
        let frag_id = match kind {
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
                    inline::layout_inline(self, box_id, space, exclusions)
                } else {
                    block::layout_block(self, box_id, space, exclusions)
                }
            }
            BoxKind::Inline | BoxKind::Text => {
                inline::layout_inline(self, box_id, space, exclusions)
            }
            BoxKind::Flex => flex::layout_flex(self, box_id, space),
            BoxKind::Grid => grid::layout_grid(self, box_id, space),
            BoxKind::Table | BoxKind::AnonymousTableWrapper => {
                table::layout_table(self, box_id, space)
            }
            BoxKind::Replaced => replaced_oof::layout_replaced(self, box_id, space),
        };
        if is_cb && self.oof_candidates.len() > oof_mark {
            self.resolve_oof_for_cb(box_id, frag_id, oof_mark, space);
        }
        frag_id
    }

    fn resolve_oof_for_cb(
        &mut self,
        box_id: BoxId,
        cb_frag: FragmentId,
        oof_mark: usize,
        space: &ConstraintSpace,
    ) {
        let is_root = self.boxes.get(box_id).is_some_and(|b| b.parent.is_none());
        let is_fixed_cb = is_root
            || self
                .boxes
                .style(box_id)
                .is_some_and(|s| s.has_transform || s.has_backdrop_filter);
        let mut owned = Vec::new();
        let mut idx = oof_mark;
        while idx < self.oof_candidates.len() {
            let take = !self.oof_candidates[idx].is_fixed || is_fixed_cb;
            if take {
                owned.push(self.oof_candidates.remove(idx));
            } else {
                idx += 1;
            }
        }
        if owned.is_empty() {
            return;
        }
        let Some(cb_padding_rect) = self
            .fragments
            .get(cb_frag)
            .map(|f| f.padding_rect(self.fragments))
        else {
            return;
        };
        let viewport = self.doc.map_or(
            PhysicalSize {
                width: space.available.inline,
                height: space.available.block,
            },
            |d| PhysicalSize {
                width: d.viewport().width,
                height: d.viewport().height,
            },
        );
        replaced_oof::layout_oof_candidates(self, cb_frag, cb_padding_rect, viewport, owned);
    }

    /// Allocate an empty leaf fragment when a stale or missing `BoxId` is passed.
    pub(crate) fn alloc_empty_fragment(&mut self, box_id: BoxId) -> FragmentId {
        self.fragments.alloc_fragment(FragmentInit::new(
            box_id,
            None,
            crate::geometry::PhysicalRect::default(),
        ))
    }

    /// Resolve text string for a `BoxKind::Text` box from its override or `Document`.
    pub fn box_text(&self, box_id: BoxId) -> &str {
        let Some(node) = self.boxes.get(box_id) else {
            return "";
        };
        if let Some(s) = self.boxes.synthetic_text_of(node) {
            return s;
        }
        if let Some(doc) = self.doc {
            if let Some(s) = self.boxes.text_of(node, doc) {
                return s;
            }
        }
        ""
    }

    /// Helper predicate checking whether `box_id` establishes an inline-only container.
    pub fn has_only_inline_children(&self, box_id: BoxId) -> bool {
        if self
            .boxes
            .get(box_id)
            .is_some_and(crate::box_tree::BoxNode::is_inline_dom_direct)
        {
            return true;
        }
        let mut saw_any = false;
        for child_id in self.boxes.children(box_id) {
            saw_any = true;
            if let Some(child) = self.boxes.get(child_id) {
                if !child.kind.is_inline_level() && child.kind != BoxKind::Replaced {
                    return false;
                }
            }
        }
        saw_any
    }
}
