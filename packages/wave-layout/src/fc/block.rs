// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Block formatting context layout: intrinsic sizing, margin collapse, floats, and BFCs.

use crate::fc::LayoutCtx;
use crate::geometry::IntrinsicSizes;

pub use inner::{layout_block, measure_block};

pub(crate) use inner::{
    align_content_shift, cell_block_sizing, clear_flags, establishes_bfc, fits_content,
    intrinsic_block_basis, logical_place, measure_orthogonal_block, ratio_block_from_inline,
    ratio_border_box, ratio_inline_from_block, record_sticky, reproject_space,
    root_effective_mode_dir, solve_auto_margins,
};

/// How long the lines of a box on the other axis are. `room` is what its container has there.
pub(crate) fn orthogonal_fit(
    ctx: &LayoutCtx<'_>,
    sizes: IntrinsicSizes,
    vertical: bool,
    room: Option<f32>,
    outer: f32,
) -> f32 {
    let room = (room.unwrap_or_else(|| screen_extent(ctx, vertical)) - outer).max(0.0);
    sizes.max_content.min(room).max(sizes.min_content).max(0.0)
}

pub(crate) fn screen_extent(ctx: &LayoutCtx<'_>, vertical: bool) -> f32 {
    let screen = ctx.doc.map(|doc| doc.viewport());
    screen.map_or(f32::INFINITY, |size| {
        if vertical {
            size.height
        } else {
            size.width
        }
    })
}

mod inner {
    mod columns;
    mod edges;
    mod flow;
    mod inline_plan;
    mod intrinsic;
    mod layout;
    mod margins;

    use crate::context::{ConstraintSpace, ExclusionSpace, MarginStrut};
    use crate::fc::waiting::Waiting;
    use crate::fc::LayoutCtx;
    use crate::FragmentId;
    use crate::geometry::{
        Direction, LogicalEdges, LogicalPoint, PhysicalRect, PhysicalSize, WritingMode,
    };
    use crate::BoxId;

    pub use self::intrinsic::measure_block;
    pub use self::layout::layout_block;
    pub(crate) use self::edges::{
        clear_flags, logical_place, ratio_block_from_inline, ratio_border_box,
        ratio_inline_from_block, reproject_space, solve_auto_margins,
    };
    pub(crate) use self::inline_plan::fits_content;
    pub(crate) use self::intrinsic::{
        cell_block_sizing, intrinsic_block_basis, measure_orthogonal_block,
    };
    pub(crate) use self::layout::{establishes_bfc, record_sticky, root_effective_mode_dir};
    pub(crate) use self::margins::align_content_shift;

    struct Walker<'a, 'b> {
        marker: Option<BoxId>,
        trim_start: bool,
        trim_end: bool,
        start_receiver: Option<BoxId>,
        end_receiver: Option<BoxId>,
        ctx: &'a mut LayoutCtx<'b>,
        exclusions: &'a mut ExclusionSpace,
        space: &'a ConstraintSpace,
        content_inline: f32,
        content_phys: PhysicalSize,
        span_inline: Option<f32>,
        definite_content_block: Option<f32>,
        child_pct_block: Option<f32>,
        multicol_block: Option<f32>,
        content_origin_x: f32,
        content_origin_y: f32,
        logical_padding: LogicalEdges,
        border_start: LogicalPoint,
        scroll_end: crate::fc::ScrollEnd,
        reverse_x: bool,
        reverse_y: bool,
        mode: WritingMode,
        dir: Direction,
        container_frag: FragmentId,
        last_child: Option<FragmentId>,
        cursor: f32,
        pending: MarginStrut,
        column_start: f32,
        column_ended: bool,
        collapse_top_open: bool,
        collapse_bottom_allowed: bool,
        collapsed_top: MarginStrut,
        stretch_collapses: (bool, bool),
        quirk_pct_block: bool,
        pct_block_from_cell: bool,
        /// Margins already counted in `bfc_block_offset` while the top edge can still collapse.
        open_strut: MarginStrut,
        /// How far the margins of the first in-flow child moved this block.
        moved_by_child: f32,
        parent_margin_bottom: f32,
        bfc_inline_offset: f32,
        bfc_block_offset: f32,
        bfc_container_inline: f32,
        first_baseline: Option<f32>,
        last_baseline: Option<f32>,
        baseline_in_children: bool,
        ink: PhysicalRect,
        max_x: f32,
        max_y: f32,
        min_x: f32,
        min_y: f32,
        has_solid_child: bool,
        /// Whether the last children collapse through and one of them has clearance.
        cleared_end: bool,
        waiting: Vec<Waiting>,
        skip_child: Option<BoxId>,
        /// The box that fills the height a fieldset has below its legend.
        fieldset_content: Option<BoxId>,
        fieldset_limit: f32,
        /// Border box bottom of the previous in-flow sibling, in this block's content space.
        prev_border_bottom: Option<f32>,
        /// Empty space below the last line of that sibling.
        prev_gap: f32,
    }
    #[cfg(test)]
    #[rustfmt::skip]
    mod tests;
}
