// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Grid track sizing, placement, and fragment construction.

use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, ExclusionSpace, SubgridGaps, SubgridTracks};
use crate::fc::align::{effective, PhysSide};
use crate::fc::block::{ratio_block_from_inline, ratio_border_box, solve_auto_margins};
use crate::fc::{is_out_of_flow as is_oof, physical_edges, rect, union_rect, LayoutCtx};
use crate::fragment::{DetailedGridInfo, FragmentInit, FragmentPayload};
use crate::geometry::{
    Direction, IntrinsicSizes, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges,
    PhysicalRect, PhysicalSize, WritingMode,
};
use crate::sort::{ordered_i32, sort_keyed, stable_by};
use crate::style_extract::{
    AlignValue, BoxStyle, DisplayMode, GridTrackList, LengthPctAuto, PositionKind, TrackSize,
};
use crate::{BoxId, FragmentId};

/// Author line numbers and spans are clamped so dense track storage stays bounded.
const MAX_GRID_LINE: usize = 10_000;
const EPSILON: f32 = 1.0e-4;
static AUTO_TRACK: TrackSize = TrackSize::Auto;

mod alignment;
mod auto_fit;
mod auto_rows;
mod axis_lines;
mod box_size;
mod contribution;
mod item_baselines;
mod items;
mod layout_item;
mod lent_names;
mod line_names;
mod oof;
mod placement;
mod ratio_items;
mod row_tracks;
mod sizing;
mod subgrid_items;
mod subgrid_slice;
mod track_list;
mod tracks;
#[cfg(test)]
mod span_order;
#[cfg(test)]
mod subgrid_gaps;
pub(crate) mod shared_baselines;
use alignment::{align_offset, alignment_replaced};
pub(crate) use alignment::{
    auto_count, auto_margins, effective_safe, fit_content_inline, positions_aligned,
};
use auto_fit::expand_collapsed_tracks;
pub(crate) use auto_fit::{apply_auto_fit_collapse, collapsed_auto_fit};
use auto_rows::{area_space, leave_height_open, measure_auto_row_heights};
pub(crate) use auto_rows::Tried;
use axis_lines::{
    axis_line, clamp_placed, clamp_to_subgrid, named_span_backward, named_span_forward, AxisLine,
    LineIndex,
};
pub(crate) use axis_lines::resolve_axis;
use box_size::{
    clamp_container_content, container_size, container_size_forced, finite, inline_from_block,
};
pub(crate) use box_size::{add, border_size, clamp, content_size, edges, logical, logical_margins};
use contribution::{contribution, transferred_inline_min};
pub(crate) use contribution::{axis_max, axis_min, axis_value, resolve_non_pct};
use item_baselines::{col_inline_baselines, container_baseline, row_baselines};
use items::{
    collect, merge_inherited_names, probe_orthogonal_block, probe_orthogonal_item,
    row_subgrid_space,
};
use layout_item::{layout_item, ItemLayoutInput};
use lent_names::{lend_names, placed_tracks, unsized_tracks, Lines, ParentLines, ParentTracks};
use line_names::{collapse_auto_fit_names, merge_subgrid_names, slice_line_names, subgrid_line_names};
pub(crate) use line_names::axis_line_names;
use oof::{route_descendant_oof, route_oof};
use placement::{normalize, offsets, place};
use ratio_items::{rowless_inline_size, stretches_explicitly, RatioItem, RowlessInline};
pub(crate) use row_tracks::{item_row_tracks, row_span_basis, span_size};
use row_tracks::{area_span, definite_row_sizes, fixed_row_tracks, row_span_size};
pub(crate) use sizing::{rows_are_fixed, size_tracks};
use shared_baselines::{
    apply_shared, collect_shared, grow_columns_for_baselines, has_inline_baseline,
    inline_baseline_group, raise_tables, record_shared, table_base,
};
use subgrid_items::{collect_subgrid_items, map_axis, RootGrid, RootTracks};
use subgrid_slice::{
    gap_extra_at, push_gap_entry, reverse_subgrid, slice_gutter, subgrid_slice, without_edge_gaps,
};
pub(crate) use track_list::{
    area_extent, auto_repeat_iterations, auto_tracks, expanded_tracks, track_count, track_pct,
};
use track_list::{fixed_track_px, is_subgrid_in, percent_length, subgrid, subgrid_content_tracks};
pub(crate) use tracks::{covered, is_flexible, tracks, tracks_from_defs, OwnColumn};
use tracks::{base_total, track_total};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Axis {
    Columns,
    Rows,
}
#[derive(Clone, Copy)]
pub(crate) enum Sizing {
    Fixed(f32),
    Auto,
    MinContent,
    MaxContent,
    FitContent(f32),
    Fr(f32),
}
#[derive(Clone, Copy)]
pub(crate) struct Track {
    base: f32,
    limit: f32,
    open_limit: bool,
    pub(crate) min: Sizing,
    pub(crate) max: Sizing,
    fr: f32,
    stretch: bool,
    /// The grid track where this entry starts, and how many equal tracks it stands for.
    start: usize,
    count: usize,
}
#[derive(Clone, Copy, Default)]
pub(crate) struct Placement {
    pub(crate) start: Option<isize>,
    pub(crate) span: usize,
}
#[derive(Clone, Copy, Default)]
pub(crate) struct Contribution {
    pub(crate) min_i: f32,
    pub(crate) max_i: f32,
    pub(crate) min_b: f32,
    pub(crate) max_b: f32,
    pub(crate) natural_b: Option<f32>,
    pub(crate) inline_auto: bool,
    pub(crate) block_auto: bool,
    pub(crate) zero_min_i: Option<f32>,
    pub(crate) zero_min_b: Option<f32>,
    /// The least size the item needs on each axis when that does not depend on its content.
    pub(crate) floor_i: Option<f32>,
    pub(crate) floor_b: Option<f32>,
    /// Column size the item's inline baseline group needs. It widens the column, not the item.
    pub(crate) baseline_i: f32,
    /// Width of a table with the percentages of its columns. It widens the item, not the column.
    pub(crate) widest_i: Option<f32>,
}
#[derive(Clone)]
pub(crate) struct Item {
    pub(crate) id: BoxId,
    pub(crate) col: Placement,
    pub(crate) row: Placement,
    pub(crate) x: usize,
    pub(crate) y: usize,
    pub(crate) contribution: Contribution,
    pub(crate) skip_cols: bool,
    pub(crate) skip_rows: bool,
    pub(crate) overflow_line: Option<isize>,
    pub(crate) inset_i: f32,
    pub(crate) extra_b: f32,
    pub(crate) frame_b: f32,
    pub(crate) frame_i: f32,
    pub(crate) inherited_rows: bool,
    /// Sizes of the column that the item has in its subgrid, and its own smallest and largest
    /// width, if that column is not one of the root grid.
    pub(crate) own_col: Option<OwnColumn>,
    pub(crate) tried: Option<Tried>,
}
#[derive(Clone, Copy)]
struct AutoRowCols<'a> {
    cols: &'a [f32],
    gap_c: f32,
    col_names: &'a [Vec<String>],
    gap_r: f32,
    origin_b: f32,
}
#[derive(Clone, Copy)]
pub(crate) struct ItemSet<'a> {
    pub(crate) items: &'a [Item],
    pub(crate) extra: &'a [Item],
}
pub(crate) struct GridSize {
    pub(crate) rows: usize,
    pub(crate) cols: usize,
}
struct Laid {
    id: FragmentId,
    row: usize,
    last_row: usize,
    col: usize,
    last_col: usize,
    mode: WritingMode,
    direction: Direction,
    inline: f32,
    block: f32,
    padding: PhysicalEdges,
    border: PhysicalEdges,
    x: f32,
    y: f32,
    im: [f32; 2],
    bm: [f32; 2],
    area_end: f32,
    area_inline_end: f32,
    align_i: AlignValue,
    align_b: AlignValue,
    baseline: f32,
    last_baseline: f32,
    inline_baseline: f32,
    /// The item shares its inline baseline with the items aligned to the end of its last column.
    inline_end_group: bool,
    rel_x: f32,
    rel_y: f32,
    auto_bm: bool,
}

impl Laid {
    fn inline_baseline_aligned(&self) -> bool {
        matches!(
            self.align_i,
            AlignValue::Baseline | AlignValue::LastBaseline
        )
    }
}
struct OofGridContext<'a> {
    container: BoxId,
    col_positions: &'a [f32],
    row_positions: &'a [f32],
    cols: &'a [f32],
    rows: &'a [f32],
    col_gap: f32,
    row_gap: f32,
    origin: LogicalPoint,
    content: LogicalSize,
    padding_start: LogicalPoint,
    justify_items: AlignValue,
    align_items: AlignValue,
    justify_items_safe: bool,
    align_items_safe: bool,
    mode: WritingMode,
    direction: Direction,
    physical: PhysicalSize,
    padding_box: PhysicalRect,
    abs_cb: bool,
    fixed_cb: bool,
    col_lines: LineIndex<'a>,
    row_lines: LineIndex<'a>,
    explicit_cols: usize,
    explicit_rows: usize,
    col_offset: usize,
    row_offset: usize,
}

/// Measure the grid container's content-box min-content and max-content inline sizes.
pub fn measure_grid(ctx: &mut LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
    let Some(container) = ctx.boxes.get(id) else {
        return IntrinsicSizes::default();
    };
    let style = ctx.boxes.style_by_id(container.style_id);
    let basis = None;
    let transferred = transferred_inline_min(style, space);
    let mode = style.writing_mode;
    let dir = style.direction;
    let p = style
        .padding()
        .map(|v| v.resolve_or_zero(space.pct_block).max(0.0));
    let b = style.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let inset_b = pb.block_start + pb.block_end;
    let col_pb_inline = pb.inline_start + pb.inline_end;
    let col_width = axis_value(style, mode, Axis::Columns);
    let col_min_width = axis_min(style, mode, Axis::Columns);
    let col_max_width = axis_max(style, mode, Axis::Columns);
    let col_content = |v: f32| content_size(style, v.max(0.0), col_pb_inline);
    let col_definite = (!col_width.has_percentage())
        .then(|| col_width.resolve(space.pct_inline))
        .flatten()
        .map(col_content);
    let col_max = col_max_width
        .resolve(space.pct_inline)
        .map(col_content)
        .or_else(|| {
            col_max_width
                .is_auto_basis_calc()
                .then(|| {
                    col_max_width.calc_size_auto(
                        f32::INFINITY,
                        col_pb_inline,
                        style.box_sizing,
                        space.pct_inline,
                    )
                })
                .filter(|v| v.is_finite())
        });
    let col_min = col_min_width
        .resolve(space.pct_inline)
        .map(col_content)
        .or_else(|| {
            col_min_width.is_auto_basis_calc().then(|| {
                col_min_width.calc_size_auto(0.0, col_pb_inline, style.box_sizing, space.pct_inline)
            })
        });
    let col_max_basis = col_definite.or(col_max);
    let col_min_basis = if col_max_basis.is_none() {
        match (transferred, col_min) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, b) => b,
        }
    } else {
        None
    };
    let block_basis = space.pct_block;
    let row_min_height = axis_min(style, mode, Axis::Rows);
    let row_max_height = axis_max(style, mode, Axis::Rows);
    let row_content = |v: f32| content_size(style, v.max(0.0), inset_b);
    let row_max = (!row_max_height.has_percentage())
        .then(|| row_max_height.resolve(block_basis))
        .flatten()
        .map(row_content)
        .or_else(|| {
            row_max_height
                .is_auto_basis_calc()
                .then(|| {
                    row_max_height.calc_size_auto(
                        f32::INFINITY,
                        inset_b,
                        style.box_sizing,
                        block_basis,
                    )
                })
                .filter(|v| v.is_finite())
        });
    let row_min = (!row_min_height.has_percentage())
        .then(|| row_min_height.resolve(block_basis))
        .flatten()
        .map(row_content)
        .or_else(|| {
            row_min_height
                .is_auto_basis_calc()
                .then(|| row_min_height.calc_size_auto(0.0, inset_b, style.box_sizing, block_basis))
        });
    let container_block_basis = axis_value(style, mode, Axis::Rows)
        .resolve(space.pct_block)
        .filter(|v| v.is_finite())
        .map(|v| content_size(style, v.max(0.0), inset_b))
        .or_else(|| space.used_block.filter(|v| v.is_finite()));
    let row_max_basis = container_block_basis.or(row_max);
    let row_min_basis = if row_max_basis.is_none() {
        row_min
    } else {
        None
    };
    let inherited = subgrid(style.grid_template_columns(), space.subgrid_cols.as_ref())
        .map(|t| subgrid_content_tracks(t, style, mode, dir, Axis::Columns, None));
    let gap = inherited.as_ref().map_or_else(
        || style.column_gap().resolve(basis.unwrap_or(0.0)).max(0.0),
        |g| g.gutter,
    );
    let inherited_r = subgrid(style.grid_template_rows(), space.subgrid_rows.as_ref())
        .map(|t| subgrid_content_tracks(t, style, mode, dir, Axis::Rows, space.pct_block));
    let row_gap = inherited_r
        .as_ref()
        .map_or_else(|| style.row_gap().resolve(0.0).max(0.0), |g| g.gutter);
    let col_defs = expanded_tracks(
        style.grid_template_columns(),
        space.pct_inline,
        col_max_basis,
        col_min_basis,
        gap,
    );
    let row_defs = expanded_tracks(
        style.grid_template_rows(),
        block_basis,
        row_max_basis,
        row_min_basis,
        row_gap,
    );
    let nc = track_count(
        style.grid_template_columns(),
        space.subgrid_cols.as_ref(),
        space.pct_inline,
        col_max_basis,
        col_min_basis,
        gap,
    )
    .max(area_extent(style, Axis::Columns));
    let nr = track_count(
        style.grid_template_rows(),
        space.subgrid_rows.as_ref(),
        block_basis,
        row_max_basis,
        row_min_basis,
        row_gap,
    )
    .max(area_extent(style, Axis::Rows));
    let col_auto = auto_repeat_iterations(style, Axis::Columns, col_defs.len());
    let row_auto = auto_repeat_iterations(style, Axis::Rows, row_defs.len());
    let mut col_names = if matches!(style.grid_template_columns(), GridTrackList::Subgrid) {
        subgrid_line_names(style, Axis::Columns, nc)
    } else {
        axis_line_names(style, Axis::Columns, col_defs.len(), col_auto)
    };
    let mut row_names = if matches!(style.grid_template_rows(), GridTrackList::Subgrid) {
        subgrid_line_names(style, Axis::Rows, nr)
    } else {
        axis_line_names(style, Axis::Rows, row_defs.len(), row_auto)
    };
    merge_inherited_names(
        ctx.boxes.subgrid_names(),
        id,
        style,
        &mut col_names,
        &mut row_names,
    );
    let fixed_rows = item_row_tracks(&row_defs, nr, row_gap, container_block_basis);
    let fixed_cols = fixed_row_tracks(&col_defs, space.pct_inline);
    let (mut items, _) = collect(
        ctx,
        id,
        space,
        nc,
        nr,
        &fixed_rows,
        &fixed_cols,
        row_gap,
        gap,
        &col_names,
        &row_names,
        container_block_basis,
    );
    let (ro, co) = offsets(&items);
    let size = place(&mut items, style, nr, nc, ro, co);
    if inherited.is_some() {
        clamp_placed(&mut items, Axis::Columns, nc);
    }
    if inherited_r.is_some() {
        clamp_placed(&mut items, Axis::Rows, nr);
    }
    let mut extra = collect_subgrid_items(
        ctx,
        &mut items,
        &RootGrid {
            id,
            style,
            cols: size.cols,
            rows: size.rows,
            col_names: &col_names,
            row_names: &row_names,
            tracks: RootTracks {
                space,
                fixed_rows: &fixed_rows,
                gap_c: gap,
                gap_r: row_gap,
            },
        },
    );
    let col_auto_tracks = auto_tracks(style, Axis::Columns);
    if has_inline_baseline(ctx, &items, &extra, style) {
        grow_columns_for_baselines(ctx, &mut items, &mut extra, style, space);
    }
    let col_tracks = tracks(
        style.grid_template_columns(),
        col_auto_tracks,
        size.cols,
        co,
        nc,
        basis,
        col_max_basis,
        col_min_basis,
        inherited.as_ref(),
        gap,
    );
    let min = size_tracks(
        col_tracks.clone(),
        ItemSet {
            items: &items,
            extra: &extra,
        },
        Axis::Columns,
        gap,
        None,
        false,
        style.justify_content(),
    );
    let max = size_tracks(
        col_tracks,
        ItemSet {
            items: &items,
            extra: &extra,
        },
        Axis::Columns,
        gap,
        None,
        true,
        style.justify_content(),
    );
    let min_content = min.iter().sum::<f32>() + gap * min.len().saturating_sub(1) as f32;
    let max_content = max.iter().sum::<f32>() + gap * max.len().saturating_sub(1) as f32;
    let (min_content, max_content) = if style.has_inline_size_containment() {
        let intrinsic = style.contain_intrinsic_inline(mode);
        (intrinsic, intrinsic)
    } else {
        (min_content, max_content)
    };
    let explicit_w = col_definite.filter(|_| !space.ignore_preferred_inline);
    let min_w = col_min.unwrap_or(0.0).max(0.0);
    let max_w = col_max.unwrap_or(f32::INFINITY).max(min_w);
    let (mut min_c, mut max_c) = match explicit_w {
        Some(w) => (w, w),
        None => {
            let lo = min_content.max(0.0);
            let hi = max_content.max(min_content).max(0.0);
            if !space.ignore_preferred_inline && col_width.is_auto_basis_calc() {
                (
                    col_width.calc_size_auto(lo, col_pb_inline, style.box_sizing, space.pct_inline),
                    col_width.calc_size_auto(hi, col_pb_inline, style.box_sizing, space.pct_inline),
                )
            } else {
                (lo, hi)
            }
        }
    };
    min_c = min_c.max(min_w).min(max_w).max(0.0);
    max_c = max_c.max(min_c).max(min_w).min(max_w).max(min_c);
    IntrinsicSizes {
        min_content: min_c,
        max_content: max_c,
    }
}

/// Lay out a grid container and its in-flow children into fragments.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn layout_grid(ctx: &mut LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace) -> FragmentId {
    let Some(container) = ctx.boxes.get(id) else {
        return ctx.layout_child(id, space, &mut ExclusionSpace::new());
    };
    let style = ctx.boxes.style_by_id(container.style_id);
    let content_sized = space.content_sized_box(id, style);
    let (style, space) = content_sized
        .as_deref()
        .map_or((style, space), |own| (&own.0, &own.1));
    let limited = ctx.own_limits(id, style, space);
    let style = limited.as_deref().unwrap_or(style);
    let (mode, dir) = (style.writing_mode, style.direction);
    let basis = space.pct_inline.or(Some(space.available.inline));
    let (padding, border, mut margin) = edges(style, basis);
    let pb = logical(add(padding, border), mode, dir);
    let margins = logical_margins(style.margin, basis, mode, dir);
    let inset_i = pb.inline_start + pb.inline_end;
    let inset_b = pb.block_start + pb.block_end;
    let margin_i = margins.inline_start.unwrap_or(0.0) + margins.inline_end.unwrap_or(0.0);
    let used_content_i = space
        .used_inline
        .filter(|v| v.is_finite())
        .map(|v| v.max(0.0));
    let avail_i = used_content_i.unwrap_or_else(|| {
        space
            .fixed_inline
            .unwrap_or(space.available.inline)
            .max(0.0)
    });
    let subgridded_cols = matches!(style.grid_template_columns(), GridTrackList::Subgrid)
        && space.subgrid_cols.is_some();
    let subgridded_rows = matches!(style.grid_template_rows(), GridTrackList::Subgrid)
        && space.subgrid_rows.is_some();
    let width_value = axis_value(style, mode, Axis::Columns);
    let orthogonal_auto_inline = width_value.is_auto_sizing()
        && (space.orthogonal || crate::fc::block::fits_content(ctx, id, space));
    let intrinsic_inline = (!subgridded_cols
        && (width_value.is_intrinsic_size() || orthogonal_auto_inline))
        .then(|| ctx.measure_for_width(id, space, width_value));
    let mut border_i = if subgridded_cols {
        used_content_i.unwrap_or(0.0).max(0.0) + inset_i
    } else if let Some(sizes) = intrinsic_inline {
        let avail_content =
            used_content_i.map_or_else(|| (avail_i - margin_i - inset_i).max(0.0), |value| value);
        let content = if width_value.is_auto_basis_calc() {
            let auto = if orthogonal_auto_inline {
                sizes.max_content.min(avail_content).max(sizes.min_content)
            } else {
                avail_content
            };
            width_value.calc_size_auto(auto, inset_i, style.box_sizing, basis)
        } else {
            match width_value {
                LengthPctAuto::MinContent => sizes.min_content,
                LengthPctAuto::MaxContent => sizes.max_content,
                LengthPctAuto::FitContent => {
                    sizes.max_content.min(avail_content).max(sizes.min_content)
                }
                LengthPctAuto::CalcSize { .. } => width_value
                    .calc_size_basis(sizes.min_content, sizes.max_content, avail_content, basis)
                    .unwrap_or(sizes.max_content),
                LengthPctAuto::Auto if orthogonal_auto_inline => {
                    sizes.max_content.min(avail_content).max(sizes.min_content)
                }
                _ => sizes.max_content,
            }
        };
        container_size_forced(style, mode, Axis::Columns, basis, inset_i, content)
    } else if let Some(content) = used_content_i {
        clamp_container_content(style, mode, Axis::Columns, basis, inset_i, content)
    } else {
        container_size(
            style,
            mode,
            Axis::Columns,
            basis,
            inset_i,
            (avail_i - margin_i).max(inset_i),
        )
    };
    if space.used_inline.is_none()
        && (margins.inline_start.is_none() || margins.inline_end.is_none())
    {
        let free = avail_i
            - border_i
            - margins.inline_start.unwrap_or(0.0)
            - margins.inline_end.unwrap_or(0.0);
        let (start, end) = solve_auto_margins(margins.inline_start, margins.inline_end, free, dir);
        let phys = LogicalEdges {
            inline_start: start,
            inline_end: end,
            block_start: margins.block_start.unwrap_or(0.0),
            block_end: margins.block_end.unwrap_or(0.0),
        }
        .to_physical(mode, dir);
        margin = [phys.top, phys.right, phys.bottom, phys.left];
    }
    let mut content_i = (border_i - inset_i).max(0.0);
    let block_basis = space.pct_block;
    // The parent already resolved this box's own percentages into the size it imposed, so they
    // must not apply again to that size.
    let imposed_b = space.used_block.filter(|v| v.is_finite());
    let resolved = |value: LengthPctAuto| imposed_b.is_some() && value.has_percentage();
    let min_b = if subgridded_rows || resolved(axis_min(style, mode, Axis::Rows)) {
        0.0
    } else {
        let value = axis_min(style, mode, Axis::Rows);
        value
            .resolve(block_basis)
            .filter(|v| v.is_finite())
            .map(|v| content_size(style, v.max(0.0), inset_b))
            .or_else(|| {
                value
                    .is_auto_basis_calc()
                    .then(|| value.calc_size_auto(0.0, inset_b, style.box_sizing, block_basis))
            })
            .unwrap_or(0.0)
            .max(0.0)
    };
    let max_b = if subgridded_rows || resolved(axis_max(style, mode, Axis::Rows)) {
        f32::INFINITY
    } else {
        let value = axis_max(style, mode, Axis::Rows);
        value
            .resolve(block_basis)
            .filter(|v| v.is_finite())
            .map(|v| content_size(style, v.max(0.0), inset_b))
            .or_else(|| {
                value.is_auto_basis_calc().then(|| {
                    value.calc_size_auto(f32::INFINITY, inset_b, style.box_sizing, block_basis)
                })
            })
            .unwrap_or(f32::INFINITY)
            .max(min_b)
    };
    let explicit_b = if subgridded_rows {
        imposed_b.map(|v| v.max(0.0))
    } else if let Some(imposed) = imposed_b {
        Some(imposed.max(0.0).max(min_b).min(max_b))
    } else {
        Some(axis_value(style, mode, Axis::Rows))
            .filter(|&value| !resolved(value))
            .and_then(|value| value.resolve(block_basis))
            .filter(|v| v.is_finite())
            .map(|v| border_size(style, v.max(0.0), inset_b))
            .map(|v| (v - inset_b).max(0.0))
            .map(|v| v.max(min_b).min(max_b))
    };
    let derived_b = if subgridded_rows {
        None
    } else {
        style
            .aspect_ratio()
            .filter(|r| r.is_finite() && *r > 0.0)
            .and_then(|ratio| {
                if explicit_b.is_some() || !axis_value(style, mode, Axis::Rows).is_auto_sizing() {
                    return None;
                }
                let derived = ratio_block_from_inline(
                    ratio,
                    content_i,
                    inset_i,
                    inset_b,
                    mode.is_vertical(),
                    ratio_border_box(style),
                );
                Some(derived.max(min_b).min(max_b))
            })
    };
    let definite_b = explicit_b.or(derived_b);
    let inherited_c = subgrid(style.grid_template_columns(), space.subgrid_cols.as_ref())
        .map(|t| subgrid_content_tracks(t, style, mode, dir, Axis::Columns, Some(content_i)));
    let inherited_r = subgrid(style.grid_template_rows(), space.subgrid_rows.as_ref())
        .map(|t| subgrid_content_tracks(t, style, mode, dir, Axis::Rows, definite_b));
    let gap_c = inherited_c.as_ref().map_or_else(
        || style.column_gap().resolve(content_i).max(0.0),
        |g| g.gutter,
    );
    let gap_r = inherited_r.as_ref().map_or_else(
        || style.row_gap().resolve(definite_b.unwrap_or(0.0)).max(0.0),
        |g| g.gutter,
    );
    let row_max_basis = explicit_b
        .or(derived_b)
        .or_else(|| max_b.is_finite().then_some(max_b));
    let row_min_basis = if row_max_basis.is_none() && min_b > 0.0 {
        Some(min_b)
    } else {
        None
    };
    let nc = track_count(
        style.grid_template_columns(),
        space.subgrid_cols.as_ref(),
        Some(content_i),
        Some(content_i),
        None,
        gap_c,
    );
    let nc = if inherited_c.is_some() {
        nc
    } else {
        nc.max(area_extent(style, Axis::Columns))
    };
    let nr = track_count(
        style.grid_template_rows(),
        space.subgrid_rows.as_ref(),
        definite_b,
        row_max_basis,
        row_min_basis,
        gap_r,
    );
    let nr = if inherited_r.is_some() {
        nr
    } else {
        nr.max(area_extent(style, Axis::Rows))
    };
    let mut col_defs = expanded_tracks(
        style.grid_template_columns(),
        Some(content_i),
        Some(content_i),
        None,
        gap_c,
    );
    let mut row_defs = expanded_tracks(
        style.grid_template_rows(),
        definite_b,
        row_max_basis,
        row_min_basis,
        gap_r,
    );
    let col_auto = auto_repeat_iterations(style, Axis::Columns, col_defs.len());
    let row_auto = auto_repeat_iterations(style, Axis::Rows, row_defs.len());
    let mut col_names = if matches!(style.grid_template_columns(), GridTrackList::Subgrid) {
        if inherited_c.is_some() {
            subgrid_line_names(style, Axis::Columns, nc)
        } else {
            vec![Vec::new(); nc.saturating_add(1)]
        }
    } else {
        axis_line_names(style, Axis::Columns, col_defs.len(), col_auto)
    };
    let mut row_names = if matches!(style.grid_template_rows(), GridTrackList::Subgrid) {
        if inherited_r.is_some() {
            subgrid_line_names(style, Axis::Rows, nr)
        } else {
            vec![Vec::new(); nr.saturating_add(1)]
        }
    } else {
        axis_line_names(style, Axis::Rows, row_defs.len(), row_auto)
    };
    merge_inherited_names(
        ctx.boxes.subgrid_names(),
        id,
        style,
        &mut col_names,
        &mut row_names,
    );
    let fixed_rows = item_row_tracks(&row_defs, nr, gap_r, definite_b);
    let fixed_cols = fixed_row_tracks(&col_defs, Some(content_i));
    let mut item_space = space.clone();
    item_space.pct_inline = Some(content_i);
    item_space.orthogonal = false;
    item_space.ignore_preferred_inline = false;
    item_space.set_annotation_space(0.0);
    item_space.set_trim_start(false);
    item_space.set_trim_end(false);
    let (mut items, mut oof) = collect(
        ctx,
        id,
        &item_space,
        nc,
        nr,
        &fixed_rows,
        &fixed_cols,
        gap_r,
        gap_c,
        &col_names,
        &row_names,
        None,
    );
    let (ro, co) = offsets(&items);
    let mut size = place(&mut items, style, nr, nc, ro, co);
    if inherited_c.is_some() {
        clamp_placed(&mut items, Axis::Columns, nc);
    }
    if inherited_r.is_some() {
        clamp_placed(&mut items, Axis::Rows, nr);
    }
    for item in &mut oof {
        item.x = item
            .col
            .start
            .map_or(co, |v| normalize(v, co, item.col.span));
        item.y = item
            .row
            .start
            .map_or(ro, |v| normalize(v, ro, item.row.span));
    }
    // Out-of-flow boxes still see the lines of collapsed tracks.
    let (oof_col_names, oof_row_names) = (col_names.clone(), row_names.clone());
    let mut col_keep: Option<Vec<bool>> = None;
    let mut row_keep: Option<Vec<bool>> = None;
    if let Some(keep) = collapsed_auto_fit(
        style.grid_template_columns(),
        co,
        &items,
        Axis::Columns,
        col_defs.len(),
    ) {
        let max_end = apply_auto_fit_collapse(&keep, co, &mut items, Axis::Columns);
        col_defs = col_defs
            .into_iter()
            .zip(keep.iter().copied())
            .filter_map(|(t, kept)| kept.then_some(t))
            .collect();
        collapse_auto_fit_names(&mut col_names, &keep);
        size.cols = max_end.max(co + col_defs.len()).max(1);
        col_keep = Some(keep);
    }
    if let Some(keep) = collapsed_auto_fit(
        style.grid_template_rows(),
        ro,
        &items,
        Axis::Rows,
        row_defs.len(),
    ) {
        let max_end = apply_auto_fit_collapse(&keep, ro, &mut items, Axis::Rows);
        row_defs = row_defs
            .into_iter()
            .zip(keep.iter().copied())
            .filter_map(|(t, kept)| kept.then_some(t))
            .collect();
        collapse_auto_fit_names(&mut row_names, &keep);
        size.rows = max_end.max(ro + row_defs.len()).max(1);
        row_keep = Some(keep);
    }
    let mut extra = collect_subgrid_items(
        ctx,
        &mut items,
        &RootGrid {
            id,
            style,
            cols: size.cols,
            rows: size.rows,
            col_names: &col_names,
            row_names: &row_names,
            tracks: RootTracks {
                space: &item_space,
                fixed_rows: &fixed_rows,
                gap_c,
                gap_r,
            },
        },
    );
    let col_auto_tracks = auto_tracks(style, Axis::Columns);
    let row_auto_tracks = auto_tracks(style, Axis::Rows);
    let ctracks = if matches!(style.grid_template_columns(), GridTrackList::Subgrid) {
        tracks(
            style.grid_template_columns(),
            col_auto_tracks,
            size.cols,
            co,
            nc,
            Some(content_i),
            Some(content_i),
            None,
            inherited_c.as_ref(),
            gap_c,
        )
    } else {
        tracks_from_defs(&col_defs, col_auto_tracks, size.cols, co, Some(content_i))
    };
    let rtracks = if matches!(style.grid_template_rows(), GridTrackList::Subgrid) {
        tracks(
            style.grid_template_rows(),
            row_auto_tracks,
            size.rows,
            ro,
            nr,
            definite_b,
            row_max_basis,
            row_min_basis,
            inherited_r.as_ref(),
            gap_r,
        )
    } else {
        tracks_from_defs(&row_defs, row_auto_tracks, size.rows, ro, definite_b)
    };
    let col_baselines = has_inline_baseline(ctx, &items, &extra, style);
    if col_baselines {
        grow_columns_for_baselines(ctx, &mut items, &mut extra, style, space);
    }
    let cols = size_tracks(
        ctracks.clone(),
        ItemSet {
            items: &items,
            extra: &extra,
        },
        Axis::Columns,
        gap_c,
        Some(content_i),
        false,
        style.justify_content(),
    );
    let subgrid_intrinsic_cols = matches!(
        width_value,
        LengthPctAuto::MinContent | LengthPctAuto::MaxContent
    ) && inherited_c.is_none()
        && inherited_r.is_some();
    if subgrid_intrinsic_cols {
        let used = cols.iter().sum::<f32>() + gap_c * cols.len().saturating_sub(1) as f32;
        content_i = used.max(0.0);
        border_i = content_i + inset_i;
    }
    // A trial that stays has to come after everything else that does, so the grid cannot wait for
    // its size.
    let is_placed = matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
    let root = ctx.fragments.alloc_fragment(
        FragmentInit::new(id, container.node_id, PhysicalRect::default())
            .padding(physical_edges(padding))
            .border(physical_edges(border))
            .margin(physical_edges(margin))
            .z_index(style.z_index())
            .stacking_context(ctx.creates_stacking_context(id))
            .positioned(style.position != PositionKind::Static)
            .float(style.float != crate::style_extract::FloatSide::None && !is_placed)
            .clips_overflow(
                crate::fc::clips_own_overflow(ctx, id, style) || style.clips_paint_contain(),
            ),
    );
    if extra.is_empty() {
        measure_auto_row_heights(
            ctx,
            &mut items,
            style,
            space,
            AutoRowCols {
                cols: &cols,
                gap_c,
                col_names: &col_names,
                gap_r,
                origin_b: pb.block_start,
            },
            &rtracks,
            true,
        );
    } else {
        let mut row_items = items.clone();
        row_items.extend(extra.iter().cloned());
        measure_auto_row_heights(
            ctx,
            &mut row_items,
            style,
            space,
            AutoRowCols {
                cols: &cols,
                gap_c,
                col_names: &col_names,
                gap_r,
                origin_b: pb.block_start,
            },
            &rtracks,
            false,
        );
        for (dst, src) in items.iter_mut().zip(row_items.iter()) {
            dst.contribution = src.contribution;
        }
        for (dst, src) in extra.iter_mut().zip(row_items.iter().skip(items.len())) {
            dst.contribution = src.contribution;
        }
    }
    let row_avail = definite_b;
    let rows = size_tracks(
        rtracks.clone(),
        ItemSet {
            items: &items,
            extra: &extra,
        },
        Axis::Rows,
        gap_r,
        row_avail,
        definite_b.is_none(),
        style.align_content(),
    );
    let rows_have_flex = rtracks.iter().any(is_flexible);
    let rows_stretch = matches!(
        style.align_content(),
        AlignValue::Normal | AlignValue::Stretch
    );
    let rows_used = rows.iter().sum::<f32>() + gap_r * rows.len().saturating_sub(1) as f32;
    let bound = if rows_used < min_b {
        Some(min_b)
    } else if rows_used > max_b {
        Some(max_b)
    } else {
        None
    };
    let rows = match bound {
        Some(available) if rows_have_flex || (rows_used < min_b && rows_stretch) => size_tracks(
            rtracks.clone(),
            ItemSet {
                items: &items,
                extra: &extra,
            },
            Axis::Rows,
            gap_r,
            Some(available),
            definite_b.is_none(),
            style.align_content(),
        ),
        _ => rows,
    };
    let auto_b = rows.iter().sum::<f32>() + gap_r * rows.len().saturating_sub(1) as f32;
    let ratio_grows = derived_b.is_some()
        && axis_value(style, mode, Axis::Rows).is_auto_sizing()
        && axis_min(style, mode, Axis::Rows).is_auto_sizing()
        && matches!(
            if mode.is_vertical() {
                style.overflow_x
            } else {
                style.overflow_y
            },
            crate::style_extract::OverflowMode::Visible | crate::style_extract::OverflowMode::Clip
        );
    let content_b = match (explicit_b, derived_b) {
        (Some(height), _) => height,
        (None, Some(derived)) if ratio_grows => derived.max(auto_b),
        (None, Some(derived)) => derived,
        (None, None) => auto_b,
    };
    let content_b = if explicit_b.is_none() {
        axis_value(style, mode, Axis::Rows).calc_size_auto(
            content_b,
            inset_b,
            style.box_sizing,
            block_basis,
        )
    } else {
        content_b
    };
    let content_b = content_b.max(min_b).min(max_b.max(min_b));
    let final_gap_r = if definite_b.is_none() && inherited_r.is_none() {
        style.row_gap().resolve(content_b).max(0.0)
    } else {
        gap_r
    };
    let inherited_gaps = space.subgrid_gaps.as_deref();
    let mut gaps = inherited_gaps.cloned().unwrap_or_default();
    if subgridded_cols {
        if inherited_gaps.is_none() {
            let parent_gutter = inherited_c.as_ref().map_or(gap_c, |t| t.gutter);
            let own = if style.column_gap_normal() {
                parent_gutter
            } else {
                style.column_gap().resolve(content_i).max(0.0)
            };
            push_gap_entry(&mut gaps.cols, 0, nc, (own - parent_gutter) * 0.5);
        }
    } else {
        gaps.cols.clear();
    }
    if subgridded_rows {
        if inherited_gaps.is_none() {
            let parent_gutter = inherited_r.as_ref().map_or(gap_r, |t| t.gutter);
            let own = if style.row_gap_normal() {
                parent_gutter
            } else {
                style.row_gap().resolve(content_b).max(0.0)
            };
            push_gap_entry(&mut gaps.rows, 0, nr, (own - parent_gutter) * 0.5);
        }
    } else {
        gaps.rows.clear();
    }
    let local_gaps = (!gaps.rows.is_empty() || !gaps.cols.is_empty()).then_some(gaps);
    let own_gap_c = if style.column_gap_normal() {
        gap_c
    } else {
        style.column_gap().resolve(content_i).max(0.0)
    };
    let own_gap_r = if style.row_gap_normal() {
        final_gap_r
    } else {
        style.row_gap().resolve(content_b).max(0.0)
    };
    let rows_have_pct = match style.grid_template_rows() {
        GridTrackList::Tracks(v) => v.iter().any(track_pct),
        GridTrackList::AutoRepeat {
            before,
            repeated,
            after,
            ..
        } => before.iter().chain(repeated).chain(after).any(track_pct),
        GridTrackList::Subgrid => false,
    };
    let rows = if definite_b.is_none() && rows_have_pct {
        let basis = Some(content_b);
        let pct_tracks = if matches!(style.grid_template_rows(), GridTrackList::Subgrid) {
            tracks(
                style.grid_template_rows(),
                row_auto_tracks,
                size.rows,
                ro,
                nr,
                basis,
                basis,
                None,
                inherited_r.as_ref(),
                final_gap_r,
            )
        } else {
            tracks_from_defs(&row_defs, row_auto_tracks, size.rows, ro, basis)
        };
        size_tracks(
            pct_tracks,
            ItemSet {
                items: &items,
                extra: &extra,
            },
            Axis::Rows,
            final_gap_r,
            basis,
            false,
            style.align_content(),
        )
    } else {
        rows
    };
    let mut cols = cols;
    let mut needs_col_reresolve = false;
    let boxes = ctx.boxes;
    let lines = ParentLines {
        style,
        mode,
        dir,
        cols: &col_names,
        rows: &row_names,
    };
    let tracks = ParentTracks {
        cols: &cols,
        rows: &rows,
        gaps: (gap_c, final_gap_r),
    };
    for item in &mut items {
        let Some(node) = boxes.get(item.id) else {
            continue;
        };
        let child_style = boxes.style_by_id(node.style_id);
        if is_oof(child_style) {
            continue;
        }
        let row_dep = child_style.writing_mode.is_vertical() != mode.is_vertical()
            || child_style.aspect_ratio().is_some()
            || matches!(node.kind, BoxKind::Replaced);
        let basis = row_span_size(&rows, item.y, item.row.span, final_gap_r);
        // An indefinite row resolves percentage heights below the item only now.
        if !row_dep && basis == row_span_basis(&fixed_rows, item.y, item.row.span, gap_r) {
            continue;
        }
        let covered = Lines {
            col: (item.x, item.col.span),
            row: (item.y, item.row.span),
        };
        let _names = lend_names(
            ctx.boxes.subgrid_names(),
            item.id,
            child_style,
            lines,
            covered,
        );
        let measure_space = placed_tracks(child_style, lines, covered, tracks, &item_space);
        let Contribution {
            min_i: old_min_i,
            max_i: old_max_i,
            baseline_i: old_baseline_i,
            min_b: old_min,
            max_b: old_max,
            natural_b,
            ..
        } = item.contribution;
        let mut updated = contribution(
            ctx,
            item.id,
            child_style,
            &measure_space,
            mode,
            dir,
            style.align_items(),
            basis,
            false,
        );
        updated.min_b = updated.min_b.max(old_min);
        updated.max_b = updated.max_b.max(old_max);
        if col_baselines {
            updated.min_i = updated.min_i.max(old_min_i);
            updated.max_i = updated.max_i.max(old_max_i);
            updated.baseline_i = old_baseline_i;
        }
        updated.natural_b = natural_b;
        needs_col_reresolve |= row_dep
            || (updated.min_i - old_min_i).abs() > EPSILON
            || (updated.max_i - old_max_i).abs() > EPSILON;
        item.contribution = updated;
    }
    for item in &mut extra {
        let Some(node) = boxes.get(item.id) else {
            continue;
        };
        let child_style = boxes.style_by_id(node.style_id);
        if is_oof(child_style) || item.skip_cols {
            continue;
        }
        let row_dep = child_style.writing_mode.is_vertical() != mode.is_vertical()
            || child_style.aspect_ratio().is_some()
            || matches!(node.kind, BoxKind::Replaced);
        if !row_dep {
            continue;
        }
        if item.inherited_rows {
            continue;
        }
        let basis = row_span_size(&rows, item.y, item.row.span, final_gap_r);
        let measure_space = row_subgrid_space(
            child_style,
            &item_space,
            item.y,
            item.row.span,
            &rows,
            final_gap_r,
        );
        let old_min_i = item.contribution.min_i;
        let old_max_i = item.contribution.max_i;
        let mut updated = contribution(
            ctx,
            item.id,
            child_style,
            measure_space.as_ref().unwrap_or(&item_space),
            mode,
            dir,
            style.align_items(),
            basis,
            false,
        );
        updated.min_b = updated.min_b.max(item.contribution.min_b);
        updated.max_b = updated.max_b.max(item.contribution.max_b);
        updated.min_i += item.frame_i;
        updated.max_i += item.frame_i;
        updated.natural_b = item.contribution.natural_b;
        needs_col_reresolve |= (updated.min_i - old_min_i).abs() > EPSILON
            || (updated.max_i - old_max_i).abs() > EPSILON;
        item.contribution = updated;
    }
    if needs_col_reresolve {
        cols = size_tracks(
            ctracks,
            ItemSet {
                items: &items,
                extra: &extra,
            },
            Axis::Columns,
            gap_c,
            Some(content_i),
            false,
            style.justify_content(),
        );
    }
    if needs_col_reresolve
        && style.display == DisplayMode::InlineGrid
        && width_value.is_auto_sizing()
    {
        let used = cols.iter().sum::<f32>() + gap_c * cols.len().saturating_sub(1) as f32;
        content_i = used.max(0.0);
        border_i = content_i + inset_i;
    }
    let used_content_b =
        if style.has_size_containment() && axis_value(style, mode, Axis::Rows).is_auto_sizing() {
            style.contain_intrinsic_block(mode)
        } else {
            content_b
        };
    let physical = LogicalSize {
        inline: border_i,
        block: used_content_b + inset_b,
    }
    .to_physical(mode);
    let root_rect = rect(0.0, 0.0, physical.width, physical.height);
    let ox = pb.inline_start;
    let oy = pb.block_start;
    let pad_log = logical(padding, mode, dir);
    let cpos = positions_aligned(
        &cols,
        gap_c,
        ox,
        content_i,
        style.justify_content(),
        style.justify_content_safe(),
        true,
        mode,
        dir,
    );
    let rpos = positions_aligned(
        &rows,
        final_gap_r,
        oy,
        content_b,
        style.align_content(),
        style.align_content_safe(),
        false,
        mode,
        dir,
    );
    let (info_cpos, info_cols) = match &col_keep {
        Some(keep) => expand_collapsed_tracks(&cols, &cpos, co, keep),
        None => (cpos.clone(), cols.clone()),
    };
    let (info_rpos, info_rows) = match &row_keep {
        Some(keep) => expand_collapsed_tracks(&rows, &rpos, ro, keep),
        None => (rpos.clone(), rows.clone()),
    };
    if let Some(fragment) = ctx.fragments.get_mut(root) {
        fragment.border_rect = root_rect;
    }
    let abs_cb = style.is_abs_cb() || container.parent.is_none();
    let oof_grid = OofGridContext {
        container: id,
        col_positions: &info_cpos,
        row_positions: &info_rpos,
        cols: &info_cols,
        rows: &info_rows,
        col_gap: gap_c,
        row_gap: final_gap_r,
        origin: LogicalPoint {
            inline: ox,
            block: oy,
        },
        content: LogicalSize {
            inline: content_i,
            block: content_b,
        },
        padding_start: LogicalPoint {
            inline: pad_log.inline_start,
            block: pad_log.block_start,
        },
        justify_items: style.justify_items(),
        align_items: style.align_items(),
        justify_items_safe: style.justify_items_safe(),
        align_items_safe: style.align_items_safe(),
        mode,
        direction: dir,
        physical,
        padding_box: PhysicalRect {
            x: border[3],
            y: border[0],
            width: (physical.width - border[1] - border[3]).max(0.0),
            height: (physical.height - border[0] - border[2]).max(0.0),
        },
        abs_cb,
        fixed_cb: style.is_fixed_cb(),
        col_lines: LineIndex::new(&oof_col_names),
        row_lines: LineIndex::new(&oof_row_names),
        explicit_cols: oof_col_names.len().saturating_sub(1),
        explicit_rows: oof_row_names.len().saturating_sub(1),
        col_offset: co,
        row_offset: ro,
    };
    let lay_out = |ctx: &mut LayoutCtx<'_>, item: &Item, dry: bool| -> Option<Laid> {
        let child = ctx.boxes.get(item.id)?;
        let (si, ai) = area_span(&cols, &cpos, item.x, item.col.span, gap_c, ox);
        let (sb, ab) = area_span(&rows, &rpos, item.y, item.row.span, final_gap_r, oy);
        let child_style = ctx.boxes.style_by_id(child.style_id);
        let child_mode = child_style.writing_mode;
        let child_dir = child_style.direction;
        let mut margin_extra_i = [0.0, 0.0];
        let mut margin_extra_b = [0.0, 0.0];
        if let Some(gaps) = local_gaps.as_ref() {
            let l0 = item.x.saturating_sub(co);
            let l1 = l0.saturating_add(item.col.span);
            margin_extra_i = [gap_extra_at(&gaps.cols, l0), gap_extra_at(&gaps.cols, l1)];
            let l0 = item.y.saturating_sub(ro);
            let l1 = l0.saturating_add(item.row.span);
            margin_extra_b = [gap_extra_at(&gaps.rows, l0), gap_extra_at(&gaps.rows, l1)];
        }
        let same_frame = child_mode == mode && child_dir == dir;
        let sub_c = is_subgrid_in(child_style, Axis::Columns).then(|| {
            let (axis, reversed) = map_axis(mode, dir, child_mode, child_dir, Axis::Columns);
            let slice = match axis {
                Axis::Columns => {
                    let g = slice_gutter(&cols, &cpos, item.x, item.col.span, gap_c);
                    subgrid_slice(&cols, item.x, item.col.span, g)
                }
                Axis::Rows => {
                    let g = slice_gutter(&rows, &rpos, item.y, item.row.span, final_gap_r);
                    subgrid_slice(&rows, item.y, item.row.span, g)
                }
            };
            let extra = match axis {
                Axis::Columns => margin_extra_i,
                Axis::Rows => margin_extra_b,
            };
            // The items of a subgrid in the same direction leave the room at its end themselves.
            let extra = [extra[0], if same_frame { 0.0 } else { extra[1] }];
            reverse_subgrid(without_edge_gaps(slice, extra), reversed)
        });
        let sub_r = is_subgrid_in(child_style, Axis::Rows).then(|| {
            let (axis, reversed) = map_axis(mode, dir, child_mode, child_dir, Axis::Rows);
            let slice = match axis {
                Axis::Columns => {
                    let g = slice_gutter(&cols, &cpos, item.x, item.col.span, gap_c);
                    subgrid_slice(&cols, item.x, item.col.span, g)
                }
                Axis::Rows => {
                    let g = slice_gutter(&rows, &rpos, item.y, item.row.span, final_gap_r);
                    subgrid_slice(&rows, item.y, item.row.span, g)
                }
            };
            let extra = match axis {
                Axis::Columns => margin_extra_i,
                Axis::Rows => margin_extra_b,
            };
            // The items of a subgrid in the same direction leave the room at its end themselves.
            let extra = [extra[0], if same_frame { 0.0 } else { extra[1] }];
            reverse_subgrid(without_edge_gaps(slice, extra), reversed)
        });
        let child_gaps = if same_frame && (sub_c.is_some() || sub_r.is_some()) {
            let (cp, cb, _) = edges(child_style, Some(ai));
            let cpb = logical(add(cp, cb), child_mode, child_dir);
            let cm = logical_margins(child_style.margin, Some(ai), child_mode, child_dir);
            let inset_i = cpb.inline_start
                + cpb.inline_end
                + cm.inline_start.unwrap_or(0.0)
                + cm.inline_end.unwrap_or(0.0);
            let inset_b = cpb.block_start
                + cpb.block_end
                + cm.block_start.unwrap_or(0.0)
                + cm.block_end.unwrap_or(0.0);
            let child_content_i = (ai - inset_i).max(0.0);
            let child_content_b = (ab - inset_b).max(0.0);
            let shifted = |list: &[(i32, usize, f32)], start: usize, keep: bool| {
                if !keep {
                    return Vec::new();
                }
                let shift = start as i32;
                list.iter()
                    .map(|&(o, n, d)| (o - shift, n, d))
                    .collect::<Vec<_>>()
            };
            let mut cols = local_gaps.as_ref().map_or_else(Vec::new, |g| {
                shifted(&g.cols, item.x.saturating_sub(co), sub_c.is_some())
            });
            if let Some(slice) = sub_c.as_ref() {
                let child_gap = if child_style.column_gap_normal() {
                    own_gap_c
                } else {
                    child_style.column_gap().resolve(child_content_i).max(0.0)
                };
                push_gap_entry(
                    &mut cols,
                    0,
                    slice.track_sizes.len(),
                    (child_gap - own_gap_c) * 0.5,
                );
            }
            let mut rows = local_gaps.as_ref().map_or_else(Vec::new, |g| {
                shifted(&g.rows, item.y.saturating_sub(ro), sub_r.is_some())
            });
            if let Some(slice) = sub_r.as_ref() {
                let child_gap = if child_style.row_gap_normal() {
                    own_gap_r
                } else {
                    child_style.row_gap().resolve(child_content_b).max(0.0)
                };
                push_gap_entry(
                    &mut rows,
                    0,
                    slice.track_sizes.len(),
                    (child_gap - own_gap_r) * 0.5,
                );
            }
            (!cols.is_empty() || !rows.is_empty()).then(|| Arc::new(SubgridGaps { rows, cols }))
        } else {
            None
        };
        layout_item(
            ctx,
            ItemLayoutInput {
                item,
                style: child_style,
                parent: space,
                mode,
                direction: dir,
                area: LogicalRect {
                    origin: LogicalPoint {
                        inline: si,
                        block: sb,
                    },
                    size: LogicalSize {
                        inline: ai,
                        block: ab,
                    },
                },
                row_definite: row_span_basis(&fixed_rows, item.y, item.row.span, final_gap_r)
                    .is_some(),
                subgrid_cols: sub_c,
                subgrid_rows: sub_r,
                subgrid_gaps: child_gaps,
                justify_items: style.justify_items(),
                align_items: style.align_items(),
                justify_items_safe: style.justify_items_safe(),
                align_items_safe: style.align_items_safe(),
                central_baseline: style.uses_central_baseline(),
                parent_style: style,
                col_names: &col_names,
                row_names: &row_names,
                margin_extra_i,
                margin_extra_b,
                dry,
            },
        )
    };
    // Trials stay up to the first one that cannot be the layout of its item. Giving it up frees
    // the ones after it too, so those are laid out again. The dry pass keeps what it worked out.
    let mut trial_order: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.tried.is_some_and(|tried| tried.trial.is_some()))
        .map(|(index, _)| index)
        .collect();
    let placed = space.fragmentainer_block_size.is_some() || space.keep_inline_extent.is_some();
    if placed {
        sort_keyed(&mut trial_order, &mut |&index| (items[index].y, index));
    } else {
        stable_by(&mut trial_order, &mut |&a, &b| {
            ctx.boxes_inside(items[b].id)
                .cmp(&ctx.boxes_inside(items[a].id))
                .then(items[a].y.cmp(&items[b].y))
                .then(a.cmp(&b))
        });
    }
    // Only items that get a trial keep a dry layout, so the list is sized by the trials.
    let mut dry_laid: Vec<Option<Laid>> = Vec::with_capacity(trial_order.len());
    for (pos, &index) in trial_order.iter().enumerate() {
        if let Some(laid) = lay_out(ctx, &items[index], true) {
            dry_laid.push(Some(laid));
            continue;
        }
        if let Some(trial) = items[index].tried.and_then(|tried| tried.trial) {
            ctx.give_up(trial);
            if let Some(tried) = &mut items[index].tried {
                tried.trial = None;
            }
        }
        for &later in &trial_order[pos..] {
            if let Some(tried) = &mut items[later].tried {
                if tried.trial.take().is_some() {
                    ctx.fragments.release();
                }
            }
        }
        break;
    }
    let trial_of = |item: &Item| item.tried.and_then(|tried| tried.trial);
    // The kept trials are a prefix of the trial order, so their candidate ranges follow one another
    // from the first one's mark, whatever the item order is.
    let first_left = trial_order
        .iter()
        .filter_map(|&index| trial_of(&items[index]))
        .next()
        .map_or(ctx.oof_candidates.len(), |trial| trial.first_left);
    // The boxes that the kept trials left to wait are queued again at their items' places. Anchors
    // have to be there before the boxes that refer to them.
    let waiting = ctx.oof_candidates.split_off(first_left);
    let index = ctx.fragments.push_grid_info(DetailedGridInfo {
        col_positions: info_cpos.clone(),
        col_sizes: info_cols.clone(),
        col_gutter: gap_c,
        row_positions: info_rpos.clone(),
        row_sizes: info_rows.clone(),
        row_gutter: final_gap_r,
    });
    if let Some(fragment) = ctx.fragments.get_mut(root) {
        fragment.set_payload(FragmentPayload::Grid(index));
    }
    route_oof(ctx, &oof, &oof_grid);
    let descendant_mark = ctx.oof_candidates.len();
    let mut dry_order: Vec<(usize, usize)> = trial_order
        .iter()
        .enumerate()
        .take(dry_laid.len())
        .map(|(pos, &index)| (index, pos))
        .collect();
    dry_order.sort_unstable_by_key(|&(index, _)| index);
    let mut laid = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        if let Some(trial) = item.tried.and_then(|tried| tried.trial) {
            ctx.fragments.release();
            let start = trial.first_left - first_left;
            let end = start + trial.left;
            ctx.oof_candidates
                .extend_from_slice(waiting.get(start..end).unwrap_or(&[]));
            if let Ok(pos) = dry_order.binary_search_by_key(&index, |&(i, _)| i) {
                let trial_pos = dry_order[pos].1;
                laid.extend(dry_laid[trial_pos].take());
            }
            continue;
        }
        laid.extend(lay_out(ctx, item, false));
    }
    route_descendant_oof(ctx, descendant_mark, &oof_grid);
    let mut shared = collect_shared(
        ctx,
        &laid,
        &cols,
        &cpos,
        gap_c,
        ox,
        &rows,
        &rpos,
        final_gap_r,
        oy,
        mode,
        dir,
    );
    let mut baselines = row_baselines(&laid, size.rows, false);
    let mut last_baselines = row_baselines(&laid, size.rows, true);
    let mut inline_baselines = col_inline_baselines(&laid, size.cols, false);
    let mut last_inline_baselines = col_inline_baselines(&laid, size.cols, true);
    raise_tables(
        &shared,
        &mut baselines,
        &mut last_baselines,
        &mut inline_baselines,
        &mut last_inline_baselines,
    );
    let vertical = mode.is_vertical();
    let reverse_x = if vertical {
        matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl)
    } else {
        dir == Direction::Rtl
    };
    let reverse_y = vertical && ((dir == Direction::Rtl) != (mode == WritingMode::SidewaysLr));
    let end_x_padding = if reverse_x { padding[3] } else { padding[1] };
    let end_y_padding = if reverse_y { padding[0] } else { padding[2] };
    let scroll_end = crate::fc::ScrollEnd::new(style, end_x_padding, end_y_padding);
    let (end_x, end_y) = if scroll_end.include_margins {
        (scroll_end.padding_x, scroll_end.padding_y)
    } else {
        (0.0, 0.0)
    };
    let (mut ink, mut max_x, mut max_y) = (root_rect, root_rect.width, root_rect.height);
    let mut root_last: Option<FragmentId> = None;
    for child in &mut laid {
        if matches!(
            child.align_b,
            AlignValue::Baseline | AlignValue::LastBaseline
        ) {
            let last = child.align_b == AlignValue::LastBaseline;
            let (table, row) = if last {
                (&last_baselines, child.last_row)
            } else {
                (&baselines, child.row)
            };
            let base = table_base(table, row, child.mode, true);
            if last {
                child.y = child.area_end - base - child.last_baseline;
            } else {
                child.y += base - child.baseline - child.bm[0];
            }
        }
        if child.inline_baseline_aligned() {
            let end = child.inline_end_group;
            let table = if end {
                &last_inline_baselines
            } else {
                &inline_baselines
            };
            let col = if end { child.last_col } else { child.col };
            let base = table_base(table, col, child.mode, false);
            if end {
                child.x = child.area_inline_end - base - child.inline_baseline;
            } else {
                child.x += base - child.inline_baseline - child.im[0];
            }
        }
        let logical = LogicalRect {
            origin: LogicalPoint {
                inline: child.x,
                block: child.y,
            },
            size: LogicalSize {
                inline: child.inline,
                block: child.block,
            },
        };
        let mut target = logical.to_physical(physical, mode, dir);
        target.x += child.rel_x;
        target.y += child.rel_y;
        let margins = LogicalEdges {
            inline_start: child.im[0],
            inline_end: child.im[1],
            block_start: child.bm[0],
            block_end: child.bm[1],
        };
        crate::fc::flex::helpers::place_fragment(
            ctx,
            child.id,
            target,
            child.padding,
            child.border,
            margins.to_physical(mode, dir),
        );
        root_last = ctx.fragments.append_child_after(root, root_last, child.id);
        if let Some(fragment) = ctx.fragments.get(child.id) {
            let ink_overflow = fragment.ink_overflow(ctx.fragments);
            let margin = fragment.margin(ctx.fragments);
            let ink_parent = rect(
                fragment.border_rect.x + ink_overflow.x,
                fragment.border_rect.y + ink_overflow.y,
                ink_overflow.width,
                ink_overflow.height,
            );
            ink = union_rect(ink, ink_parent);
            // A relative offset moves the box, but not the margin and padding after it.
            let right = fragment.border_rect.x + fragment.border_rect.width;
            let bottom = fragment.border_rect.y + fragment.border_rect.height;
            max_x = max_x.max(right.max(right - child.rel_x + margin.right + end_x));
            max_y = max_y.max(bottom.max(bottom - child.rel_y + margin.bottom + end_y));
        }
    }
    apply_shared(
        ctx,
        &mut shared,
        &baselines,
        &last_baselines,
        &inline_baselines,
        &last_inline_baselines,
        mode,
        reverse_x,
        reverse_y,
    );
    if space.subgrid_rows.is_some() || space.subgrid_cols.is_some() {
        let records = record_shared(
            &laid,
            shared,
            &baselines,
            &last_baselines,
            &inline_baselines,
            &last_inline_baselines,
            &rows,
            &rpos,
            final_gap_r,
            oy,
            &cols,
            &cpos,
            gap_c,
            ox,
            space.subgrid_rows.is_some(),
            space.subgrid_cols.is_some(),
        );
        if !records.is_empty() {
            ctx.fragments.set_subgrid_baselines(root, records);
        }
    }
    let first = container_baseline(ctx, &laid, false, mode);
    let last = container_baseline(ctx, &laid, true, mode);
    if let Some(fragment) = ctx.fragments.get_mut(root) {
        fragment.set_first_baseline(first);
        fragment.set_last_baseline(last);
    }
    ctx.fragments.set_ink_overflow(root, ink);
    ctx.fragments.set_scroll_overflow(
        root,
        PhysicalSize {
            width: max_x.max(root_rect.width),
            height: max_y.max(root_rect.height),
        },
    );
    if style.position == PositionKind::Sticky {
        crate::fc::block::record_sticky(ctx, id, root, style, root_rect);
    }
    root
}

#[cfg(test)]
mod tests;
