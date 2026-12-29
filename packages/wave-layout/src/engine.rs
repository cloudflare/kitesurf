// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The layout engine surface: setters, accessors, queries and single-box layout.

use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use crate::box_tree::{BoxKind, BoxTree, PseudoSource};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentPayload, FragmentTree};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::query::{self, Places, ScrollState};
use crate::BoxId;
use crate::FragmentId;
use crate::LayoutEngine;

impl LayoutEngine {
    /// Create an empty layout engine.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the fragment rounding grid, or `None` for the 1/64 px layout unit.
    pub fn set_round_grid(&mut self, grid: Option<(f32, f32)>) {
        let ok = |v: f32| v.is_finite() && v >= 1.0;
        self.round_grid = grid.filter(|&(w, h)| ok(w) && ok(h));
    }

    /// Keep inline roots overlapping the document rows `top..bottom` shaped.
    pub fn set_inline_keep_extent(&mut self, extent: Option<(f32, f32)>) -> bool {
        self.inline_keep_extent = extent;
        self.recheck_auto_visibility()
    }

    /// Lay the next passes out for a page this wide instead of the viewport. Returns whether that
    /// changes the width.
    pub fn set_page_width(&mut self, width: Option<f32>) -> bool {
        std::mem::replace(&mut self.page_width, width) != width
    }

    pub(crate) fn page_viewport(&self, doc: &Document) -> wave_dom::Viewport {
        let mut viewport = doc.viewport();
        viewport.width = self.page_width.unwrap_or(viewport.width);
        viewport
    }

    /// Document rows whose inline roots layout must keep shaped.
    pub fn inline_keep_extent(&self) -> Option<(f32, f32)> {
        self.inline_keep_extent
    }

    /// Enable or disable offscreen inline text eviction during layout.
    pub fn set_inline_eviction_enabled(&mut self, enabled: bool) -> bool {
        self.inline_eviction_disabled = !enabled;
        self.recheck_auto_visibility()
    }

    /// Set the root scroll offset used by geometry and hit-test queries.
    pub fn set_page_scroll(&mut self, x: f32, y: f32) -> bool {
        if let Some(root) = self.root_scroll_key() {
            self.scroll.set(root, PhysicalPoint { x, y });
        }
        self.recheck_auto_visibility()
    }

    /// Move the scroll and keep extent for one frame and recheck auto visibility once, keeping
    /// the band answers for `finish_scroll_frame`.
    pub fn set_scroll_and_keep_extent(
        &mut self,
        x: f32,
        y: f32,
        extent: Option<(f32, f32)>,
    ) -> bool {
        if let Some(root) = self.root_scroll_key() {
            self.scroll.set(root, PhysicalPoint { x, y });
        }
        self.inline_keep_extent = extent;
        self.auto_band.clear();
        self.auto_band
            .prepare(&self.scroll, self.fragments.slot_count());
        let mut cache = std::mem::take(&mut self.auto_band);
        let changed = self.refresh_auto_skipped_with(Some(&mut cache));
        self.auto_band = cache;
        changed
    }

    /// Restore the keep extent after a frame and recheck auto visibility, reusing the band
    /// answers of `set_scroll_and_keep_extent` while the fragments did not change.
    pub fn finish_scroll_frame(
        &mut self,
        extent: Option<(f32, f32)>,
        fragments_changed: bool,
    ) -> bool {
        self.inline_keep_extent = extent;
        if fragments_changed {
            self.auto_band.clear();
        }
        self.auto_band
            .prepare(&self.scroll, self.fragments.slot_count());
        let mut cache = std::mem::take(&mut self.auto_band);
        let changed = self.refresh_auto_skipped_with(Some(&mut cache));
        self.auto_band = cache;
        changed
    }

    /// Drop shaped content that a layout outside a pass kept for reuse.
    pub(super) fn release_prepared_inlines(&mut self) {
        self.cache.prepared.end_pass();
    }

    /// Give back spare room in the layout tables and scratch maps after a pass.
    pub(super) fn shrink_layout_scratch(&mut self) {
        self.fragments.shrink_to_fit();
        self.boxes.shrink_to_fit();
        self.first_line_sources.shrink_to_fit();
        self.scroll_by_node.shrink_to_fit();
        self.auto_skipped.shrink_to_fit();
        self.auto_skipped_applied.shrink_to_fit();
        self.auto_sizes.shrink_to_fit();
        self.auto_forced.shrink_to_fit();
        self.auto_scratch.shrink_to_fit();
        self.auto_band.shrink();
        if let Some(cache) = self.evicted_inlines.as_mut() {
            cache.shrink();
        }
    }

    /// Where the fragments are. Finding out takes one walk through the page, and what it finds
    /// holds until the next layout.
    pub(crate) fn places(&self) -> &Places {
        let make = || Places::of(&self.fragments, Some(&self.boxes));
        self.places.get_or_init(make)
    }

    /// To call before and after the text in `id` is laid out again. The box of the text stays where
    /// it is, so only the boxes in it have new fragments, and most text has none.
    pub(super) fn forget_places_around(&mut self, id: FragmentId) {
        if self.fragments.children(id).next().is_some() {
            self.places.take();
        }
    }

    /// Do something for a box of the last layout, with what that layout had. It changes nothing for
    /// the other boxes, so the cached layouts stay as they are.
    pub(super) fn rerun<R>(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        run: impl FnOnce(&mut LayoutCtx<'_>) -> R,
    ) -> R {
        self.shaped_view = None;
        self.evicted_inlines = None;
        let mut ctx = LayoutCtx::new(
            Some(doc),
            &self.boxes,
            text,
            &mut self.fragments,
            &mut self.cache,
        );
        ctx.first_line_sources = std::mem::take(&mut self.first_line_sources);
        ctx.is_rerun = true;
        ctx.suppress_cache = true;
        ctx.cache_enabled = false;
        ctx.has_cell_rows = self.round_grid.is_some();
        let result = run(&mut ctx);
        self.first_line_sources = ctx.first_line_sources;
        result
    }

    /// Lay out one box in a space that it had, and tell whether that is all of it. It is not if the
    /// box left a positioned box or a float to those around it.
    pub(super) fn lay_out_alone(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: BoxId,
        space: &ConstraintSpace,
    ) -> (FragmentId, bool) {
        self.lay_out_with_sizes(doc, text, id, space, &mut Box::default())
    }

    /// `lay_out_alone` for a freed block that recorded the `sizes` of its texts.
    pub(super) fn lay_out_with_sizes(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: BoxId,
        space: &ConstraintSpace,
        sizes: &mut Box<[fc::text_sizes::InlineSize]>,
    ) -> (FragmentId, bool) {
        self.rerun(doc, text, |ctx| {
            ctx.text_sizes = std::mem::take(sizes);
            let mut exclusions = ExclusionSpace::new();
            let fragment = ctx.layout_child(id, space, &mut exclusions);
            *sizes = std::mem::take(&mut ctx.text_sizes);
            let is_complete = ctx.oof_candidates.is_empty() && exclusions.is_empty();
            (fragment, is_complete)
        })
    }

    /// The space for a part of text that a cut left without one. It is as wide as the part, which
    /// is as wide as the text was before the cut.
    pub(super) fn space_of_cut_text(
        &self,
        doc: &Document,
        id: FragmentId,
    ) -> Option<ConstraintSpace> {
        let style = self.boxes.style(self.fragments.get(id)?.box_id)?;
        let size = self.unrounded_content_size(id)?;
        let (mode, direction) = (style.writing_mode, style.direction);
        let quirks = doc.quirks_mode() == style::context::QuirksMode::Quirks;
        let mut space =
            ConstraintSpace::for_viewport(size.width, size.height, mode, direction, quirks);
        space.used_inline = Some(size.to_logical(mode).inline);
        Some(space)
    }

    /// Number of cached subtree hits in the latest layout pass.
    pub fn last_cache_hits(&self) -> u32 {
        self.cache_hits
    }

    /// Number of clean-subtree cache misses in the latest layout pass.
    pub fn last_cache_misses(&self) -> u32 {
        self.cache_misses
    }

    /// Current box tree produced by the latest layout pass.
    pub fn boxes(&self) -> &BoxTree {
        &self.boxes
    }

    /// Current fragment tree produced by the latest layout pass.
    pub fn fragments(&self) -> &FragmentTree {
        &self.fragments
    }

    /// Take the fragments whose insides changed since the last call, or `None` when any may have.
    /// Only the screen's paint cache may call this, because a second reader would miss changes.
    pub fn take_paint_stale(&mut self) -> Option<Vec<FragmentId>> {
        self.fragments.paint_stale.replace(Vec::new())
    }

    /// Current scroll state used for geometry queries and hit-testing.
    pub fn scroll(&self) -> &ScrollState {
        &self.scroll
    }

    /// Mutable scroll state.
    pub fn scroll_mut(&mut self) -> &mut ScrollState {
        &mut self.scroll
    }

    /// Viewport-space bounding client rect for a DOM node.
    pub fn bounding_client_rect(&self, node: NodeId) -> Option<PhysicalRect> {
        let _calcs = self.calcs.enter();
        query::bounding_client_rect(&self.fragments, node, &self.scroll)
    }

    /// Topmost hit-test result at a viewport point.
    pub fn hit_test(&self, hit_point: PhysicalPoint) -> Option<query::HitTestResult> {
        let _calcs = self.calcs.enter();
        self.hit_candidates(hit_point).next()
    }

    /// All hit-test results at a viewport point, topmost first.
    pub fn hit_test_stack(&self, hit_point: PhysicalPoint) -> Vec<query::HitTestResult> {
        let _calcs = self.calcs.enter();
        self.hit_candidates(hit_point).collect()
    }

    /// The caller can reject a clipped hit and keep searching without
    /// testing geometry behind the first accepted candidate.
    pub fn hit_candidates(
        &self,
        hit_point: PhysicalPoint,
    ) -> impl Iterator<Item = query::HitTestResult> + '_ {
        let boxes = Some(&self.boxes);
        query::hit_candidates(&self.fragments, boxes, hit_point, &self.scroll).map(|mut hit| {
            let Some(fragment) = self.fragments.get(hit.fragment_id) else {
                return hit;
            };
            if matches!(fragment.payload(), FragmentPayload::EvictedInline { .. }) {
                if let Some(node) = self.evicted_inline_hit_node(fragment.box_id) {
                    hit.node_id = Some(node);
                }
            }
            if hit.node_id.is_none() {
                hit.node_id = self.pseudo_hit_node(fragment.box_id);
            }
            hit
        })
    }

    /// Pseudo-element boxes have no DOM node, so a hit on one, or on an anonymous box inside
    /// it, targets the element that generated it, even when that element is `display: contents`.
    pub(super) fn pseudo_hit_node(&self, box_id: BoxId) -> Option<NodeId> {
        Some(self.enclosing_pseudo_box(box_id)?.origin)
    }

    /// The pseudo-element a hit landed in. The hit's own node is the originating element, so
    /// this is the only way to tell `::before` or `::after` from the element itself.
    pub fn hit_pseudo(&self, hit: query::HitTestResult) -> Option<PseudoElement> {
        let _calcs = self.calcs.enter();
        let fragment = self.fragments.get(hit.fragment_id)?;
        Some(self.enclosing_pseudo_box(fragment.box_id)?.pseudo)
    }

    pub(super) fn enclosing_pseudo_box(&self, box_id: BoxId) -> Option<PseudoSource> {
        let mut current = Some(box_id);
        while let Some(id) = current {
            if let Some(source) = self.boxes.pseudo_box(id) {
                return Some(source);
            }
            let box_node = self.boxes.get(id)?;
            if box_node.node_id.is_some() {
                return None;
            }
            current = box_node.parent;
        }
        None
    }

    pub(super) fn evicted_inline_hit_node(&self, box_id: BoxId) -> Option<NodeId> {
        let mut stack = vec![box_id];
        let mut fallback = None;
        while let Some(id) = stack.pop() {
            if let Some(box_node) = self.boxes.get(id) {
                if box_node.kind == BoxKind::Text {
                    if let Some(node) = box_node.node_id {
                        return Some(node);
                    }
                }
                if fallback.is_none() {
                    fallback = box_node.node_id;
                }
            }
            stack.extend(self.boxes.children(id));
        }
        fallback
    }

    /// Text node and UTF-16 caret offset under a viewport point.
    pub fn caret_from_point(
        &self,
        doc: &Document,
        hit_point: PhysicalPoint,
    ) -> Option<(NodeId, usize)> {
        self.with_view(doc, |view| view.caret_from_point(doc, hit_point))
    }

    /// Viewport-space client rects for a DOM node.
    pub fn client_rects(&self, node: NodeId) -> Vec<PhysicalRect> {
        let _calcs = self.calcs.enter();
        query::client_rects(&self.fragments, node, &self.scroll)
    }

    /// Layout offset metrics for a DOM node.
    pub fn offset_metrics(&self, node: NodeId) -> Option<query::OffsetMetrics> {
        let _calcs = self.calcs.enter();
        query::offset_metrics(&self.fragments, node)
    }

    /// Scroll metrics for a DOM node under the current scroll state.
    pub fn scroll_metrics(&self, node: NodeId) -> Option<query::ScrollMetrics> {
        let _calcs = self.calcs.enter();
        query::scroll_metrics(&self.fragments, node, &self.scroll)
    }

    /// Release transient layout scratch storage.
    pub fn release_scratch(&mut self) {
        self.cache.clear();
        self.round_backup.clear();
        self.places.take();
        self.fragments.invalidate_child_index();
    }
}
