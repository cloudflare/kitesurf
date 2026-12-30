// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS 2.2 Appendix E stacking plan construction for fragment trees.

use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::query::ScrollState;
use wave_layout::view::{LayoutView, Piece, Rounded};

use crate::borders_shadows::CornerRadius;
use crate::box_styles::BoxStyles;

mod buckets;
mod builder;
mod child_index;
mod clip;
mod fragments;
mod plan;
mod rect;
mod scratch;
mod style_cache;
mod stylo;
mod z_order;

pub use plan::{ClipInfo, PaintEntry, PaintPhase, ScopeMarker, ScopeMarkerKind, StackingPlan};
pub use style_cache::PlanStyleCache;
pub(crate) use rect::{intersect_rect, rects_intersect, union_rect};
#[cfg(test)]
pub(crate) use stylo::compute_style_facts;
pub use stylo::paint_reach_changed;

use builder::sticky_offset_for;
use builder::PlanBuilder;
use child_index::ChildIndex;
use scratch::PLAN_STYLE_CACHE_ENTRIES;
use scratch::{ScratchTrim, PLAN_SCRATCH};
use style_cache::{StyleCacheEntry, StyleKey};
use stylo::FACT_REACHES_OUT;

/// Test-only: build a plan for `tree` with square clip corners.
#[cfg(test)]
fn build_stacking_plan(
    tree: &wave_layout::fragment::FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
) -> StackingPlan {
    let no_radii = |_: Piece| [CornerRadius::ZERO; 4];
    let mut plan = StackingPlan::default();
    build_stacking_plan_into(
        &mut plan,
        LayoutView::for_paint(tree),
        scroll,
        viewport_clip,
        None,
        &no_radii,
        None,
    );
    plan
}

/// Test-only: build a plan for `tree` preserving elliptical padding-box clip radii.
#[cfg(test)]
fn build_stacking_plan_with_elliptical_radii(
    tree: &wave_layout::fragment::FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'_>>,
    clip_radii: &dyn Fn(wave_layout::FragmentId) -> [CornerRadius; 4],
) -> StackingPlan {
    let piece_radii = |piece: Piece| clip_radii(wave_layout::FragmentId::from(piece));
    let mut plan = StackingPlan::default();
    build_stacking_plan_into(
        &mut plan,
        LayoutView::for_paint(tree),
        scroll,
        viewport_clip,
        styles,
        &piece_radii,
        None,
    );
    plan
}

/// Build a stacking plan into the given plan, reusing its buffers and the thread scratch tables.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn build_stacking_plan_into(
    plan: &mut StackingPlan,
    view: LayoutView<'_>,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'_>>,
    clip_radii: &dyn Fn(Piece) -> [CornerRadius; 4],
    cache: Option<&mut PlanStyleCache>,
) {
    plan.clear();
    let Some(root) = view.root_piece() else {
        return;
    };
    let Some(Rounded(root_border)) = view.border_box(root) else {
        return;
    };
    let sticky = sticky_offset_for(view, root, scroll);
    let root_scroll = view.scroll_offset_in(scroll, root);
    let root_origin = PhysicalPoint {
        x: root_border.x - root_scroll.x + sticky.x,
        y: root_border.y - root_scroll.y + sticky.y,
    };
    let mut cache = cache;
    if let Some(cache) = &mut cache {
        if cache.index.is_none() {
            let index = ChildIndex::build(view, styles, cache);
            cache.index = Some(index);
        }
    }
    let mut builder = PlanBuilder::new(
        view,
        scroll,
        viewport_clip,
        styles,
        clip_radii,
        root,
        root_origin,
        root_scroll,
        cache,
    );
    PLAN_SCRATCH.with(|cell| {
        let _trim = ScratchTrim(cell);
        let mut scratch = cell.borrow_mut();
        scratch.begin();
        builder.prepare_root(root, &mut scratch);
        builder.emit_context(
            root,
            root_origin,
            0,
            PaintPhase::BackgroundAndBorders,
            plan,
            &mut scratch,
        );
        builder.finish_scopes(plan);
    });
}

#[cfg(test)]
mod tests;
