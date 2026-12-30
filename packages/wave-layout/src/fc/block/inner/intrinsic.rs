// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Intrinsic inline sizing of blocks and orthogonal blocks.

use super::edges::{
    bound_content, height_basis, inline_basis, logical_block_extent, logical_inline_extent,
    ratio_border_box, ratio_inline_from_block, reproject_space, resolve_edges, to_content_size,
};
use super::layout::establishes_bfc;
use crate::box_tree::BoxKind;
use crate::context::ConstraintSpace;
use crate::fc::block::orthogonal_fit;
use crate::fc::{is_out_of_flow, LayoutCtx};
use crate::geometry::{Direction, IntrinsicSizes, LogicalSize, WritingMode};
use crate::style_extract::{BoxSizing, BoxStyle, ClearSide, FloatSide, LengthPct, LengthPctAuto};
use crate::BoxId;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct IntrinsicAccum {
    pub(crate) min: f32,
    pub(crate) max: f32,
    floats: [f32; 2],
    /// Smallest and largest size of the children that span all columns.
    spanning: [f32; 2],
}

impl IntrinsicAccum {
    /// Add a child whose content and edges are `min` and `max` wide between its `margins`.
    pub(crate) fn add(
        &mut self,
        style: &BoxStyle,
        margins: [f32; 2],
        min: f32,
        max: f32,
        beside: BesideFloats,
        dir: Direction,
    ) {
        let outer = margins[0] + margins[1];
        if style.spans_columns() {
            self.clear(ClearSide::Both);
            let [least, most] = self.spanning;
            self.spanning = [least.max(min + outer), most.max(max + outer)];
            return;
        }
        self.min = self.min.max(min + outer);
        if style.clear != ClearSide::None {
            self.clear(style.clear);
        }
        let side = match style.float {
            FloatSide::None => None,
            FloatSide::Left => Some(0),
            FloatSide::Right => Some(1),
        }
        .filter(|_| !is_out_of_flow(style));
        if let Some(side) = side {
            self.floats[side] += max + outer;
            self.max = self.max.max(self.floats[0] + self.floats[1]);
            return;
        }
        // Spaces between floats make no line, so the floats after them stay on the same one.
        if matches!(beside, BesideFloats::Line) && max + outer <= 0.0 {
            return;
        }
        let [left, right] = self.floats;
        let [start, end] = if dir == Direction::Rtl {
            [right, left]
        } else {
            [left, right]
        };
        let width = match beside {
            BesideFloats::Line => start + end + max,
            BesideFloats::Context => {
                let negative = margins[0].min(0.0) + margins[1].min(0.0);
                margins[0].max(start) + margins[1].max(end) + negative + max
            }
            BesideFloats::Overlap => max + outer,
        };
        self.max = self.max.max(width);
        self.floats = [0.0; 2];
    }

    /// Add inline content that was measured beside the floats before it. `run` is how wide
    /// the floats are that share a line with what comes next.
    fn add_lines(&mut self, sizes: IntrinsicSizes, run: f32) {
        self.min = self.min.max(sizes.min_content);
        self.max = self.max.max(sizes.max_content);
        self.floats = [run, 0.0];
    }

    fn clear(&mut self, side: ClearSide) {
        self.max = self.max.max(self.floats[0] + self.floats[1]);
        if side != ClearSide::Right {
            self.floats[0] = 0.0;
        }
        if side != ClearSide::Left {
            self.floats[1] = 0.0;
        }
    }
}

/// How a child of a block sits next to the floats before it: its lines follow them, its own
/// formatting context keeps clear of them, or its box runs under them.
#[derive(Clone, Copy)]
pub(crate) enum BesideFloats {
    Line,
    Context,
    Overlap,
}

pub(crate) fn beside_floats(
    ctx: &LayoutCtx<'_>,
    box_id: BoxId,
    kind: BoxKind,
    style: &BoxStyle,
) -> BesideFloats {
    match kind {
        BoxKind::AnonymousBlock => BesideFloats::Line,
        BoxKind::Block if crate::fc::fieldset::is_fieldset(ctx, box_id) => BesideFloats::Context,
        _ => beside_floats_of(kind, style),
    }
}
pub(crate) fn beside_floats_of(kind: BoxKind, style: &BoxStyle) -> BesideFloats {
    match kind {
        BoxKind::Block if !establishes_bfc(style, style.is_multicol()) => BesideFloats::Overlap,
        _ => BesideFloats::Context,
    }
}

/// Quirks mode counts the padding and border of a table cell in its height.
pub(crate) fn cell_block_sizing(
    kind: BoxKind,
    style: &BoxStyle,
    space: &ConstraintSpace,
) -> BoxSizing {
    if kind == BoxKind::TableCell && space.quirks_mode {
        BoxSizing::BorderBox
    } else {
        style.box_sizing
    }
}

pub(crate) fn explicit_block_size(
    style: &BoxStyle,
    space: &ConstraintSpace,
    pb_block: f32,
    mode: WritingMode,
) -> Option<f32> {
    let basis = height_basis(space);
    let (size, min, max) = if mode.is_vertical() {
        (style.width, style.min_width(), style.max_width())
    } else {
        (style.height, style.min_height(), style.max_height())
    };
    let min = bound_content(min, basis, pb_block, style.box_sizing)
        .unwrap_or(0.0)
        .max(0.0);
    let max = bound_content(max, basis, pb_block, style.box_sizing)
        .unwrap_or(f32::INFINITY)
        .max(min);
    bound_content(size, basis, pb_block, style.box_sizing).map(|size| size.max(min).min(max))
}

/// What percentage heights in a box resolve against while its inline sizes are measured: its
/// own height, or its container's for an anonymous box, which has no height of its own.
pub(crate) fn intrinsic_block_basis(
    kind: BoxKind,
    style: &BoxStyle,
    space: &ConstraintSpace,
    pb_block: f32,
    mode: WritingMode,
) -> Option<f32> {
    if kind == BoxKind::AnonymousBlock {
        return space.pct_block;
    }
    let from_space = (space.definite_block || space.quirks_mode)
        .then(|| space.pct_block.or(space.fixed_block))
        .flatten();
    explicit_block_size(style, space, pb_block, mode).or(from_space)
}

pub(crate) fn style_uses_room(style: &BoxStyle) -> bool {
    let room = |value: LengthPctAuto| {
        value.has_percentage() || matches!(value, LengthPctAuto::CalcSize { .. })
    };
    style.writing_mode.is_vertical()
        || style
            .padding()
            .iter()
            .any(|value| !matches!(value, LengthPct::Px(_)))
        || style.margin.iter().any(|value| value.has_percentage())
        || room(style.width)
        || room(style.min_width())
        || room(style.max_width())
        || room(style.height)
        || room(style.min_height())
        || room(style.max_height())
}

/// Measure the content-box min-content and max-content inline sizes of a block.
pub fn measure_block(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> IntrinsicSizes {
    let boxes = ctx.boxes;
    let Some(node) = boxes.get(box_id) else {
        return IntrinsicSizes::default();
    };
    let node_style = boxes.style_by_id(node.style_id);
    let mode = node_style.writing_mode;
    let dir = node_style.direction;
    if style_uses_room(node_style)
        || (space.quirks_mode && crate::fc::given_height::follows_container(node_style))
    {
        ctx.reads_room = true;
    }
    let local_space;
    let space = if space.writing_mode != mode || space.direction != dir {
        local_space = reproject_space(space, mode, dir);
        &local_space
    } else {
        space
    };
    let basis = inline_basis(space);
    let edges = resolve_edges(node_style, basis, mode, dir);
    let pb_inline = logical_inline_extent(&edges);
    let pb_block = logical_block_extent(&edges);
    let explicit_block = explicit_block_size(node_style, space, pb_block, mode);
    let mut child_space = space.clone();
    child_space.pct_block = intrinsic_block_basis(node.kind, node_style, space, pb_block, mode);
    child_space.definite_block = false;
    child_space.orthogonal = false;
    child_space.ignore_preferred_inline = false;
    let mut accum = IntrinsicAccum::default();
    if node_style.has_inline_size_containment() {
        let intrinsic = node_style.contain_intrinsic_inline(mode);
        accum.min = intrinsic;
        accum.max = intrinsic;
    } else {
        for child in boxes.children(box_id) {
            let Some(child_node) = boxes.get(child) else {
                continue;
            };
            let child_style = boxes.style_by_id(child_node.style_id);
            if is_out_of_flow(child_style) {
                continue;
            }
            if matches!(child_style.float, FloatSide::Left | FloatSide::Right)
                || child_style.writing_mode.is_vertical() != mode.is_vertical()
                || child_style
                    .padding()
                    .iter()
                    .any(|value| !matches!(value, LengthPct::Px(_)))
                || child_style
                    .margin
                    .iter()
                    .any(|value| value.has_percentage())
            {
                ctx.reads_room = true;
            }
            // Their percentages count from the width being measured, so they add nothing.
            let child_edges = resolve_edges(child_style, 0.0, mode, dir);
            let outer_pb = logical_inline_extent(&child_edges);
            let margin = child_edges.logical.margin;
            let margins = [
                margin.inline_start.unwrap_or(0.0),
                margin.inline_end.unwrap_or(0.0),
            ];
            let floats = accum.floats[0] + accum.floats[1];
            if floats > 0.0
                && child_node.kind == BoxKind::AnonymousBlock
                && ctx.has_only_inline_children(child)
            {
                let (sizes, run) =
                    crate::fc::inline::measure_beside_floats(ctx, child, &child_space, floats);
                // Content without a width keeps the floats around it on one line.
                if run != floats || sizes.max_content > floats {
                    accum.add_lines(sizes, run);
                }
                continue;
            }
            let (min, max) = if child_style.writing_mode.is_vertical() != mode.is_vertical() {
                let block = orthogonal_inline_contribution(ctx, child, child_style, &child_space);
                (block, block)
            } else {
                let intrinsic = measure_box(ctx, child, &child_space);
                (
                    intrinsic.min_content.max(0.0) + outer_pb,
                    intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb,
                )
            };
            accum.add(
                child_style,
                margins,
                min,
                max,
                beside_floats(ctx, child, child_node.kind, child_style),
                dir,
            );
        }
    }
    let inline_style = if mode.is_vertical() {
        node_style.height
    } else {
        node_style.width
    };
    if let (true, Some(ratio), Some(block)) = (
        inline_style.is_auto_sizing(),
        node_style.aspect_ratio(),
        explicit_block,
    ) {
        let border_box = ratio_border_box(node_style);
        let inline = ratio_inline_from_block(
            ratio,
            block,
            pb_inline,
            pb_block,
            mode.is_vertical(),
            border_box,
        );
        (accum.min, accum.max) = (inline, inline);
    }
    finalize_intrinsic(
        node_style,
        space.pct_inline,
        pb_inline,
        accum,
        mode,
        space.ignore_preferred_inline,
    )
}

pub(super) fn measure_box(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> IntrinsicSizes {
    ctx.measure_intrinsic(box_id, space)
}

/// A child on the other axis adds its border-box block size along the container's inline axis.
#[inline(never)]
fn orthogonal_inline_contribution(
    ctx: &mut LayoutCtx<'_>,
    child: BoxId,
    child_style: &BoxStyle,
    child_space: &ConstraintSpace,
) -> f32 {
    let space = reproject_space(child_space, child_style.writing_mode, child_style.direction);
    measure_orthogonal_block(ctx, child, child_style, &space)
}

pub(crate) fn measure_orthogonal_block(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    style: &BoxStyle,
    space: &ConstraintSpace,
) -> f32 {
    let intrinsic = ctx.measure_intrinsic(box_id, space);
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let edges = resolve_edges(style, basis, style.writing_mode, style.direction);
    let margin = edges.logical.margin;
    let outer = logical_inline_extent(&edges)
        + margin.inline_start.unwrap_or(0.0)
        + margin.inline_end.unwrap_or(0.0);
    let inline = orthogonal_fit(
        ctx,
        intrinsic,
        style.writing_mode.is_vertical(),
        space.pct_inline,
        outer,
    );
    let mut cs = space.clone();
    cs.writing_mode = style.writing_mode;
    cs.direction = style.direction;
    cs.available = LogicalSize {
        inline,
        block: space.available.block.max(0.0),
    };
    cs.pct_inline = Some(inline);
    cs.pct_block = None;
    cs.fixed_inline = Some(inline);
    cs.fixed_block = None;
    cs.used_inline = Some(inline);
    cs.used_block = None;
    cs.definite_block = false;
    cs.is_new_bfc = true;
    cs.orthogonal = false;
    cs.ignore_preferred_inline = false;
    cs.set_subgrid_cols(None);
    cs.set_subgrid_rows(None);
    cs.set_subgrid_gaps(None);
    ctx.probe(box_id, &cs).block_size(style.writing_mode)
}

pub(crate) fn finalize_intrinsic(
    style: &BoxStyle,
    basis: Option<f32>,
    pb_inline: f32,
    mut accum: IntrinsicAccum,
    mode: WritingMode,
    ignore_inline_style: bool,
) -> IntrinsicSizes {
    let inline_style = if mode.is_vertical() {
        style.height
    } else {
        style.width
    };
    let min_inline = if mode.is_vertical() {
        style.min_height()
    } else {
        style.min_width()
    };
    let max_inline = if mode.is_vertical() {
        style.max_height()
    } else {
        style.max_width()
    };
    let inline_auto = matches!(
        inline_style,
        LengthPctAuto::Auto
            | LengthPctAuto::Stretch
            | LengthPctAuto::MinContent
            | LengthPctAuto::MaxContent
            | LengthPctAuto::FitContent
            | LengthPctAuto::CalcSize { .. }
    );
    if !ignore_inline_style && inline_auto && style.is_multicol() {
        let count = style.column_count() as f32;
        let gap = || {
            if style.column_gap_normal() {
                style.font_size.max(0.0)
            } else {
                style.column_gap().resolve_or_zero(None).max(0.0)
            }
        };
        if let Some(width) = style.column_width().map(|width| width.max(0.0)) {
            accum.min = accum.min.min(width);
            if count > 1.0 {
                let column = accum.max.max(width);
                accum.max = column * count + gap() * (count - 1.0);
            } else {
                accum.max = accum.max.max(width);
            }
        } else if count > 1.0 {
            let scale = |value: f32| value * count + gap() * (count - 1.0);
            accum.min = scale(accum.min);
            accum.max = scale(accum.max);
        }
    }
    accum.min = accum.min.max(accum.spanning[0]);
    accum.max = accum.max.max(accum.spanning[1]);
    let available = basis.unwrap_or(accum.max.max(accum.min));
    let calc_size = |value: LengthPctAuto, auto_content: f32| {
        if value.is_auto_basis_calc() {
            Some(value.calc_size_auto(auto_content, pb_inline, style.box_sizing, basis))
        } else {
            value
                .calc_size_basis(accum.min, accum.max.max(accum.min), available, basis)
                .map(|resolved| to_content_size(resolved, pb_inline, style.box_sizing))
        }
    };
    let calc_bounds = if ignore_inline_style {
        None
    } else if inline_style.is_auto_basis_calc() {
        let max_content = accum.max.max(accum.min);
        Some((
            inline_style.calc_size_auto(accum.min, pb_inline, style.box_sizing, basis),
            inline_style.calc_size_auto(max_content, pb_inline, style.box_sizing, basis),
        ))
    } else {
        let max_content = accum.max.max(accum.min);
        let lo = inline_style.calc_size_basis(accum.min, accum.min, accum.min, basis);
        let hi = inline_style.calc_size_basis(accum.min, max_content, max_content, basis);
        lo.zip(hi).map(|(lo, hi)| {
            (
                to_content_size(lo, pb_inline, style.box_sizing),
                to_content_size(hi, pb_inline, style.box_sizing),
            )
        })
    };
    let explicit = if ignore_inline_style || inline_style.has_percentage() {
        None
    } else {
        bound_content(inline_style, basis, pb_inline, style.box_sizing)
    };
    let (mut min, mut max) = match (calc_bounds, explicit) {
        (Some((lo, hi)), _) => (lo, hi),
        (None, Some(width)) => (width, width),
        (None, None) => (accum.min, accum.max.max(accum.min)),
    };
    let min_w = if let Some(width) = calc_size(min_inline, 0.0) {
        width.max(0.0)
    } else if min_inline.has_percentage() {
        0.0
    } else {
        bound_content(min_inline, basis, pb_inline, style.box_sizing)
            .unwrap_or(0.0)
            .max(0.0)
    };
    let max_w = (if let Some(width) = calc_size(max_inline, f32::INFINITY) {
        width
    } else if max_inline.has_percentage() {
        f32::INFINITY
    } else {
        bound_content(max_inline, basis, pb_inline, style.box_sizing).unwrap_or(f32::INFINITY)
    })
    .max(min_w);
    min = min.max(min_w).min(max_w).max(0.0);
    max = max.max(min).max(min_w).min(max_w).max(min);
    IntrinsicSizes {
        min_content: min,
        max_content: max,
    }
}
