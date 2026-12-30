// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Routing out-of-flow children of a grid to their containing blocks.

use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, OofCandidate, OofStaticPosition};
use crate::fc::{border_box_size, physical_edges, LayoutCtx};
use crate::geometry::{
    Direction, LogicalPoint, LogicalRect, LogicalSize, PhysicalRect, PhysicalSize, WritingMode,
};
use crate::style_extract::{AlignValue, BoxStyle, PositionKind};
use crate::BoxId;
use super::{
    add, align_offset, alignment_replaced, area_span, axis_line, axis_value, effective_safe,
    logical, named_span_backward, named_span_forward, Axis, AxisLine, Item, LineIndex,
    OofGridContext, EPSILON,
};

fn oof_axis_lines(
    style: &BoxStyle,
    axis: Axis,
    names: &LineIndex<'_>,
    explicit: usize,
    tracks: usize,
    offset: usize,
) -> (Option<isize>, Option<isize>) {
    let (named_start, named_end) = match (axis, style.grid_rare()) {
        (Axis::Columns, Some(grid)) => (grid.col_start.as_ref(), grid.col_end.as_ref()),
        (Axis::Rows, Some(grid)) => (grid.row_start.as_ref(), grid.row_end.as_ref()),
        _ => (None, None),
    };
    let lines = match axis {
        Axis::Columns => style.grid_column(),
        Axis::Rows => style.grid_row(),
    };
    let a = axis_line(lines.0, named_start, names, explicit, true);
    let b = axis_line(lines.1, named_end, names, explicit, false);
    // Lines count from the explicit grid, and implicit tracks may lie on both sides of it.
    let first = -(offset as isize);
    let last = (tracks as isize - offset as isize).max(explicit as isize);
    let in_range = |v: isize| (v >= first && v <= last).then_some(v);
    match (a, b) {
        (AxisLine::Line(x), AxisLine::Line(y)) => {
            let (lo, hi) = if y < x { (y, x) } else { (x, y) };
            if lo == hi {
                match in_range(lo) {
                    Some(s) if s < last => (Some(s), Some(s + 1)),
                    Some(s) => (Some(s), None),
                    None => (None, None),
                }
            } else {
                (in_range(lo), in_range(hi))
            }
        }
        (AxisLine::Line(x), AxisLine::Span { count, name }) => {
            let span = name.map_or(count, |n| named_span_forward(x, count, &n, names));
            (in_range(x), in_range(x + span as isize))
        }
        (AxisLine::Span { count, name }, AxisLine::Line(y)) => {
            let span = name.map_or(count, |n| named_span_backward(y, count, &n, names));
            (in_range(y - span as isize), in_range(y))
        }
        (AxisLine::Line(x), _) => (in_range(x), None),
        (_, AxisLine::Line(y)) => (None, in_range(y)),
        _ => (None, None),
    }
}

/// Position of one side of a grid line. An area that ends at a line stops where the track before
/// it ends; one that starts there begins at the next track, past any gap or alignment space.
fn line_edge(
    line: isize,
    is_end: bool,
    sizes: &[f32],
    positions: &[f32],
    offset: usize,
    origin: f32,
) -> f32 {
    if sizes.is_empty() {
        return origin;
    }
    let index = usize::try_from(line + offset as isize)
        .unwrap_or(0)
        .min(sizes.len());
    let track_end = |i: usize| {
        positions.get(i).copied().unwrap_or(origin) + sizes.get(i).copied().unwrap_or(0.0)
    };
    if index == 0 {
        return positions.first().copied().unwrap_or(origin);
    }
    if is_end || index == sizes.len() {
        return track_end(index - 1);
    }
    positions.get(index).copied().unwrap_or(origin)
}

#[allow(clippy::too_many_arguments)]
fn axis_oof_interval(
    sizes: &[f32],
    positions: &[f32],
    gap: f32,
    origin: f32,
    pad_start: f32,
    pad_end: f32,
    offset: usize,
    lines: (Option<isize>, Option<isize>),
    item_start: usize,
    item_span: usize,
) -> (f32, f32, bool) {
    match lines {
        (Some(_), Some(_)) => {
            let (start, size) = area_span(sizes, positions, item_start, item_span, gap, origin);
            (start, size, true)
        }
        (Some(s), None) => {
            let pos = line_edge(s, false, sizes, positions, offset, origin);
            (pos, (pad_end - pos).max(0.0), true)
        }
        (None, Some(e)) => {
            let pos = line_edge(e, true, sizes, positions, offset, origin);
            (pad_start, (pos - pad_start).max(0.0), true)
        }
        (None, None) => (pad_start, (pad_end - pad_start).max(0.0), false),
    }
}

pub(super) fn route_oof(ctx: &mut LayoutCtx<'_>, items: &[Item], grid: &OofGridContext<'_>) {
    let pb_log = LogicalPoint {
        inline: grid.origin.inline - grid.padding_start.inline,
        block: grid.origin.block - grid.padding_start.block,
    };
    let pad_size = PhysicalSize {
        width: grid.padding_box.width,
        height: grid.padding_box.height,
    }
    .to_logical(grid.mode);
    let pad_i_end = pb_log.inline + pad_size.inline;
    let pad_b_end = pb_log.block + pad_size.block;
    for i in items {
        let Some(node) = ctx.boxes.get(i.id) else {
            continue;
        };
        let kind = node.kind;
        let child_style = ctx.boxes.style_by_id(node.style_id).clone();
        let child_mode = child_style.writing_mode;
        let replaced = alignment_replaced(ctx, i.id);
        let (ja, ja_safe) = effective_safe(
            child_style.justify_self(),
            grid.justify_items,
            replaced,
            child_style.justify_self_safe(),
            grid.justify_items_safe,
        );
        let (aa, aa_safe) = effective_safe(
            child_style.align_self(),
            grid.align_items,
            replaced,
            child_style.align_self_safe(),
            grid.align_items_safe,
        );
        let fixed = child_style.position == PositionKind::Fixed;
        let is_cb = if fixed { grid.fixed_cb } else { grid.abs_cb };
        let col_lines = oof_axis_lines(
            &child_style,
            Axis::Columns,
            &grid.col_lines,
            grid.explicit_cols,
            grid.cols.len(),
            grid.col_offset,
        );
        let row_lines = oof_axis_lines(
            &child_style,
            Axis::Rows,
            &grid.row_lines,
            grid.explicit_rows,
            grid.rows.len(),
            grid.row_offset,
        );
        let (col_area, col_size, col_placed) = axis_oof_interval(
            grid.cols,
            grid.col_positions,
            grid.col_gap,
            grid.origin.inline,
            pb_log.inline,
            pad_i_end,
            grid.col_offset,
            col_lines,
            i.x,
            i.col.span,
        );
        let (row_area, row_size, row_placed) = axis_oof_interval(
            grid.rows,
            grid.row_positions,
            grid.row_gap,
            grid.origin.block,
            pb_log.block,
            pad_b_end,
            grid.row_offset,
            row_lines,
            i.y,
            i.row.span,
        );
        let cb_rect = if is_cb {
            LogicalRect {
                origin: LogicalPoint {
                    inline: col_area,
                    block: row_area,
                },
                size: LogicalSize {
                    inline: col_size,
                    block: row_size,
                },
            }
            .to_physical(grid.physical, grid.mode, grid.direction)
        } else {
            grid.padding_box
        };
        let cb_logical = PhysicalSize {
            width: cb_rect.width,
            height: cb_rect.height,
        }
        .to_logical(grid.mode);
        let (static_i, static_i_size) = if is_cb {
            (col_area, col_size)
        } else {
            (grid.origin.inline, grid.content.inline)
        };
        let (static_b, static_b_size) = if is_cb {
            (row_area, row_size)
        } else {
            (grid.origin.block, grid.content.block)
        };
        let (child_i, child_b) = oof_child_size(
            ctx,
            i.id,
            &child_style,
            kind,
            grid.mode,
            grid.direction,
            cb_rect,
            cb_logical.inline,
            cb_logical.block,
        );
        let basis = Some(if grid.mode.is_vertical() {
            cb_rect.height
        } else {
            cb_rect.width
        });
        let margin = child_style
            .margin
            .map(|v| v.resolve(basis).filter(|n| n.is_finite()).unwrap_or(0.0));
        let lm = physical_edges(margin).to_logical(grid.mode, grid.direction);
        let child_w = child_i.unwrap_or(0.0);
        let child_h = child_b.unwrap_or(0.0);
        let margin_i = lm.inline_start + lm.inline_end;
        let margin_b = lm.block_start + lm.block_end;
        let align_i = align_offset(
            ja,
            static_i_size - (child_w + margin_i),
            true,
            false,
            grid.mode,
            grid.direction,
            child_mode,
            child_style.direction,
        );
        let align_b = align_offset(
            aa,
            static_b_size - (child_h + margin_b),
            false,
            false,
            grid.mode,
            grid.direction,
            child_mode,
            child_style.direction,
        );
        let size = LogicalSize {
            inline: child_w + margin_i,
            block: child_h + margin_b,
        };
        let mut origin_i = static_i + align_i;
        let mut origin_b = static_b + align_b;
        let mut center_i = matches!(ja, AlignValue::Center).then(|| static_i + static_i_size * 0.5);
        let mut center_b = matches!(aa, AlignValue::Center).then(|| static_b + static_b_size * 0.5);
        let (align_i, align_i_size) = if is_cb && col_placed {
            (col_area, col_size)
        } else {
            (pb_log.inline, pad_size.inline)
        };
        let (align_b, align_b_size) = if is_cb && row_placed {
            (row_area, row_size)
        } else {
            (pb_log.block, pad_size.block)
        };
        if ja_safe
            && matches!(ja, AlignValue::End | AlignValue::Center)
            && (origin_i < align_i - EPSILON
                || origin_i + size.inline > align_i + align_i_size + EPSILON)
        {
            origin_i = align_i;
            center_i = None;
        }
        if aa_safe
            && matches!(aa, AlignValue::End | AlignValue::Center)
            && (origin_b < align_b - EPSILON
                || origin_b + size.block > align_b + align_b_size + EPSILON)
        {
            origin_b = align_b;
            center_b = None;
        }
        let desired = LogicalRect {
            origin: LogicalPoint {
                inline: origin_i,
                block: origin_b,
            },
            size,
        }
        .to_physical(grid.physical, grid.mode, grid.direction);
        let center_phys = LogicalRect {
            origin: LogicalPoint {
                inline: center_i.unwrap_or(0.0),
                block: center_b.unwrap_or(0.0),
            },
            size: LogicalSize::default(),
        }
        .to_physical(grid.physical, grid.mode, grid.direction);
        let (x_center, y_center) = if grid.mode.is_vertical() {
            (
                center_b.map(|_| center_phys.x),
                center_i.map(|_| center_phys.y),
            )
        } else {
            (
                center_i.map(|_| center_phys.x),
                center_b.map(|_| center_phys.y),
            )
        };
        let static_pos = OofStaticPosition {
            x: desired.x,
            y: desired.y,
            x_center,
            y_center,
            ..OofStaticPosition::default()
        };
        let candidate = OofCandidate::new(i.id, static_pos, fixed);
        ctx.oof_candidates
            .push(candidate.with_containing_rect(grid.container, cb_rect));
    }
}

pub(super) fn route_descendant_oof(
    ctx: &mut LayoutCtx<'_>,
    mark: usize,
    grid: &OofGridContext<'_>,
) {
    if !grid.abs_cb || mark >= ctx.oof_candidates.len() {
        return;
    }
    let pb_log = LogicalPoint {
        inline: grid.origin.inline - grid.padding_start.inline,
        block: grid.origin.block - grid.padding_start.block,
    };
    let pad_size = PhysicalSize {
        width: grid.padding_box.width,
        height: grid.padding_box.height,
    }
    .to_logical(grid.mode);
    let pad_i_end = pb_log.inline + pad_size.inline;
    let pad_b_end = pb_log.block + pad_size.block;
    for idx in mark..ctx.oof_candidates.len() {
        let candidate = ctx.oof_candidates[idx];
        if candidate.is_fixed {
            continue;
        }
        let Some(node) = ctx.boxes.get(candidate.box_id) else {
            continue;
        };
        let s = ctx.boxes.style_by_id(node.style_id);
        let col_lines = oof_axis_lines(
            &s,
            Axis::Columns,
            &grid.col_lines,
            grid.explicit_cols,
            grid.cols.len(),
            grid.col_offset,
        );
        let row_lines = oof_axis_lines(
            &s,
            Axis::Rows,
            &grid.row_lines,
            grid.explicit_rows,
            grid.rows.len(),
            grid.row_offset,
        );
        if col_lines == (None, None) && row_lines == (None, None) {
            continue;
        }
        let (col_start, col_span) = match col_lines {
            (Some(a), Some(b)) => (grid.col_offset + a.max(0) as usize, (b - a).max(1) as usize),
            _ => (0, 1),
        };
        let (row_start, row_span) = match row_lines {
            (Some(a), Some(b)) => (grid.row_offset + a.max(0) as usize, (b - a).max(1) as usize),
            _ => (0, 1),
        };
        let (col_area, col_size, _) = axis_oof_interval(
            grid.cols,
            grid.col_positions,
            grid.col_gap,
            grid.origin.inline,
            pb_log.inline,
            pad_i_end,
            grid.col_offset,
            col_lines,
            col_start,
            col_span,
        );
        let (row_area, row_size, _) = axis_oof_interval(
            grid.rows,
            grid.row_positions,
            grid.row_gap,
            grid.origin.block,
            pb_log.block,
            pad_b_end,
            grid.row_offset,
            row_lines,
            row_start,
            row_span,
        );
        let cb_rect = LogicalRect {
            origin: LogicalPoint {
                inline: col_area,
                block: row_area,
            },
            size: LogicalSize {
                inline: col_size,
                block: row_size,
            },
        }
        .to_physical(grid.physical, grid.mode, grid.direction);
        ctx.oof_candidates[idx] = candidate.with_containing_rect(grid.container, cb_rect);
    }
}

#[allow(clippy::too_many_arguments)]
fn oof_child_size(
    ctx: &mut LayoutCtx<'_>,
    id: BoxId,
    style: &BoxStyle,
    kind: BoxKind,
    mode: WritingMode,
    dir: Direction,
    cb: PhysicalRect,
    area_i: f32,
    area_b: f32,
) -> (Option<f32>, Option<f32>) {
    if kind == BoxKind::Replaced {
        let space = ConstraintSpace::for_viewport(
            cb.width.max(0.0),
            cb.height.max(0.0),
            style.writing_mode,
            style.direction,
            false,
        );
        let meta = crate::fc::replaced_oof::metadata_in(ctx, id, &space);
        let size = crate::fc::replaced_oof::resolve_replaced_size(style, &meta, &space);
        let logical = size.to_logical(mode);
        return (Some(logical.inline), Some(logical.block));
    }
    let mut inline = oof_axis_size(style, mode, dir, Axis::Columns, area_i);
    let mut block = oof_axis_size(style, mode, dir, Axis::Rows, area_b);
    if inline.is_none() || block.is_none() {
        let basis = if style.writing_mode.is_vertical() {
            cb.height
        } else {
            cb.width
        };
        let padding = style
            .padding()
            .map(|v| v.resolve_or_zero(Some(basis)).max(0.0));
        let border = style.border.map(|v| v.max(0.0));
        let [pt, pr, pb, pl] = padding;
        let [bt, br, bb, bl] = border;
        let (extra_w, extra_h) = (pl + pr + bl + br, pt + pb + bt + bb);
        let margin = style.margin.map(|v| {
            v.resolve(Some(basis))
                .filter(|n| n.is_finite())
                .unwrap_or(0.0)
        });
        let [mt, mr, mb, ml] = margin;
        let mut content_w = inline.map(|v| (v - extra_w).max(0.0));
        let mut content_h = block.map(|v| (v - extra_h).max(0.0));
        if style.writing_mode.is_vertical() {
            if content_h.is_none() {
                let available = (cb.height - mt - mb - extra_h).max(0.0);
                content_h = Some(crate::fc::replaced_oof::shrink_inline_size(
                    ctx, id, cb.width, cb.height, style, available,
                ));
            }
        } else if content_w.is_none() {
            let available = (cb.width - ml - mr - extra_w).max(0.0);
            content_w = Some(crate::fc::replaced_oof::shrink_inline_size(
                ctx, id, cb.width, cb.height, style, available,
            ));
        }
        let space = crate::fc::replaced_oof::child_constraint_space(
            cb,
            style,
            content_w,
            content_h,
            content_h.is_some(),
        );
        let logical = ctx.probe(id, &space).size.to_logical(mode);
        inline = inline.or(Some(logical.inline));
        block = block.or(Some(logical.block));
    }
    (inline, block)
}

fn oof_axis_size(
    s: &BoxStyle,
    mode: WritingMode,
    dir: Direction,
    axis: Axis,
    basis: f32,
) -> Option<f32> {
    let value = axis_value(s, mode, axis)
        .resolve(Some(basis))
        .filter(|v| v.is_finite())?;
    let p = s.padding().map(|v| v.resolve_or_zero(Some(basis)).max(0.0));
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let inset = if axis == Axis::Columns {
        pb.inline_start + pb.inline_end
    } else {
        pb.block_start + pb.block_end
    };
    Some(border_box_size(value, inset, s.box_sizing))
}
