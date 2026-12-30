// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Grid track sizing, placement, and fragment construction.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::box_tree::BoxKind;
use crate::context::{
    ConstraintSpace, ExclusionSpace, OofCandidate, OofStaticPosition, SubgridGaps, SubgridTracks,
};
use crate::fc::block::{
    ratio_block_from_inline, ratio_border_box, ratio_inline_from_block, solve_auto_margins,
};
use crate::fc::align::{effective, AxisCtx, PhysSide};
use crate::fc::inline_block_baseline::is_table;
use crate::fc::probe::Trial;
use crate::fc::{
    border_box_size, is_out_of_flow as is_oof, physical_edges, rect, relative_offset, union_rect,
    LayoutCtx,
};
use crate::fragment::{DetailedGridInfo, FragmentInit, FragmentPayload};
use crate::geometry::{
    Direction, IntrinsicSizes, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges,
    PhysicalRect, PhysicalSize, WritingMode,
};
use crate::sort::{ordered_i32, sort_keyed, stable_by};
use crate::style_extract::{
    layout_length, percent_of, AlignValue, BoxSizing, BoxStyle, DisplayMode, GridLine,
    GridLineNameList, GridRareStyle, GridTrackList, LengthPct, LengthPctAuto, NamedGridLine,
    OverflowMode, PositionKind, TrackSize,
};
use crate::{BoxId, FragmentId};

/// Author line numbers and spans are clamped so dense track storage stays bounded.
const MAX_GRID_LINE: usize = 10_000;
const EPSILON: f32 = 1.0e-4;
static AUTO_TRACK: TrackSize = TrackSize::Auto;
const MAX_PROBE_DEPTH: u8 = 64;
type E4 = [f32; 4];

mod lent_names;
mod subgrid_items;
mod ratio_items;
#[cfg(test)]
mod span_order;
#[cfg(test)]
mod subgrid_gaps;
pub(crate) mod shared_baselines;
use super::keyword_limits::has_block_limits;
use lent_names::{lend_names, placed_tracks, unsized_tracks, Lines, ParentLines, ParentTracks};
use ratio_items::{rowless_inline_size, stretches_explicitly, RatioItem, RowlessInline};
use shared_baselines::{
    apply_shared, collect_shared, grow_columns_for_baselines, has_inline_baseline,
    inline_baseline_group, raise_tables, record_shared, table_base,
};
use subgrid_items::{collect_subgrid_items, map_axis, RootGrid, RootTracks};

thread_local! {
    static PROBE_DEPTH: Cell<u8> = const { Cell::new(0) };
}

struct ProbeGuard;

impl ProbeGuard {
    fn enter() -> Option<Self> {
        PROBE_DEPTH.with(|depth| {
            let value = depth.get();
            if value >= MAX_PROBE_DEPTH {
                return None;
            }
            depth.set(value + 1);
            Some(Self)
        })
    }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        PROBE_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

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
/// The layout of an item at the height of its content, which is there to size its rows. The trial
/// is only here if it can become the layout of the item.
#[derive(Clone, Copy)]
pub(crate) struct Tried {
    area_inline: f32,
    inline: f32,
    outer: f32, // The height with the margins.
    abs_block_y: f32,
    trial: Option<Trial>,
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
/// The occupied column intervals of a row, sorted and disjoint.
type RowSpans = SmallVec<[(usize, usize); 2]>;

struct Occupancy {
    /// Rows grow on demand.
    spans: Vec<RowSpans>,
    rows: usize,
    cols: usize,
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
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct DenseKey {
    fixed_row: Option<usize>,
    fixed_column: Option<usize>,
    row_span: usize,
    column_span: usize,
}
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LineKey {
    line: usize,
    row_span: usize,
    column_span: usize,
}
#[derive(Clone, Copy)]
struct SlotSearch {
    fixed_row: Option<usize>,
    fixed_column: Option<usize>,
    row_span: usize,
    column_span: usize,
    column_flow: bool,
    start: (usize, usize),
    origin: (usize, usize),
    minor: usize,
}
struct ItemLayoutInput<'a> {
    item: &'a Item,
    style: &'a BoxStyle,
    parent: &'a ConstraintSpace,
    mode: WritingMode,
    direction: Direction,
    area: LogicalRect,
    row_definite: bool,
    subgrid_cols: Option<SubgridTracks>,
    subgrid_rows: Option<SubgridTracks>,
    subgrid_gaps: Option<Arc<SubgridGaps>>,
    justify_items: AlignValue,
    align_items: AlignValue,
    justify_items_safe: bool,
    align_items_safe: bool,
    central_baseline: bool,
    parent_style: &'a BoxStyle,
    col_names: &'a [Vec<String>],
    row_names: &'a [Vec<String>],
    margin_extra_i: [f32; 2],
    margin_extra_b: [f32; 2],
    dry: bool,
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
    let min_tracks = tracks(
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
    let max_tracks = tracks(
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
        min_tracks,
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
        max_tracks,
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
    let mut dry_laid: Vec<Option<Laid>> = (0..items.len()).map(|_| None).collect();
    for (pos, &index) in trial_order.iter().enumerate() {
        if let Some(laid) = lay_out(ctx, &items[index], true) {
            dry_laid[index] = Some(laid);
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
    let mut laid = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        if let Some(trial) = item.tried.and_then(|tried| tried.trial) {
            ctx.fragments.release();
            let start = trial.first_left - first_left;
            let end = start + trial.left;
            ctx.oof_candidates
                .extend_from_slice(waiting.get(start..end).unwrap_or(&[]));
            laid.extend(dry_laid[index].take());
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

fn collect(
    ctx: &mut LayoutCtx<'_>,
    id: BoxId,
    space: &ConstraintSpace,
    nc: usize,
    nr: usize,
    row_fixed: &[Option<f32>],
    col_fixed: &[Option<f32>],
    row_gap: f32,
    col_gap: f32,
    col_names: &[Vec<String>],
    row_names: &[Vec<String>],
    block_basis_fallback: Option<f32>,
) -> (Vec<Item>, Vec<Item>) {
    let col_index = LineIndex::new(col_names);
    let row_index = LineIndex::new(row_names);
    let boxes = ctx.boxes;
    let Some(parent) = boxes.get(id) else {
        return (Vec::new(), Vec::new());
    };
    let parent_style = boxes.style_by_id(parent.style_id);
    let (mode, dir) = (parent_style.writing_mode, parent_style.direction);
    let mut all = Vec::new();
    for (order, child_id) in boxes.children(id).enumerate() {
        let Some(child) = boxes.get(child_id) else {
            continue;
        };
        let child_style = boxes.style_by_id(child.style_id);
        let oof = is_oof(child_style);
        let col = resolve_axis(
            child_style.grid_column(),
            child_style.grid_rare(),
            Axis::Columns,
            &col_index,
            nc,
        );
        let row = resolve_axis(
            child_style.grid_row(),
            child_style.grid_rare(),
            Axis::Rows,
            &row_index,
            nr,
        );
        let subgridded = |list: &GridTrackList, inherited: Option<&SubgridTracks>| {
            !oof && matches!(list, GridTrackList::Subgrid) && inherited.is_some()
        };
        let sub_cols = subgridded(
            parent_style.grid_template_columns(),
            space.subgrid_cols.as_ref(),
        );
        let sub_rows = subgridded(
            parent_style.grid_template_rows(),
            space.subgrid_rows.as_ref(),
        );
        let col_unclamped = col.start;
        let row_unclamped = row.start;
        let col = if sub_cols {
            clamp_to_subgrid(col, nc)
        } else {
            col
        };
        let row = if sub_rows {
            clamp_to_subgrid(row, nr)
        } else {
            row
        };
        let flow_line = if parent_style.grid_auto_flow_column() {
            if sub_cols {
                col_unclamped
            } else {
                None
            }
        } else if sub_rows {
            row_unclamped
        } else {
            None
        };
        let overflow_line = flow_line.or_else(|| {
            if row.start != row_unclamped {
                row_unclamped
            } else if col.start != col_unclamped {
                col_unclamped
            } else {
                None
            }
        });
        let row_start = row.start.map_or(0, |v| v.max(0) as usize);
        let col_start = col.start.map_or(0, |v| v.max(0) as usize);
        let child_mode = child_style.writing_mode;
        let child_dir = child_style.direction;
        let (row_axis, _) = map_axis(mode, dir, child_mode, child_dir, Axis::Rows);
        let (col_axis, _) = map_axis(mode, dir, child_mode, child_dir, Axis::Columns);
        let span_along = |axis: Axis| match axis {
            Axis::Columns => (col_start, col.span),
            Axis::Rows => (row_start, row.span),
        };
        let block_basis = if row_axis == Axis::Columns {
            row_span_basis(col_fixed, col_start, col.span, col_gap)
        } else {
            row_span_basis(row_fixed, row_start, row.span, row_gap)
        }
        .or(block_basis_fallback);
        let child_space = if oof {
            None
        } else {
            child_subgrid_space(
                child_style,
                space,
                row_axis,
                col_axis,
                span_along(row_axis),
                span_along(col_axis),
                row_gap,
                col_gap,
            )
        };
        let measure_space = child_space.as_ref().unwrap_or(space);
        let contribution = if oof {
            Contribution::default()
        } else {
            let lines = ParentLines {
                style: parent_style,
                mode,
                dir,
                cols: col_names,
                rows: row_names,
            };
            let covered = Lines {
                col: (col_start, col.span),
                row: (row_start, row.span),
            };
            let _names = lend_names(
                ctx.boxes.subgrid_names(),
                child_id,
                child_style,
                lines,
                covered,
            );
            contribution(
                ctx,
                child_id,
                child_style,
                measure_space,
                mode,
                dir,
                parent_style.align_items(),
                block_basis,
                false,
            )
        };
        let item = Item {
            id: child_id,
            col,
            row,
            x: 0,
            y: 0,
            contribution,
            skip_cols: false,
            skip_rows: false,
            overflow_line,
            inset_i: 0.0,
            extra_b: 0.0,
            frame_b: 0.0,
            frame_i: 0.0,
            inherited_rows: false,
            own_col: None,
            tried: None,
        };
        all.push((child_style.order(), order, oof, item));
    }
    sort_keyed(&mut all, &mut |entry| (ordered_i32(entry.0), entry.1));
    let (mut flow, mut oof) = (Vec::new(), Vec::new());
    for (_, _, out, item) in all {
        if out {
            oof.push(item)
        } else {
            flow.push(item)
        }
    }
    (flow, oof)
}

/// Block size and block-axis baseline of an orthogonal item in a column of `block_available`.
/// Its rows are not known yet, so its text stays on one line.
fn probe_orthogonal_item(
    ctx: &mut LayoutCtx<'_>,
    id: BoxId,
    s: &BoxStyle,
    space: &ConstraintSpace,
    block_available: f32,
    last: bool,
) -> (f32, Option<f32>) {
    let intrinsic = ctx.measure_intrinsic(id, space);
    let (p, b, m) = edges(s, Some(block_available));
    let inset = logical(add(p, b), s.writing_mode, s.direction);
    let margin = logical(m, s.writing_mode, s.direction);
    let outer = inset.inline_start + inset.inline_end + margin.inline_start + margin.inline_end;
    let inline = crate::fc::block::orthogonal_fit(
        ctx,
        intrinsic,
        s.writing_mode.is_vertical(),
        space.pct_block,
        outer,
    );
    let mut cs = space.clone();
    cs.writing_mode = s.writing_mode;
    cs.direction = s.direction;
    cs.set_annotation_space(0.0);
    cs.set_trim_start(false);
    cs.set_trim_end(false);
    cs.available = LogicalSize {
        inline,
        block: block_available,
    };
    cs.pct_inline = None;
    cs.pct_block = Some(block_available);
    cs.fixed_inline = None;
    cs.fixed_block = None;
    cs.used_inline = None;
    cs.used_block = None;
    cs.definite_block = false;
    cs.is_new_bfc = true;
    cs.set_subgrid_cols(None);
    cs.set_subgrid_rows(None);
    cs.orthogonal = false;
    let probed = ctx.probe(id, &cs);
    (
        probed.block_size(s.writing_mode),
        probed.block_baseline(s.writing_mode, last),
    )
}

fn probe_orthogonal_block(
    ctx: &mut LayoutCtx<'_>,
    id: BoxId,
    s: &BoxStyle,
    space: &ConstraintSpace,
    inline: f32,
) -> f32 {
    let inline = inline.max(0.0);
    let mut cs = space.clone();
    cs.writing_mode = s.writing_mode;
    cs.direction = s.direction;
    cs.set_annotation_space(0.0);
    cs.set_trim_start(false);
    cs.set_trim_end(false);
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
    ctx.probe(id, &cs).block_size(s.writing_mode)
}

/// Add the line names that a subgrid takes from its parent.
fn merge_inherited_names(
    names: &RefCell<FxHashMap<(BoxId, bool), Vec<Vec<String>>>>,
    id: BoxId,
    style: &BoxStyle,
    col_names: &mut Vec<Vec<String>>,
    row_names: &mut Vec<Vec<String>>,
) {
    let inherited = |rows: bool| names.borrow().get(&(id, rows)).cloned();
    if matches!(style.grid_template_columns(), GridTrackList::Subgrid) {
        if let Some(names) = inherited(false) {
            *col_names = merge_subgrid_names(names, std::mem::take(col_names));
        }
    }
    if matches!(style.grid_template_rows(), GridTrackList::Subgrid) {
        if let Some(names) = inherited(true) {
            *row_names = merge_subgrid_names(names, std::mem::take(row_names));
        }
    }
}

fn parent_tracks(space: &ConstraintSpace, axis: Axis, gap_c: f32, gap_r: f32) -> (&[f32], f32) {
    match axis {
        Axis::Columns => space
            .subgrid_cols
            .as_ref()
            .map_or((&[][..], gap_c), |parent| {
                (parent.track_sizes.as_slice(), parent.gutter)
            }),
        Axis::Rows => space
            .subgrid_rows
            .as_ref()
            .map_or((&[][..], gap_r), |parent| {
                (parent.track_sizes.as_slice(), parent.gutter)
            }),
    }
}

fn child_subgrid_space(
    child_style: &BoxStyle,
    space: &ConstraintSpace,
    row_axis: Axis,
    col_axis: Axis,
    row_place: (usize, usize),
    col_place: (usize, usize),
    row_gap: f32,
    col_gap: f32,
) -> Option<ConstraintSpace> {
    let (tracks, gutter) = parent_tracks(space, row_axis, col_gap, row_gap);
    let (rs, rspan) = row_place;
    let row_sub = row_subgrid_space(child_style, space, rs, rspan, tracks, gutter);
    let col_sub = is_subgrid_in(child_style, Axis::Columns);
    if row_sub.is_none() && !col_sub {
        return None;
    }
    let mut cs = row_sub.unwrap_or_else(|| space.clone());
    if col_sub {
        let (col_tracks, col_gutter) = parent_tracks(space, col_axis, col_gap, row_gap);
        let (cs_start, cs_span) = col_place;
        let span = cs_span.max(1);
        let end = cs_start.saturating_add(span).min(col_tracks.len());
        let sizes = if cs_start < end {
            col_tracks[cs_start..end].to_vec()
        } else {
            vec![0.0; span]
        };
        cs.set_subgrid_cols(Some(SubgridTracks {
            track_sizes: sizes,
            gutter: col_gutter,
        }));
    }
    Some(cs)
}

/// A row-subgrid child is measured with the parent rows it spans as its inherited rows.
fn row_subgrid_space(
    child_style: &BoxStyle,
    space: &ConstraintSpace,
    row_start: usize,
    row_span: usize,
    tracks: &[f32],
    gutter: f32,
) -> Option<ConstraintSpace> {
    if !is_subgrid_in(child_style, Axis::Rows) {
        return None;
    }
    let span = row_span.max(1);
    let end = row_start.saturating_add(span).min(tracks.len());
    let sizes = if row_start < end {
        tracks[row_start..end].to_vec()
    } else {
        vec![0.0; span]
    };
    let mut cs = space.clone();
    cs.set_subgrid_rows(Some(SubgridTracks {
        track_sizes: sizes,
        gutter,
    }));
    Some(cs)
}

fn auto_or_stretch(value: LengthPctAuto) -> bool {
    value.is_auto_sizing() || value.has_stretch_basis()
}

fn contribution(
    ctx: &mut LayoutCtx<'_>,
    id: BoxId,
    s: &BoxStyle,
    space: &ConstraintSpace,
    mode: WritingMode,
    dir: Direction,
    align_items: AlignValue,
    block_basis: Option<f32>,
    measure_block: bool,
) -> Contribution {
    let p = s.padding().map(|v| v.resolve_or_zero(None).max(0.0));
    let replaced = ctx
        .boxes
        .get(id)
        .is_some_and(|n| n.kind == BoxKind::Replaced);
    if replaced {
        let m = logical_margins(s.margin, None, mode, dir);
        let mi = m.inline_start.unwrap_or(0.0) + m.inline_end.unwrap_or(0.0);
        let mb = m.block_start.unwrap_or(0.0) + m.block_end.unwrap_or(0.0);
        let mut measure_space = space.clone();
        measure_space.pct_block = block_basis;
        measure_space.pct_inline = None;
        measure_space.orthogonal = false;
        measure_space.ignore_preferred_inline = false;
        measure_space.set_annotation_space(0.0);
        measure_space.set_trim_start(false);
        measure_space.set_trim_end(false);
        let meta = crate::fc::replaced_oof::metadata_in(ctx, id, &measure_space);
        let size = crate::fc::replaced_oof::natural_size_in(s, &meta, &measure_space);
        let logical_size = PhysicalSize {
            width: size.width,
            height: size.height,
        }
        .to_logical(mode);
        let pct = |value: LengthPctAuto| match value {
            LengthPctAuto::Percent(pct) => pct != 0.0,
            LengthPctAuto::Calc { pct, .. } => pct != 0.0,
            _ => false,
        };
        // A percentage limit lets the box shrink with its area just as a percentage size does.
        let width_pct =
            pct(axis_value(s, mode, Axis::Columns)) || pct(axis_max(s, mode, Axis::Columns));
        let height_pct = pct(axis_value(s, mode, Axis::Rows));
        let width_auto = auto_or_stretch(axis_value(s, mode, Axis::Columns))
            || axis_value(s, mode, Axis::Columns).has_percentage();
        let height_auto = auto_or_stretch(axis_value(s, mode, Axis::Rows))
            || axis_value(s, mode, Axis::Rows).has_percentage();
        let mut inline_size = logical_size.inline;
        let ratio = crate::fc::replaced_oof::effective_ratio(s, ctx.boxes.meta(id))
            .filter(|v| v.is_finite() && *v > 0.0);
        if width_auto && height_auto && s.align_self() == AlignValue::Stretch {
            if let (Some(r), Some(basis)) = (ratio, block_basis) {
                let b = s.border.map(|v| v.max(0.0));
                let pb = logical(add(p, b), mode, dir);
                let block_inset = pb.block_start + pb.block_end;
                let content_b = (basis - block_inset - mb).max(0.0);
                inline_size = inline_size.max(inline_from_block(content_b, r, mode));
            }
        }
        let (min_i, max_i) = if meta.is_form_control {
            let natural = inline_size + mi;
            let boxes = ctx.boxes;
            let least = boxes.get(id).and_then(|node| {
                let b = s.border.map(|v| v.max(0.0));
                let pb = logical(add(p, b), mode, dir);
                let pb_i = pb.inline_start + pb.inline_end;
                let least = crate::fc::replaced_oof::compressed_control(
                    boxes,
                    id,
                    node,
                    axis_value(s, mode, Axis::Columns),
                    pb_i,
                    s.box_sizing,
                )?;
                let content = |value: LengthPctAuto| {
                    value
                        .resolve(Some(0.0))
                        .filter(|v| v.is_finite())
                        .map(|v| content_size(s, v.max(0.0), pb_i))
                };
                let min_w = content(axis_min(s, mode, Axis::Columns)).unwrap_or(0.0);
                let max_value = axis_max(s, mode, Axis::Columns);
                let max_w = if max_value.has_percentage() {
                    f32::INFINITY
                } else {
                    content(max_value).unwrap_or(f32::INFINITY)
                }
                .max(min_w);
                Some(least.max(min_w).min(max_w).max(0.0) + pb_i)
            });
            match least {
                Some(least) => {
                    let min_i = least + mi;
                    let max_i = if meta.is_color_input { min_i } else { natural };
                    (min_i, max_i)
                }
                None => (natural, natural),
            }
        } else if width_pct {
            (mi, inline_size + mi)
        } else {
            (inline_size + mi, inline_size + mi)
        };
        return Contribution {
            min_i,
            max_i,
            min_b: if height_pct {
                mb
            } else {
                logical_size.block + mb
            },
            max_b: logical_size.block + mb,
            natural_b: None,
            inline_auto: width_auto,
            block_auto: height_auto,
            zero_min_i: None,
            floor_i: None,
            floor_b: None,
            baseline_i: 0.0,
            widest_i: None,
            zero_min_b: None,
        };
    }
    let has_limits = ctx.has_keyword_limits(id, s);
    let limited = has_limits.then(|| {
        let mut room = space.clone();
        room.available.inline = f32::INFINITY;
        (room.pct_inline, room.fixed_inline) = (None, None);
        ctx.with_inline_limits(id, s, &room)
    });
    let s = limited.as_deref().unwrap_or(s);
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(s.margin, None, mode, dir);
    let mi = m.inline_start.unwrap_or(0.0) + m.inline_end.unwrap_or(0.0);
    let mb = m.block_start.unwrap_or(0.0) + m.block_end.unwrap_or(0.0);
    let mut measure_space = space.clone();
    if block_basis.is_some() {
        measure_space.pct_block = block_basis;
    }
    measure_space.set_annotation_space(0.0);
    measure_space.set_trim_start(false);
    measure_space.set_trim_end(false);
    let stretched = block_basis.filter(|_| {
        s.writing_mode.is_vertical() == mode.is_vertical()
            && auto_or_stretch(axis_value(s, mode, Axis::Rows))
            && effective(s.align_self(), align_items, false) == AlignValue::Stretch
            && auto_count(m.block_start, m.block_end) == 0
    });
    let stretched_b = stretched.map(|area| (area - mb - pb.block_start - pb.block_end).max(0.0));
    if let Some(height) = stretched_b {
        measure_space.pct_block = Some(height);
        measure_space.definite_block = true;
    }
    measure_space.pct_inline = None;
    measure_space.orthogonal = false;
    measure_space.ignore_preferred_inline = false;
    let intrinsic = ctx.measure_intrinsic(id, &measure_space);
    let orthogonal = s.writing_mode.is_vertical() != mode.is_vertical();
    let (intrinsic_i_min, intrinsic_i_max, intrinsic_b_min, intrinsic_b_max) = if orthogonal {
        let item_pb = logical(add(p, b), s.writing_mode, s.direction);
        let item_inline_inset = item_pb.inline_start + item_pb.inline_end;
        let inline_value = axis_value(s, s.writing_mode, Axis::Columns);
        let min_inline = axis_min(s, s.writing_mode, Axis::Columns)
            .resolve(block_basis)
            .filter(|v| v.is_finite())
            .map(|v| content_size(s, v.max(0.0), item_inline_inset))
            .unwrap_or(0.0)
            .max(0.0);
        let max_inline = axis_max(s, s.writing_mode, Axis::Columns)
            .resolve(block_basis)
            .filter(|v| v.is_finite())
            .map(|v| content_size(s, v.max(0.0), item_inline_inset))
            .unwrap_or(f32::INFINITY)
            .max(min_inline);
        let available_inline = block_basis.map(|basis| (basis - item_inline_inset - mb).max(0.0));
        let fit_inline = available_inline.map_or(intrinsic.max_content, |available| {
            intrinsic
                .max_content
                .min(available)
                .max(intrinsic.min_content)
        });
        let inline = inline_value
            .resolve(block_basis)
            .filter(|v| v.is_finite())
            .map(|v| content_size(s, v.max(0.0), item_inline_inset))
            .unwrap_or(match inline_value {
                LengthPctAuto::MaxContent => intrinsic.max_content,
                LengthPctAuto::MinContent => intrinsic.min_content,
                _ => fit_inline,
            })
            .max(min_inline)
            .min(max_inline)
            .max(0.0);
        let border_block = probe_orthogonal_block(ctx, id, s, &measure_space, inline);
        let content_block = (border_block - (pb.inline_start + pb.inline_end)).max(0.0);
        (
            content_block,
            content_block,
            intrinsic.min_content,
            intrinsic.max_content,
        )
    } else {
        (intrinsic.min_content, intrinsic.max_content, 0.0, 0.0)
    };
    let inset_i = pb.inline_start + pb.inline_end;
    let inline_value = axis_value(s, mode, Axis::Columns);
    let width_auto = auto_or_stretch(inline_value) || inline_value.has_percentage();
    let height_auto = auto_or_stretch(axis_value(s, mode, Axis::Rows))
        || axis_value(s, mode, Axis::Rows).has_percentage();
    let preferred_i_raw = inline_value.resolve(None).filter(|v| v.is_finite());
    let preferred_i = preferred_i_raw
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .unwrap_or(0.0);
    let min_i_value = axis_min(s, mode, Axis::Columns);
    let min_i = min_i_value
        .resolve(None)
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .or_else(|| {
            min_i_value
                .is_auto_basis_calc()
                .then(|| min_i_value.calc_size_auto(0.0, inset_i, s.box_sizing, None))
        })
        .unwrap_or(0.0);
    let max_i_value = axis_max(s, mode, Axis::Columns);
    let max_i = max_i_value
        .resolve(None)
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .or_else(|| {
            max_i_value
                .is_auto_basis_calc()
                .then(|| max_i_value.calc_size_auto(f32::INFINITY, inset_i, s.box_sizing, None))
        })
        .unwrap_or(f32::INFINITY)
        .max(min_i);
    let (mut minc, mut maxc) = match inline_value {
        LengthPctAuto::MinContent => {
            let value = clamp(intrinsic_i_min, min_i, max_i);
            (value, value)
        }
        LengthPctAuto::MaxContent => {
            let value = clamp(intrinsic_i_max.max(intrinsic_i_min), min_i, max_i);
            (value, value)
        }
        _ if preferred_i_raw.is_some() => {
            let value = clamp(preferred_i, min_i, max_i);
            (value, value)
        }
        _ => {
            let minc = clamp(intrinsic_i_min.max(preferred_i), min_i, max_i);
            let maxc = clamp(intrinsic_i_max.max(preferred_i).max(minc), min_i, max_i);
            (minc, maxc)
        }
    };
    if is_table(ctx, id) {
        (minc, maxc) = (minc.max(intrinsic_i_min), maxc.max(intrinsic_i_min));
    }
    let ratio = crate::fc::replaced_oof::effective_ratio(s, ctx.boxes.meta(id))
        .filter(|v| v.is_finite() && *v > 0.0);
    let inset_b = pb.block_start + pb.block_end;
    let border_box = ratio_border_box(s);
    let block_value = axis_value(s, mode, Axis::Rows);
    // The trial of its row finds the height of an item that its content limits.
    let from_trial = has_limits && !orthogonal && has_block_limits(s);
    let preferred_b = block_value
        .resolve(block_basis)
        .filter(|v| v.is_finite() && !from_trial)
        .map(|v| content_size(s, v.max(0.0), inset_b));
    if let (Some(r), true, Some(b)) = (ratio, width_auto, preferred_b.or(stretched_b)) {
        let transferred =
            ratio_inline_from_block(r, b, inset_i, inset_b, mode.is_vertical(), border_box);
        minc = minc.max(transferred).min(max_i);
        maxc = maxc.max(transferred).max(minc).min(max_i);
    }
    let (mut minb, mut maxb) = match preferred_b {
        Some(v) => (v, v),
        None if orthogonal => (
            intrinsic_b_min.max(0.0),
            intrinsic_b_max.max(intrinsic_b_min).max(0.0),
        ),
        None if measure_block => {
            let inline = intrinsic.max_content;
            let block = probe_orthogonal_block(ctx, id, s, &measure_space, inline);
            let content_block = (block - pb.block_start - pb.block_end).max(0.0);
            (content_block, content_block)
        }
        None => ratio.map_or((0.0, 0.0), |r| {
            let block = |inline| {
                ratio_block_from_inline(r, inline, inset_i, inset_b, mode.is_vertical(), border_box)
            };
            (block(minc), block(maxc))
        }),
    };
    let min_b_value = axis_min(s, mode, Axis::Rows);
    let min_b = resolve_non_pct(min_b_value)
        .map(|v| content_size(s, v.max(0.0), inset_b))
        .or_else(|| {
            min_b_value
                .is_auto_basis_calc()
                .then(|| min_b_value.calc_size_auto(0.0, inset_b, s.box_sizing, None))
        })
        .unwrap_or(0.0);
    let max_b_value = axis_max(s, mode, Axis::Rows);
    let max_b = resolve_non_pct(max_b_value)
        .map(|v| content_size(s, v.max(0.0), inset_b))
        .or_else(|| {
            max_b_value
                .is_auto_basis_calc()
                .then(|| max_b_value.calc_size_auto(f32::INFINITY, inset_b, s.box_sizing, None))
        })
        .unwrap_or(f32::INFINITY)
        .max(min_b);
    minb = clamp(minb, min_b, max_b);
    maxb = clamp(maxb.max(minb), min_b, max_b);
    let edges_i = pb.inline_start + pb.inline_end + mi;
    let edges_b = pb.block_start + pb.block_end + mb;
    let scrolls = matches!(
        s.overflow_x,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    );
    let has_floor = |axis: Axis| scrolls || !auto_or_stretch(axis_min(s, mode, axis));
    let widens = is_table(ctx, id) && inline_value.is_auto_sizing() && !orthogonal;
    let widest_i = widens.then(|| {
        let widest = crate::fc::table::widest_item(ctx, id, &measure_space);
        widest.max(maxc) + edges_i
    });
    Contribution {
        widest_i,
        floor_i: (width_auto && has_floor(Axis::Columns)).then_some(min_i + edges_i),
        floor_b: (height_auto && has_floor(Axis::Rows)).then_some(min_b + edges_b),
        min_i: minc + edges_i,
        max_i: maxc + edges_i,
        min_b: minb + edges_b,
        max_b: maxb + edges_b,
        natural_b: None,
        inline_auto: width_auto,
        block_auto: height_auto,
        baseline_i: 0.0,
        zero_min_i: (width_auto && auto_or_stretch(axis_min(s, mode, Axis::Columns)))
            .then_some(edges_i),
        zero_min_b: (height_auto && auto_or_stretch(axis_min(s, mode, Axis::Rows)))
            .then_some(edges_b),
    }
}

pub(crate) fn axis_value(s: &BoxStyle, mode: WritingMode, axis: Axis) -> LengthPctAuto {
    match (mode.is_vertical(), axis) {
        (false, Axis::Columns) | (true, Axis::Rows) => s.width,
        (false, Axis::Rows) | (true, Axis::Columns) => s.height,
    }
}
pub(crate) fn axis_min(s: &BoxStyle, mode: WritingMode, axis: Axis) -> LengthPctAuto {
    match (mode.is_vertical(), axis) {
        (false, Axis::Columns) | (true, Axis::Rows) => s.min_width(),
        (false, Axis::Rows) | (true, Axis::Columns) => s.min_height(),
    }
}
pub(crate) fn axis_max(s: &BoxStyle, mode: WritingMode, axis: Axis) -> LengthPctAuto {
    match (mode.is_vertical(), axis) {
        (false, Axis::Columns) | (true, Axis::Rows) => s.max_width(),
        (false, Axis::Rows) | (true, Axis::Columns) => s.max_height(),
    }
}
pub(crate) fn resolve_non_pct(value: LengthPctAuto) -> Option<f32> {
    match value {
        LengthPctAuto::Px(v) => Some(v),
        LengthPctAuto::Calc { px, pct: 0.0 } => Some(px),
        _ => None,
    }
}

fn transferred_inline_min(s: &BoxStyle, space: &ConstraintSpace) -> Option<f32> {
    let ratio = s.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0)?;
    let mode = s.writing_mode;
    let inline_value = axis_value(s, mode, Axis::Columns);
    if !matches!(
        inline_value,
        LengthPctAuto::Auto
            | LengthPctAuto::MinContent
            | LengthPctAuto::MaxContent
            | LengthPctAuto::FitContent
            | LengthPctAuto::CalcSize { .. }
    ) {
        return None;
    }
    let min_block = axis_min(s, mode, Axis::Rows)
        .resolve(space.pct_block)
        .filter(|v| v.is_finite())?;
    let p = s.padding().map(|v| v.resolve_or_zero(None).max(0.0));
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, s.direction);
    let inset_b = pb.block_start + pb.block_end;
    let content_min_b = content_size(s, min_block.max(0.0), inset_b);
    if content_min_b <= 0.0 {
        return None;
    }
    Some(inline_from_block(content_min_b, ratio, mode).max(0.0))
}

/// Line indices per name, in increasing order, built once per grid axis.
#[derive(Default)]
struct LineIndex<'a> {
    lines: usize,
    by_name: FxHashMap<&'a str, Vec<isize>>,
}

impl<'a> LineIndex<'a> {
    fn new(names: &'a [Vec<String>]) -> Self {
        let mut index = Self {
            lines: names.len(),
            by_name: FxHashMap::default(),
        };
        for (line, list) in names.iter().enumerate() {
            let line = line as isize;
            for name in list {
                let lines = index.by_name.entry(name.as_str()).or_default();
                if lines.last() != Some(&line) {
                    lines.push(line);
                }
            }
        }
        index
    }

    fn get(&self, name: &str) -> &[isize] {
        match self.by_name.get(name) {
            Some(lines) => lines,
            None => &[],
        }
    }
}

enum AxisLine {
    Auto,
    Line(isize),
    Span { count: usize, name: Option<String> },
}

pub(crate) fn resolve_axis(
    lines: (GridLine, GridLine),
    rare: Option<&GridRareStyle>,
    axis: Axis,
    names: &LineIndex<'_>,
    count: usize,
) -> Placement {
    let (named_start, named_end) = match (axis, rare) {
        (Axis::Columns, Some(grid)) => (grid.col_start.as_ref(), grid.col_end.as_ref()),
        (Axis::Rows, Some(grid)) => (grid.row_start.as_ref(), grid.row_end.as_ref()),
        _ => (None, None),
    };
    let a = axis_line(lines.0, named_start, names, count, true);
    let b = axis_line(lines.1, named_end, names, count, false);
    let (start, span) = match (a, b) {
        (AxisLine::Line(x), AxisLine::Line(y)) if y > x => (Some(x), (y - x) as usize),
        (AxisLine::Line(x), AxisLine::Line(y)) if y < x => (Some(y), (x - y) as usize),
        (AxisLine::Line(x), AxisLine::Span { count, name }) => {
            let span = name.map_or(count, |name| named_span_forward(x, count, &name, names));
            (Some(x), span)
        }
        (AxisLine::Span { count, name }, AxisLine::Line(y)) => {
            let span = name.map_or(count, |name| named_span_backward(y, count, &name, names));
            (Some(y - span as isize), span)
        }
        (AxisLine::Line(x), _) => (Some(x), 1),
        (_, AxisLine::Line(y)) => (Some(y - 1), 1),
        (AxisLine::Span { count, .. }, AxisLine::Auto)
        | (AxisLine::Auto, AxisLine::Span { count, .. }) => (None, count),
        (AxisLine::Span { count: a, .. }, AxisLine::Span { count: b, .. }) => (None, a.max(b)),
        _ => (None, 1),
    };
    Placement {
        start,
        span: span.clamp(1, MAX_GRID_LINE),
    }
}

/// A subgrid has no implicit tracks, so its items are clamped into the tracks it spans.
fn clamp_to_subgrid(placement: Placement, count: usize) -> Placement {
    let count = count.max(1);
    let Some(start) = placement.start else {
        return Placement {
            start: None,
            span: placement.span.min(count),
        };
    };
    let last = count as isize - 1;
    let end = start
        .saturating_add(placement.span as isize)
        .clamp(1, count as isize);
    let start = start.clamp(0, last).min(end - 1);
    Placement {
        start: Some(start),
        span: (end - start) as usize,
    }
}

fn clamp_placed(items: &mut [Item], axis: Axis, count: usize) {
    let count = count.max(1);
    for i in items {
        let (start, span) = if axis == Axis::Columns {
            (&mut i.x, &mut i.col.span)
        } else {
            (&mut i.y, &mut i.row.span)
        };
        let end = start.saturating_add(*span).clamp(1, count);
        *start = (*start).clamp(0, count - 1).min(end - 1);
        *span = end - *start;
    }
}

fn axis_line(
    line: GridLine,
    named: Option<&NamedGridLine>,
    names: &LineIndex<'_>,
    count: usize,
    is_start: bool,
) -> AxisLine {
    if let Some(named) = named {
        if named.is_span {
            let count = usize::from(named.line_num.unsigned_abs()).max(1);
            return AxisLine::Span {
                count,
                name: Some(named.name.clone()),
            };
        }
        if named.line_num == 0 {
            let target = format!("{}-{}", named.name, if is_start { "start" } else { "end" });
            if let Some(&index) = names.get(&target).first() {
                return AxisLine::Line(index);
            }
        }
        let occurrences = names.get(&named.name);
        let number = isize::from(named.line_num);
        let index = if number < 0 {
            let from_end = (-number) as usize;
            if from_end <= occurrences.len() {
                occurrences[occurrences.len() - from_end]
            } else {
                let extra = from_end - occurrences.len();
                -(extra as isize)
            }
        } else {
            let nth = number.max(1) as usize;
            if nth <= occurrences.len() {
                occurrences[nth - 1]
            } else {
                let extra = nth - occurrences.len();
                count as isize + extra as isize
            }
        };
        return AxisLine::Line(index);
    }
    match line {
        GridLine::Line(_) => line_index(line, count).map_or(AxisLine::Auto, AxisLine::Line),
        GridLine::Span(n) => AxisLine::Span {
            count: usize::from(n).max(1),
            name: None,
        },
        GridLine::Auto => AxisLine::Auto,
    }
}

fn named_span_forward(start: isize, count: usize, name: &str, names: &LineIndex<'_>) -> usize {
    let occurrences = names.get(name);
    let first = occurrences.partition_point(|&index| index <= start);
    let seen = occurrences.len() - first;
    if count <= seen {
        return (occurrences[first + count - 1] - start) as usize;
    }
    // Lines after the explicit grid count as having every name.
    let last = names.lines as isize - 1;
    (last.max(start) - start) as usize + (count - seen)
}

fn named_span_backward(end: isize, count: usize, name: &str, names: &LineIndex<'_>) -> usize {
    let occurrences = names.get(name);
    let seen = occurrences.partition_point(|&index| index < end);
    if count <= seen {
        return (end - occurrences[seen - count]) as usize;
    }
    // Lines before the explicit grid count as having every name.
    end.max(0) as usize + (count - seen)
}

fn line_index(line: GridLine, count: usize) -> Option<isize> {
    match line {
        GridLine::Line(n) if n > 0 => Some(isize::from(n) - 1),
        GridLine::Line(n) if n < 0 => Some(count as isize + 1 + isize::from(n)),
        _ => None,
    }
}

pub(crate) fn auto_tracks<'a>(style: &'a BoxStyle, axis: Axis) -> &'a [TrackSize] {
    let single = match axis {
        Axis::Columns => style.grid_auto_columns(),
        Axis::Rows => style.grid_auto_rows(),
    };
    let list = style.grid_rare().map(|grid| match axis {
        Axis::Columns => grid.auto_columns.as_slice(),
        Axis::Rows => grid.auto_rows.as_slice(),
    });
    match list {
        Some(list) if !list.is_empty() => list,
        _ => std::slice::from_ref(single),
    }
}

pub(crate) fn area_extent(style: &BoxStyle, axis: Axis) -> usize {
    style.grid_rare().map_or(0, |grid| match axis {
        Axis::Columns => usize::from(grid.area_extent.0),
        Axis::Rows => usize::from(grid.area_extent.1),
    })
}

pub(crate) fn auto_repeat_iterations(style: &BoxStyle, axis: Axis, expanded_len: usize) -> usize {
    let list = match axis {
        Axis::Columns => style.grid_template_columns(),
        Axis::Rows => style.grid_template_rows(),
    };
    match list {
        GridTrackList::AutoRepeat {
            before,
            repeated,
            after,
            ..
        } if !repeated.is_empty() => {
            expanded_len.saturating_sub(before.len() + after.len()) / repeated.len()
        }
        _ => 0,
    }
}

fn expand_line_names(raw: &GridLineNameList, auto_count: usize) -> Vec<Vec<String>> {
    if !raw.auto_repeat {
        return raw.before.clone();
    }
    let mut out = raw.before.clone();
    if out.is_empty() {
        out.push(Vec::new());
    }
    let rlen = raw.repeated.len().saturating_sub(1);
    for _ in 0..auto_count {
        if let Some(first) = raw.repeated.first() {
            if let Some(last) = out.last_mut() {
                last.extend(first.iter().cloned());
            }
        }
        for j in 0..rlen {
            let group = raw.repeated.get(j + 1).cloned().unwrap_or_default();
            out.push(group);
        }
    }
    if let Some(first) = raw.after.first() {
        if let Some(last) = out.last_mut() {
            last.extend(first.iter().cloned());
        }
    }
    for boundary in raw.after.iter().skip(1) {
        out.push(boundary.clone());
    }
    out
}

pub(crate) fn axis_line_names(
    style: &BoxStyle,
    axis: Axis,
    template_len: usize,
    auto_count: usize,
) -> Vec<Vec<String>> {
    let explicit = template_len.max(area_extent(style, axis));
    let mut names = style.grid_rare().map_or_else(
        || vec![Vec::new(); explicit + 1],
        |grid| {
            let raw = match axis {
                Axis::Columns => &grid.col_names,
                Axis::Rows => &grid.row_names,
            };
            expand_line_names(raw, auto_count)
        },
    );
    if names.len() < explicit + 1 {
        names.resize_with(explicit + 1, Vec::new);
    }
    if let Some(grid) = style.grid_rare() {
        for area in &grid.areas {
            let (start, end) = match axis {
                Axis::Columns => (area.col_start, area.col_end),
                Axis::Rows => (area.row_start, area.row_end),
            };
            let start = start.saturating_sub(1) as usize;
            let end = end.saturating_sub(1) as usize;
            if start < names.len() {
                let name = format!("{}-start", area.name);
                if !names[start].contains(&name) {
                    names[start].push(name);
                }
            }
            if end < names.len() {
                let name = format!("{}-end", area.name);
                if !names[end].contains(&name) {
                    names[end].push(name);
                }
            }
        }
    }
    names
}

fn expand_subgrid_names(raw: &GridLineNameList, line_count: usize) -> Vec<Vec<String>> {
    if !raw.subgrid {
        return vec![Vec::new(); line_count];
    }
    let repeated = raw.repeated.len();
    let explicit = raw.before.len() + raw.after.len();
    let count = if raw.auto_repeat && repeated > 0 {
        line_count.saturating_sub(explicit) / repeated
    } else {
        0
    };
    let mut out = raw.before.clone();
    for _ in 0..count {
        for group in &raw.repeated {
            out.push(group.clone());
        }
        if out.len() >= line_count {
            break;
        }
    }
    out.extend(raw.after.iter().cloned());
    out.resize(line_count, Vec::new());
    out.truncate(line_count);
    out
}

fn subgrid_line_names(style: &BoxStyle, axis: Axis, span: usize) -> Vec<Vec<String>> {
    let line_count = span.saturating_add(1);
    let mut names = style.grid_rare().map_or_else(
        || vec![Vec::new(); line_count],
        |grid| {
            let raw = match axis {
                Axis::Columns => &grid.col_names,
                Axis::Rows => &grid.row_names,
            };
            expand_subgrid_names(raw, line_count)
        },
    );
    names.resize(line_count, Vec::new());
    names.truncate(line_count);
    if let Some(grid) = style.grid_rare() {
        for area in &grid.areas {
            let (start, end) = match axis {
                Axis::Columns => (area.col_start, area.col_end),
                Axis::Rows => (area.row_start, area.row_end),
            };
            let start = (start.saturating_sub(1) as usize).min(span);
            let end = (end.saturating_sub(1) as usize).min(span);
            let name = format!("{}-start", area.name);
            if !names[start].contains(&name) {
                names[start].push(name);
            }
            let name = format!("{}-end", area.name);
            if !names[end].contains(&name) {
                names[end].push(name);
            }
        }
    }
    names
}

fn percent_length(basis: f32, pct: f32) -> f32 {
    layout_length(percent_of(basis, pct))
}

fn fixed_track_px(track: &TrackSize, basis: Option<f32>) -> Option<f32> {
    match track {
        TrackSize::Px(px) => Some(*px),
        TrackSize::Percent(pct) => basis.map(|basis| percent_length(basis, *pct).max(0.0)),
        TrackSize::Calc { px, pct } if *pct == 0.0 || basis.is_some() => {
            Some(layout_length(px + basis.unwrap_or(0.0) * pct).max(0.0))
        }
        TrackSize::Math(math) => basis.map(|basis| math.resolve(basis).max(0.0)),
        TrackSize::MinMax(min, _) => fixed_track_px(min, basis),
        _ => None,
    }
}
fn auto_repeat_px(track: &TrackSize, basis: f32) -> Option<f32> {
    match track {
        TrackSize::Px(px) => Some((*px).max(0.0)),
        TrackSize::Percent(pct) => Some(percent_length(basis, *pct).max(0.0)),
        TrackSize::Calc { px, pct } => Some(layout_length(px + basis * pct).max(0.0)),
        TrackSize::Math(math) => Some(math.resolve(basis).max(0.0)),
        TrackSize::MinMax(min, max) => {
            let min_px = auto_repeat_px(min, basis);
            match auto_repeat_px(max, basis) {
                Some(max_px) => Some(max_px.max(min_px.unwrap_or(0.0))),
                None => min_px,
            }
        }
        _ => None,
    }
}

fn auto_repeat_count(
    repeated: &[TrackSize],
    before: &[TrackSize],
    after: &[TrackSize],
    pct_basis: Option<f32>,
    max_size: Option<f32>,
    min_size: Option<f32>,
    gap: f32,
) -> usize {
    if repeated.is_empty() {
        return 1;
    }
    let Some(size) = max_size.or(min_size) else {
        return 1;
    };
    let round_up = max_size.is_none();
    let basis = pct_basis.unwrap_or(size);
    let fixed = |tracks: &[TrackSize]| {
        tracks
            .iter()
            .filter_map(|t| auto_repeat_px(t, basis))
            .sum::<f32>()
    };
    let repeat_sum: f32 = repeated
        .iter()
        .map(|t| auto_repeat_px(t, basis).unwrap_or(0.0))
        .sum();
    // Every repeated track counts as at least one pixel wide.
    let repeat_sum = repeat_sum.max(repeated.len() as f32);
    let fixed_non_repeat = fixed(before) + fixed(after);
    let fixed_count = before.len() + after.len();
    let gap = gap.max(0.0);
    let denominator = repeat_sum + gap * repeated.len() as f32;
    if denominator <= 0.0 {
        return 1;
    }
    let numerator = size - fixed_non_repeat - gap * (fixed_count as f32 - 1.0);
    let raw = (numerator / denominator).max(0.0);
    let count = if round_up {
        raw.ceil() as usize
    } else {
        raw.floor() as usize
    };
    count.clamp(1, (MAX_GRID_LINE / repeated.len().max(1)).max(1))
}
pub(crate) fn track_pct(t: &TrackSize) -> bool {
    match t {
        TrackSize::Percent(v) => *v != 0.0,
        TrackSize::Calc { pct, .. } => *pct != 0.0,
        TrackSize::Math(_) => true,
        TrackSize::MinMax(a, b) => track_pct(a) || track_pct(b),
        _ => false,
    }
}
/// Whether an item takes over tracks of its grid. `subgrid` means nothing on other boxes.
fn is_subgrid_in(style: &BoxStyle, axis: Axis) -> bool {
    let list = match axis {
        Axis::Columns => style.grid_template_columns(),
        Axis::Rows => style.grid_template_rows(),
    };
    matches!(style.display, DisplayMode::Grid | DisplayMode::InlineGrid)
        && matches!(list, GridTrackList::Subgrid)
}

pub(crate) fn expanded_tracks(
    list: &GridTrackList,
    pct_basis: Option<f32>,
    max_basis: Option<f32>,
    min_basis: Option<f32>,
    gap: f32,
) -> Vec<TrackSize> {
    match list {
        GridTrackList::Tracks(v) => v.to_vec(),
        GridTrackList::AutoRepeat {
            before,
            repeated,
            after,
            ..
        } => {
            let count = auto_repeat_count(
                repeated, before, after, pct_basis, max_basis, min_basis, gap,
            );
            let mut out = before.to_vec();
            for _ in 0..count {
                out.extend(repeated.iter().cloned());
            }
            out.extend(after.iter().cloned());
            out
        }
        GridTrackList::Subgrid => Vec::new(),
    }
}
pub(crate) fn track_count(
    list: &GridTrackList,
    parent: Option<&SubgridTracks>,
    basis: Option<f32>,
    max_basis: Option<f32>,
    min_basis: Option<f32>,
    gap: f32,
) -> usize {
    match list {
        GridTrackList::Tracks(v) => v.len(),
        GridTrackList::AutoRepeat { .. } => {
            expanded_tracks(list, basis, max_basis, min_basis, gap).len()
        }
        GridTrackList::Subgrid => parent.map_or(0, |v| v.track_sizes.len()),
    }
}
fn subgrid<'a>(
    list: &GridTrackList,
    parent: Option<&'a SubgridTracks>,
) -> Option<&'a SubgridTracks> {
    matches!(list, GridTrackList::Subgrid)
        .then_some(parent)
        .flatten()
}

fn subgrid_content_tracks(
    parent: &SubgridTracks,
    style: &BoxStyle,
    mode: WritingMode,
    dir: Direction,
    axis: Axis,
    basis: Option<f32>,
) -> SubgridTracks {
    let mut sizes = parent.track_sizes.clone();
    if sizes.is_empty() {
        return SubgridTracks {
            track_sizes: sizes,
            gutter: parent.gutter,
        };
    }
    let p = style.padding().map(|v| v.resolve_or_zero(basis).max(0.0));
    let b = style.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(style.margin, basis, mode, dir);
    let (start, end) = match axis {
        Axis::Columns => (
            pb.inline_start + m.inline_start.unwrap_or(0.0),
            pb.inline_end + m.inline_end.unwrap_or(0.0),
        ),
        Axis::Rows => (
            pb.block_start + m.block_start.unwrap_or(0.0),
            pb.block_end + m.block_end.unwrap_or(0.0),
        ),
    };
    let last = sizes.len() - 1;
    sizes[0] -= start;
    sizes[last] -= end;
    SubgridTracks {
        track_sizes: sizes,
        gutter: parent.gutter,
    }
}

pub(crate) fn offsets(items: &[Item]) -> (usize, usize) {
    let least = |axis: Axis| {
        items
            .iter()
            .filter_map(|i| match axis {
                Axis::Columns => i.col.start,
                Axis::Rows => i.row.start,
            })
            .min()
            .unwrap_or(0)
    };
    (
        usize::try_from(least(Axis::Rows).saturating_neg())
            .unwrap_or(0)
            .min(MAX_GRID_LINE - 1),
        usize::try_from(least(Axis::Columns).saturating_neg())
            .unwrap_or(0)
            .min(MAX_GRID_LINE - 1),
    )
}

pub(crate) fn place(
    items: &mut [Item],
    style: &BoxStyle,
    nr: usize,
    nc: usize,
    ro: usize,
    co: usize,
) -> GridSize {
    let cols = (nc + co).max(1);
    let rows = (nr + ro).max(1);
    let mut occ = Occupancy {
        spans: Vec::new(),
        rows,
        cols,
    };
    for i in items.iter_mut() {
        if let (Some(r), Some(c)) = (i.row.start, i.col.start) {
            i.y = normalize(r, ro, i.row.span);
            i.x = normalize(c, co, i.col.span);
            occ.mark(i.y, i.x, i.row.span, i.col.span);
        }
    }
    let column_flow = style.grid_auto_flow_column();
    let dense = style.grid_auto_flow_dense();
    place_line_locked_items(items, &mut occ, column_flow, dense, (ro, co));
    let base_rows = nr.saturating_add(ro);
    let base_cols = nc.saturating_add(co);
    let minor = minor_extent(items, &occ, column_flow, (base_rows, base_cols), (ro, co));
    // Automatic placement starts at the first implicit track, which may precede the explicit grid.
    let (mut cr, mut cc) = (0, 0);
    let mut dense_last: FxHashMap<DenseKey, (usize, usize)> = FxHashMap::default();
    for i in items.iter_mut() {
        let (fixed_row, fixed_column) = match (i.row.start, i.col.start) {
            (None, None) => (None, None),
            (Some(r), None) if column_flow => (Some(normalize(r, ro, i.row.span)), None),
            (None, Some(c)) if !column_flow => (None, Some(normalize(c, co, i.col.span))),
            _ => continue,
        };
        // A fixed position before the cursor belongs to the next row, or the next column.
        let old_start = match (fixed_row, fixed_column) {
            _ if dense => (0, 0),
            (Some(r), _) => (0, cc + usize::from(r < cr)),
            (_, Some(c)) => (cr + usize::from(c < cc), 0),
            _ => (cr, cc),
        };
        let key = DenseKey {
            fixed_row,
            fixed_column,
            row_span: i.row.span,
            column_span: i.col.span,
        };
        let start = if dense {
            dense_last.get(&key).copied().unwrap_or(old_start)
        } else {
            old_start
        };
        let search = SlotSearch {
            fixed_row,
            fixed_column,
            row_span: i.row.span,
            column_span: i.col.span,
            column_flow,
            start,
            origin: (0, 0),
            minor,
        };
        let (r, c) = match find_slot(&occ, search) {
            Some(slot) => {
                if dense {
                    dense_last.insert(key, slot);
                }
                slot
            }
            None => fallback_slot(SlotSearch {
                start: old_start,
                ..search
            }),
        };
        i.y = r;
        i.x = c;
        occ.mark(r, c, i.row.span, i.col.span);
        if !dense {
            (cr, cc) = advance(r, c, i.row.span, i.col.span, column_flow);
        }
    }
    let extent = |axis: Axis, base: usize| {
        items
            .iter()
            .map(|i| {
                let (start, span) = if axis == Axis::Columns {
                    (i.x, i.col.span)
                } else {
                    (i.y, i.row.span)
                };
                start.saturating_add(span)
            })
            .max()
            .unwrap_or(0)
            .max(base)
    };
    GridSize {
        rows: extent(Axis::Rows, base_rows),
        cols: extent(Axis::Columns, base_cols),
    }
}

/// Place the items that have a line in the flow direction but no position along it.
/// Sparse packing keeps them in order: each one follows the previous item of its line.
fn overflow_slot(
    next: &mut Vec<(isize, usize)>,
    line: isize,
    span: usize,
    blocked: Option<&Vec<(usize, usize)>>,
) -> usize {
    let slot = match next.iter_mut().find(|(value, _)| *value == line) {
        Some((_, slot)) => slot,
        None => {
            next.push((line, 0));
            &mut next.last_mut().expect("pushed").1
        }
    };
    let mut index = *slot;
    if let Some(blocked) = blocked {
        loop {
            let end = index.saturating_add(span);
            let clash = blocked
                .iter()
                .filter(|&&(start, length)| index < start + length && start < end)
                .map(|&(start, length)| start + length)
                .max();
            match clash {
                Some(next) => index = next,
                None => break,
            }
        }
    }
    *slot = index.saturating_add(span);
    index
}

fn place_line_locked_items(
    items: &mut [Item],
    occ: &mut Occupancy,
    column_flow: bool,
    dense: bool,
    (ro, co): (usize, usize),
) {
    let mut fixed_slots: FxHashMap<isize, Vec<(usize, usize)>> = FxHashMap::default();
    for i in items.iter() {
        let (Some(r), Some(c)) = (i.row.start, i.col.start) else {
            continue;
        };
        let Some(line) = i.overflow_line else {
            continue;
        };
        let (start, span) = if column_flow {
            (normalize(r, ro, i.row.span), i.row.span)
        } else {
            (normalize(c, co, i.col.span), i.col.span)
        };
        fixed_slots.entry(line).or_default().push((start, span));
    }
    let mut next_free: FxHashMap<usize, usize> = FxHashMap::default();
    let mut overflow_next: Vec<(isize, usize)> = Vec::new();
    let mut dense_last: FxHashMap<LineKey, (usize, usize)> = FxHashMap::default();
    for i in items.iter_mut() {
        let (fixed_row, fixed_column) = match (i.row.start, i.col.start) {
            (Some(r), None) if !column_flow => (Some(normalize(r, ro, i.row.span)), None),
            (None, Some(c)) if column_flow => (None, Some(normalize(c, co, i.col.span))),
            _ => continue,
        };
        let line = fixed_row.or(fixed_column).unwrap_or(0);
        let (r, c) = if let Some(original) = i.overflow_line {
            let span = if column_flow { i.row.span } else { i.col.span };
            let index = overflow_slot(
                &mut overflow_next,
                original,
                span,
                fixed_slots.get(&original),
            );
            if column_flow {
                (index, line)
            } else {
                (line, index)
            }
        } else {
            let first = if dense {
                0
            } else {
                next_free.get(&line).copied().unwrap_or(0)
            };
            let old_start = if column_flow {
                (first, line)
            } else {
                (line, first)
            };
            let key = LineKey {
                line,
                row_span: i.row.span,
                column_span: i.col.span,
            };
            let start = if dense {
                dense_last.get(&key).copied().unwrap_or(old_start)
            } else {
                old_start
            };
            let search = SlotSearch {
                fixed_row,
                fixed_column,
                row_span: i.row.span,
                column_span: i.col.span,
                column_flow,
                start,
                origin: (0, 0),
                minor: usize::MAX,
            };
            match find_slot(occ, search) {
                Some(slot) => {
                    if dense {
                        dense_last.insert(key, slot);
                    }
                    slot
                }
                None => fallback_slot(SlotSearch {
                    start: old_start,
                    ..search
                }),
            }
        };
        i.y = r;
        i.x = c;
        occ.mark(r, c, i.row.span, i.col.span);
        if i.overflow_line.is_none() {
            let end = if column_flow {
                r + i.row.span
            } else {
                c + i.col.span
            };
            next_free.insert(line, end);
        }
    }
}

/// Number of tracks across the flow, which items without a fixed position wrap at.
fn minor_extent(
    items: &[Item],
    occ: &Occupancy,
    column_flow: bool,
    (base_rows, base_cols): (usize, usize),
    (ro, co): (usize, usize),
) -> usize {
    let (placed, base, origin) = if column_flow {
        (occ.rows, base_rows, ro)
    } else {
        (occ.cols, base_cols, co)
    };
    let needed = items.iter().map(|i| {
        let axis = if column_flow { i.row } else { i.col };
        let start = axis.start.map_or(0, |v| normalize(v, origin, axis.span));
        start.saturating_add(axis.span)
    });
    needed.max().unwrap_or(1).max(placed).max(base).max(1)
}

/// Add `[start, end)` to a sorted, disjoint row of intervals, merging overlaps.
fn insert_span(spans: &mut RowSpans, start: usize, end: usize) {
    let first = spans.partition_point(|&(_, span_end)| span_end < start);
    let mut last = first;
    while last < spans.len() && spans[last].0 <= end {
        last += 1;
    }
    if first == last {
        spans.insert(first, (start, end));
        return;
    }
    spans[first] = (spans[first].0.min(start), spans[last - 1].1.max(end));
    spans.drain(first + 1..last);
}

impl Occupancy {
    fn mark(&mut self, r: usize, c: usize, rs: usize, cs: usize) {
        let (re, ce) = (r.saturating_add(rs), c.saturating_add(cs));
        if r >= re || c >= ce {
            return;
        }
        self.rows = self.rows.max(re);
        self.cols = self.cols.max(ce);
        if self.spans.len() < re {
            self.spans.resize_with(re, RowSpans::new);
        }
        for spans in &mut self.spans[r..re] {
            insert_span(spans, c, ce);
        }
    }

    /// The rows of `[r, r + rs)` with a span in `[c, c + cs)`, and where the last one in each ends.
    fn blocked(
        &self,
        (r, c): (usize, usize),
        (rs, cs): (usize, usize),
    ) -> impl DoubleEndedIterator<Item = (usize, usize)> + '_ {
        let re = r.saturating_add(rs).min(self.spans.len());
        let (r, ce) = (r.min(re), c.saturating_add(cs));
        let rows = self.spans[r..re].iter().enumerate();
        rows.filter_map(move |(row, spans)| {
            let &(_, end) = spans[..spans.partition_point(|&(start, _)| start < ce)].last()?;
            (end > c && ce > c).then_some((r + row, end))
        })
    }
}

/// The first free slot from `start` on. What blocks one slot blocks all up to its own end too, so
/// the search goes on from there.
fn find_slot(occ: &Occupancy, input: SlotSearch) -> Option<(usize, usize)> {
    let SlotSearch {
        fixed_row,
        fixed_column,
        row_span: rs,
        column_span: cs,
        column_flow,
        start,
        origin,
        minor,
    } = input;
    let size = (rs, cs);
    let (lr, lc) = (usize::MAX.saturating_sub(rs), usize::MAX.saturating_sub(cs));
    if let Some(r) = fixed_row {
        let r = r.min(lr);
        let mut c = start.1.min(lc);
        while c <= lc {
            let Some(end) = occ.blocked((r, c), size).map(|(_, end)| end).max() else {
                return Some((r, c));
            };
            c = end;
        }
        return None;
    }
    if let Some(c) = fixed_column {
        let c = c.min(lc);
        let mut r = start.0.min(lr);
        while r <= lr {
            let Some((row, _)) = occ.blocked((r, c), size).next_back() else {
                return Some((r, c));
            };
            r = row + 1;
        }
        return None;
    }
    if column_flow {
        let last = minor.saturating_sub(rs).min(lr).max(origin.0.min(lr));
        let (mut r, mut c) = (start.0.min(last), start.1.min(lc));
        while c <= lc {
            let is_whole = r <= origin.0;
            let mut next = usize::MAX;
            while r <= last {
                let Some((row, end)) = occ.blocked((r, c), size).next_back() else {
                    return Some((r, c));
                };
                next = next.min(end);
                r = row + 1;
            }
            c = if is_whole { next } else { c + 1 };
            r = origin.0.min(last);
        }
        return None;
    }
    let last = minor.saturating_sub(cs).min(lc).max(origin.1.min(lc));
    let (mut r, mut c) = (start.0.min(lr), start.1.min(last));
    while r <= lr {
        let is_whole = c <= origin.1;
        let mut next = usize::MAX;
        while c <= last {
            let Some((row, end)) = occ.blocked((r, c), size).max_by_key(|&(_, end)| end) else {
                return Some((r, c));
            };
            next = next.min(row + 1);
            c = end;
        }
        r = if is_whole { next } else { r + 1 };
        c = origin.1.min(last);
    }
    None
}

/// Where an item goes when no free slot is left. It keeps the line it was given.
fn fallback_slot(input: SlotSearch) -> (usize, usize) {
    let row = input.fixed_row.unwrap_or(input.start.0);
    let column = input.fixed_column.unwrap_or(input.start.1);
    (row, column)
}
fn normalize(v: isize, offset: usize, span: usize) -> usize {
    (v.saturating_add(offset as isize).max(0) as usize)
        .min(MAX_GRID_LINE.saturating_sub(span.min(MAX_GRID_LINE)))
}
fn advance(r: usize, c: usize, rs: usize, cs: usize, col_flow: bool) -> (usize, usize) {
    if col_flow {
        (r.saturating_add(rs), c)
    } else {
        (r, c.saturating_add(cs))
    }
}

#[allow(clippy::too_many_arguments)]
fn auto_def(
    auto: &[TrackSize],
    grid_index: usize,
    offset: usize,
    explicit_defs: usize,
) -> &TrackSize {
    let index = if grid_index < offset {
        grid_index
    } else {
        grid_index.saturating_sub(offset.saturating_add(explicit_defs))
    };
    if auto.is_empty() {
        return &AUTO_TRACK;
    }
    auto.get(index % auto.len()).unwrap_or(&AUTO_TRACK)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn tracks(
    list: &GridTrackList,
    auto: &[TrackSize],
    count: usize,
    offset: usize,
    explicit: usize,
    basis: Option<f32>,
    max_basis: Option<f32>,
    min_basis: Option<f32>,
    inherited: Option<&SubgridTracks>,
    gap: f32,
) -> Vec<Track> {
    if matches!(list, GridTrackList::Subgrid) {
        if let Some(parent) = inherited {
            return parent
                .track_sizes
                .iter()
                .enumerate()
                .map(|(start, v)| Track {
                    start,
                    ..inherited_track(*v)
                })
                .collect();
        }
    }
    let expanded = expanded_tracks(list, basis, max_basis, min_basis, gap);
    let defs = expanded.as_slice();
    (0..count)
        .map(|i| {
            let def = i
                .checked_sub(offset)
                .filter(|n| *n < explicit)
                .and_then(|n| defs.get(n))
                .unwrap_or_else(|| auto_def(auto, i, offset, defs.len()));
            Track::new(def, basis, i)
        })
        .collect()
}

fn def_at<'d>(
    defs: &'d [TrackSize],
    auto: &'d [TrackSize],
    offset: usize,
    i: usize,
) -> &'d TrackSize {
    i.checked_sub(offset)
        .and_then(|n| defs.get(n))
        .unwrap_or_else(|| auto_def(auto, i, offset, defs.len()))
}

pub(crate) fn tracks_from_defs(
    defs: &[TrackSize],
    auto: &[TrackSize],
    count: usize,
    offset: usize,
    basis: Option<f32>,
) -> Vec<Track> {
    (0..count)
        .map(|i| Track::new(def_at(defs, auto, offset, i), basis, i))
        .collect()
}
pub(crate) fn is_flexible(t: &Track) -> bool {
    matches!(t.max, Sizing::Fr(_))
}
impl Track {
    fn new(size: &TrackSize, basis: Option<f32>, start: usize) -> Self {
        let min = min_func(size, basis);
        let max = max_func(size, basis);
        let base = if let Sizing::Fixed(v) = min { v } else { 0.0 };
        let limit = match max {
            Sizing::Fixed(v) => v.max(base),
            _ => base,
        };
        let fr = if let Sizing::Fr(v) = max {
            v.max(0.0)
        } else {
            0.0
        };
        Self {
            base,
            limit,
            open_limit: matches!(
                max,
                Sizing::Auto | Sizing::MinContent | Sizing::MaxContent | Sizing::FitContent(_)
            ),
            min,
            max,
            fr,
            stretch: matches!(max, Sizing::Auto),
            start,
            count: 1,
        }
    }

    /// The total of a value that each of the equal tracks has.
    fn times(&self, value: f32) -> f32 {
        value * self.count as f32
    }
}

fn track_total(tracks: &[Track]) -> usize {
    tracks.iter().map(|t| t.count).sum()
}

fn base_total(tracks: &[Track]) -> f32 {
    tracks.iter().map(|t| t.times(t.base)).sum()
}

/// The entries that hold the grid tracks from `start` to `end`. An item edge always
/// starts an entry.
pub(crate) fn covered(tracks: &[Track], start: usize, end: usize) -> Range<usize> {
    let entry = |line: usize| match tracks.get(line) {
        Some(track) if track.start == line => line,
        _ => tracks.partition_point(|track| track.start < line),
    };
    let first = entry(start);
    first..entry(end).max(first)
}
fn fixed(value: f32) -> Track {
    let v = finite(value);
    Track {
        base: v,
        limit: v,
        open_limit: false,
        min: Sizing::Fixed(v),
        max: Sizing::Fixed(v),
        fr: 0.0,
        stretch: false,
        start: 0,
        count: 1,
    }
}
/// A subgrid's edge insets may exceed its edge track. The negative remainder keeps the tracks
/// after it at the parent's positions.
fn inherited_track(value: f32) -> Track {
    let size = if value.is_finite() { value } else { 0.0 };
    Track {
        base: size,
        limit: size,
        min: Sizing::Fixed(size),
        max: Sizing::Fixed(size),
        ..fixed(0.0)
    }
}
/// The column of an item in a subgrid that only takes over the rows of its grid.
#[derive(Clone)]
pub(crate) struct OwnColumn {
    track: TrackSize,
    /// The smallest and the largest width of the item.
    content: (f32, f32),
}

impl OwnColumn {
    fn width(&self, available: f32) -> f32 {
        let (least, most) = self.content;
        let basis = Some(available);
        let base = match min_func(&self.track, basis) {
            Sizing::Fixed(size) => size.max(0.0),
            Sizing::MaxContent => most.max(least),
            _ => least,
        };
        match max_func(&self.track, basis) {
            Sizing::Fixed(size) => size.max(0.0),
            Sizing::MaxContent => most.max(base),
            Sizing::MinContent => base.max(least),
            Sizing::Fr(_) => available.max(base),
            _ => most.min(available).max(base),
        }
    }
}

fn min_func(s: &TrackSize, b: Option<f32>) -> Sizing {
    match s {
        TrackSize::Px(v) => Sizing::Fixed(finite(*v)),
        TrackSize::Percent(v) => b.map_or(Sizing::Auto, |basis| {
            Sizing::Fixed(finite(percent_length(basis, *v)))
        }),
        TrackSize::Calc { px, pct } => {
            if *pct != 0.0 && b.is_none() {
                Sizing::Auto
            } else {
                Sizing::Fixed(finite(layout_length(px + b.unwrap_or(0.0) * pct)))
            }
        }
        TrackSize::Math(math) => b.map_or(Sizing::Auto, |basis| {
            Sizing::Fixed(finite(math.resolve(basis)))
        }),
        TrackSize::Fr(_) | TrackSize::Auto | TrackSize::FitContent(_) => Sizing::Auto,
        TrackSize::MinContent => Sizing::MinContent,
        TrackSize::MaxContent => Sizing::MaxContent,
        TrackSize::MinMax(a, _) => min_func(a, b),
    }
}
fn max_func(s: &TrackSize, b: Option<f32>) -> Sizing {
    match s {
        TrackSize::Px(v) => Sizing::Fixed(finite(*v)),
        TrackSize::Percent(v) => b.map_or(Sizing::Auto, |basis| {
            Sizing::Fixed(finite(percent_length(basis, *v)))
        }),
        TrackSize::Calc { px, pct } => {
            if *pct != 0.0 && b.is_none() {
                Sizing::Auto
            } else {
                Sizing::Fixed(finite(layout_length(px + b.unwrap_or(0.0) * pct)))
            }
        }
        TrackSize::Math(math) => b.map_or(Sizing::Auto, |basis| {
            Sizing::Fixed(finite(math.resolve(basis)))
        }),
        TrackSize::Fr(v) => Sizing::Fr(finite(*v)),
        TrackSize::Auto => Sizing::Auto,
        TrackSize::MinContent => Sizing::MinContent,
        TrackSize::MaxContent => Sizing::MaxContent,
        TrackSize::MinMax(_, a) => max_func(a, b),
        TrackSize::FitContent(v) => Sizing::FitContent(finite(v.resolve_or_zero(b))),
    }
}

fn skipped_axis(i: &Item, axis: Axis) -> bool {
    match axis {
        Axis::Columns => i.skip_cols,
        Axis::Rows => i.skip_rows,
    }
}
pub(crate) fn size_tracks(
    mut tracks: Vec<Track>,
    items: ItemSet<'_>,
    axis: Axis,
    gap: f32,
    available: Option<f32>,
    intrinsic_max: bool,
    align: AlignValue,
) -> Vec<f32> {
    for i in items
        .items
        .iter()
        .chain(items.extra.iter())
        .filter(|i| span_of(i, axis) == 1 && !skipped_axis(i, axis))
    {
        let start = start_of(i, axis);
        let entry = covered(&tracks, start, start + 1).start;
        if let Some(t) = tracks.get_mut(entry) {
            update_single(t, i, axis, intrinsic_max, available.is_some());
        }
    }
    let total = track_total(&tracks);
    let next_span = |last: usize| {
        items
            .items
            .iter()
            .chain(items.extra.iter())
            .filter(|i| !skipped_axis(i, axis))
            .map(|i| span_of(i, axis))
            .filter(|&span| span > last && span <= total)
            .min()
    };
    let mut last_span = 1;
    while let Some(span) = next_span(last_span) {
        last_span = span;
        let mut spans: Vec<(Range<usize>, f32, f32, bool)> = Vec::new();
        for i in items
            .items
            .iter()
            .chain(items.extra.iter())
            .filter(|i| span_of(i, axis) == span && !skipped_axis(i, axis))
        {
            let start = start_of(i, axis);
            let end = start.saturating_add(span).min(total);
            if start >= end {
                continue;
            }
            let range = covered(&tracks, start, end);
            let own = &tracks[range.clone()];
            let (mut min, max) = contribution_of(i, axis);
            let gaps = gap * (end - start - 1) as f32;
            let has_flex = own.iter().any(is_flexible);
            let fixed_max = own.iter().all(|t| matches!(t.max, Sizing::Fixed(_)));
            if let (Some(edges), true) = (automatic_minimum(i, axis), fixed_max) {
                let maxima = own
                    .iter()
                    .map(|t| match t.max {
                        Sizing::Fixed(v) => t.times(v),
                        _ => 0.0,
                    })
                    .sum::<f32>();
                min = min.min(maxima + gaps).max(edges);
            }
            let zero = automatic_minimum(i, axis);
            let floor = item_floor(i, axis, own);
            let min_contrib = match floor {
                Some(floor) if available.is_some() => floor.min(min),
                _ if has_flex && available.is_some() => zero.unwrap_or(min),
                _ => min,
            };
            spans.push((
                range,
                (min_contrib - gaps).max(0.0),
                (max - gaps).max(0.0),
                has_flex,
            ));
        }
        // The four steps of the spec, each across every item of the span.
        let of_kind = |flex: bool| spans.iter().filter(move |item| item.3 == flex);
        let minimums = |flex| of_kind(flex).map(|item| (item.0.clone(), item.1));
        let maximums = |flex| of_kind(flex).map(|item| (item.0.clone(), item.2));
        grow_together(&mut tracks, minimums(true), grow_flex_base);
        grow_together(&mut tracks, minimums(false), |own, required| {
            grow_base(own, required, |t| !matches!(t.min, Sizing::Fixed(_)))
        });
        if intrinsic_max {
            grow_together(&mut tracks, maximums(true), grow_flex_limit);
        }
        grow_together(&mut tracks, maximums(false), |own, required| {
            grow_base(own, required, |t| matches!(t.min, Sizing::MaxContent))
        });
        grow_together(&mut tracks, minimums(false), |own, required| {
            grow_limit(own, required, intrinsic_max, |t| {
                matches!(
                    t.max,
                    Sizing::MinContent | Sizing::MaxContent | Sizing::Auto | Sizing::FitContent(_)
                )
            })
        });
        grow_together(&mut tracks, maximums(false), |own, required| {
            grow_limit(own, required, intrinsic_max, |t| {
                matches!(
                    t.max,
                    Sizing::MaxContent | Sizing::Auto | Sizing::FitContent(_)
                )
            })
        });
    }
    for t in &mut tracks {
        if let Sizing::Fixed(max) = t.max {
            if let Sizing::Fixed(min) = t.min {
                t.base = t.base.min(max.max(min));
            }
        }
        t.limit = t.limit.max(t.base);
    }
    let Some(available) = available else {
        if intrinsic_max {
            let fraction = tracks
                .iter()
                .filter(|t| is_flexible(t) && t.limit.is_finite())
                .map(|t| t.limit / t.fr.max(1.0))
                .fold(0.0_f32, f32::max);
            for t in &mut tracks {
                if is_flexible(t) {
                    t.base = t.base.max(fraction * t.fr);
                } else {
                    t.base = t.base.max(t.limit);
                }
            }
        }
        return base_sizes(&tracks, total);
    };
    maximize(&mut tracks, gap, available);
    expand_fr(&mut tracks, gap, available);
    if matches!(align, AlignValue::Normal | AlignValue::Stretch) {
        stretch(&mut tracks, gap, available);
    }
    base_sizes(&tracks, total)
}

fn base_sizes(tracks: &[Track], total: usize) -> Vec<f32> {
    let mut sizes = Vec::with_capacity(total);
    for track in tracks {
        sizes.resize(sizes.len() + track.count, track.base);
    }
    sizes
}
/// The item's least size over tracks that all take an automatic minimum.
fn item_floor(item: &Item, axis: Axis, tracks: &[Track]) -> Option<f32> {
    let automatic = tracks
        .iter()
        .all(|t| matches!(t.min, Sizing::Auto | Sizing::Fixed(_)));
    let floor = match axis {
        Axis::Columns => item.contribution.floor_i,
        Axis::Rows => item.contribution.floor_b,
    };
    floor.filter(|_| automatic)
}
fn automatic_minimum(item: &Item, axis: Axis) -> Option<f32> {
    match axis {
        Axis::Columns => item.contribution.zero_min_i,
        Axis::Rows => item.contribution.zero_min_b,
    }
}
fn update_single(t: &mut Track, item: &Item, axis: Axis, intrinsic_max: bool, definite: bool) {
    let (mut min, max) = contribution_of(item, axis);
    if let (true, Some(floor)) = (definite, item_floor(item, axis, std::slice::from_ref(t))) {
        let group = if axis == Axis::Columns {
            item.contribution.baseline_i
        } else {
            0.0
        };
        min = min.min(floor.max(group));
    }
    // A fixed maximum limits an automatic minimum, but not below the item's own edges.
    if let (Some(edges), Sizing::Auto, Sizing::Fixed(limit)) =
        (automatic_minimum(item, axis), &t.min, &t.max)
    {
        min = min.min(limit.max(0.0)).max(edges);
    }
    update(t, (min, max), intrinsic_max);
}
fn update(t: &mut Track, (min, max): (f32, f32), intrinsic: bool) {
    let base = match t.min {
        Sizing::Fixed(_) => t.base,
        Sizing::MaxContent => max,
        _ => min,
    };
    t.base = t.base.max(base);
    let limit = match t.max {
        Sizing::Fixed(v) => v,
        Sizing::Auto | Sizing::MaxContent => max,
        Sizing::MinContent => min,
        Sizing::FitContent(v) => max.min(v),
        Sizing::Fr(_) if intrinsic => max,
        Sizing::Fr(_) => f32::INFINITY,
    };
    if matches!(t.max, Sizing::Fr(_)) && !intrinsic {
        t.limit = f32::INFINITY;
    } else if t.open_limit {
        t.limit = limit.max(t.base);
        t.open_limit = false;
    } else {
        t.limit = t.limit.max(limit).max(t.base);
    }
}
fn base_room(t: &Track) -> f32 {
    if t.open_limit || matches!(t.max, Sizing::Fr(_)) {
        f32::INFINITY
    } else {
        (t.limit - t.base).max(0.0)
    }
}
/// Room past the growth limit once every track is full. A fixed maximum caps the contribution
/// of an automatic minimum only.
fn unfreeze_room(t: &Track) -> f32 {
    match (&t.min, &t.max) {
        (Sizing::Auto, Sizing::Fixed(v)) => (v - t.base).max(0.0),
        _ => f32::INFINITY,
    }
}
/// Fills tracks toward required by water-filling extra over eligible tracks.
/// Each share is weighted per grid track and capped by room; with redistribute the leftover
/// from capped tracks is spread over the rest. fallback gives room once none is left.
#[allow(clippy::too_many_arguments)]
fn waterfill(
    ts: &mut [Track],
    mut extra: f32,
    passes: usize,
    min_room: f32,
    eligible: impl Fn(&Track) -> bool,
    weight: impl Fn(&Track) -> f32,
    room_of: impl Fn(&Track) -> f32,
    fallback_of: impl Fn(&Track) -> f32,
    mut apply: impl FnMut(&mut Track, f32),
) -> f32 {
    for _ in 0..passes {
        if extra <= EPSILON {
            return extra;
        }
        let mut total: f32 = ts
            .iter()
            .filter(|t| eligible(t) && room_of(t) > min_room)
            .map(|t| t.times(weight(t)))
            .sum();
        let mut use_fallback = false;
        if total <= 0.0 {
            use_fallback = true;
            total = ts
                .iter()
                .filter(|t| eligible(t) && fallback_of(t) > min_room)
                .map(|t| t.times(weight(t)))
                .sum();
        }
        if total <= 0.0 {
            return extra;
        }
        let share = extra / total;
        let mut distributed = 0.0;
        for t in ts.iter_mut() {
            if !eligible(t) {
                continue;
            }
            let room = if use_fallback {
                fallback_of(t)
            } else {
                room_of(t)
            };
            if room <= min_room {
                continue;
            }
            let amount = (share * weight(t)).min(room);
            if amount <= 0.0 {
                continue;
            }
            apply(t, amount);
            distributed += t.times(amount);
        }
        if distributed <= EPSILON && passes > 1 {
            return extra;
        }
        extra -= distributed;
    }
    extra
}
/// Grow the tracks of every item from the same starting sizes and keep the largest result of each
/// track, so that the order of the items does not matter.
/// <https://drafts.csswg.org/css-grid-2/#planned-increase>
fn grow_together(
    tracks: &mut [Track],
    items: impl Iterator<Item = (Range<usize>, f32)>,
    grow: impl Fn(&mut [Track], f32),
) {
    let mut items = items.peekable();
    let Some((range, required)) = items.next() else {
        return;
    };
    if items.peek().is_none() {
        grow(&mut tracks[range], required);
        return;
    }
    let before = tracks.to_vec();
    let mut own = Vec::new();
    for (range, required) in std::iter::once((range, required)).chain(items) {
        own.clear();
        own.extend_from_slice(&before[range.clone()]);
        grow(&mut own, required);
        for (track, grown) in tracks[range].iter_mut().zip(&own) {
            track.base = track.base.max(grown.base);
            if track.open_limit && !grown.open_limit {
                track.limit = grown.limit;
                track.open_limit = false;
            } else if track.open_limit == grown.open_limit {
                track.limit = track.limit.max(grown.limit);
            }
        }
    }
}
fn grow_base(ts: &mut [Track], required: f32, eligible: impl Fn(&Track) -> bool) {
    let extra = required - base_total(ts);
    if extra <= EPSILON {
        return;
    }
    let passes = ts.len();
    waterfill(
        ts,
        extra,
        passes,
        EPSILON,
        &eligible,
        |_| 1.0,
        base_room,
        unfreeze_room,
        |t, amount| {
            t.base += amount;
            t.limit = t.limit.max(t.base);
        },
    );
}
fn grow_limit(ts: &mut [Track], required: f32, intrinsic: bool, eligible: impl Fn(&Track) -> bool) {
    let used = ts
        .iter()
        .map(|t| t.times(if t.open_limit { t.base } else { t.limit }))
        .sum::<f32>();
    let extra = required - used;
    if extra <= EPSILON {
        return;
    }
    let cap = |t: &Track| growth_cap(t, intrinsic);
    let extra = waterfill(
        ts,
        extra,
        1,
        0.0,
        |t| eligible(t) && t.open_limit,
        |_| 1.0,
        |t| (cap(t) - t.base).max(0.0),
        |_| 0.0,
        |t, amount| {
            t.limit = t.base + amount;
            t.open_limit = false;
        },
    )
    .max(0.0);
    let passes = ts.len();
    waterfill(
        ts,
        extra,
        passes,
        0.0,
        &eligible,
        |_| 1.0,
        |t| (cap(t) - t.limit).max(0.0),
        |_| 0.0,
        |t, amount| t.limit += amount,
    );
}
fn grow_flex_base(ts: &mut [Track], required: f32) {
    let extra = required - base_total(ts);
    if extra <= EPSILON {
        return;
    }
    let eligible = |t: &Track| matches!(t.max, Sizing::Fr(_)) && !matches!(t.min, Sizing::Fixed(_));
    let factors: f32 = ts
        .iter()
        .filter(|t| eligible(t))
        .map(|t| t.times(t.fr))
        .sum();
    let weight = |t: &Track| if factors > 0.0 { t.fr } else { 1.0 };
    waterfill(
        ts,
        extra,
        1,
        0.0,
        &eligible,
        weight,
        |_| f32::INFINITY,
        |_| 0.0,
        |t, amount| {
            t.base += amount;
            if !t.open_limit {
                t.limit = t.limit.max(t.base);
            }
        },
    );
}
fn grow_flex_limit(ts: &mut [Track], required: f32) {
    let used = ts
        .iter()
        .map(|t| {
            t.times(if matches!(t.max, Sizing::Fr(_)) && !t.open_limit {
                t.limit
            } else {
                t.base
            })
        })
        .sum::<f32>();
    let extra = required - used;
    if extra <= EPSILON {
        return;
    }
    let eligible = |t: &Track| matches!(t.max, Sizing::Fr(_)) && growth_cap(t, true) > t.limit;
    let factors: f32 = ts
        .iter()
        .filter(|t| eligible(t))
        .map(|t| t.times(t.fr))
        .sum();
    let weight = |t: &Track| if factors > 0.0 { t.fr } else { 1.0 };
    waterfill(
        ts,
        extra,
        1,
        0.0,
        &eligible,
        weight,
        |t| (growth_cap(t, true) - t.limit).max(0.0),
        |_| 0.0,
        |t, amount| t.limit += amount,
    );
}

fn growth_cap(t: &Track, intrinsic: bool) -> f32 {
    match t.max {
        Sizing::Auto | Sizing::MinContent | Sizing::MaxContent => f32::INFINITY,
        Sizing::FitContent(v) => v,
        Sizing::Fixed(v) => v,
        Sizing::Fr(_) if intrinsic => f32::INFINITY,
        Sizing::Fr(_) => t.limit,
    }
}
fn maximize(ts: &mut [Track], gap: f32, avail: f32) {
    let mut extra = avail - base_total(ts) - gap * track_total(ts).saturating_sub(1) as f32;
    for _ in 0..ts.len() {
        if extra <= EPSILON {
            return;
        }
        let n: usize = ts
            .iter()
            .filter(|t| !is_flexible(t) && t.limit > t.base)
            .map(|t| t.count)
            .sum();
        if n == 0 {
            return;
        }
        let share = extra / n as f32;
        let mut used = 0.0;
        for t in ts
            .iter_mut()
            .filter(|t| !is_flexible(t) && t.limit > t.base)
        {
            let d = share.min(t.limit - t.base);
            t.base += d;
            used += t.times(d);
        }
        if used <= EPSILON {
            return;
        }
        extra -= used;
    }
}
fn expand_fr(ts: &mut [Track], gap: f32, avail: f32) {
    let gaps = gap * track_total(ts).saturating_sub(1) as f32;
    let mut frozen = vec![false; ts.len()];
    for _ in 0..ts.len() {
        let factors = ts
            .iter()
            .enumerate()
            .filter(|(i, t)| !frozen[*i] && is_flexible(t) && t.fr > 0.0)
            .map(|(_, t)| t.times(t.fr))
            .sum::<f32>();
        if factors <= 0.0 {
            return;
        }
        let fixed = ts
            .iter()
            .enumerate()
            .filter(|(i, t)| frozen[*i] || !is_flexible(t) || t.fr <= 0.0)
            .map(|(_, t)| t.times(t.base))
            .sum::<f32>();
        let unit = (avail - gaps - fixed).max(0.0) / factors.max(1.0);
        let mut changed = false;
        for (i, t) in ts.iter_mut().enumerate() {
            if frozen[i] || !is_flexible(t) || t.fr <= 0.0 {
                continue;
            }
            let target = unit * t.fr;
            if t.base > target {
                t.base = t.base.max(target);
                frozen[i] = true;
                changed = true;
            }
        }
        if !changed {
            for (i, t) in ts.iter_mut().enumerate() {
                if !frozen[i] && is_flexible(t) && t.fr > 0.0 {
                    t.base = (unit * t.fr).max(t.base);
                }
            }
            return;
        }
    }
}
fn stretch(ts: &mut [Track], gap: f32, avail: f32) {
    let used = base_total(ts) + gap * track_total(ts).saturating_sub(1) as f32;
    let n: usize = ts.iter().filter(|t| t.stretch).map(|t| t.count).sum();
    if n > 0 && avail > used {
        let share = (avail - used) / n as f32;
        for t in ts.iter_mut().filter(|t| t.stretch) {
            t.base += share;
        }
    }
}
pub(crate) fn rows_are_fixed(item: &Item, tracks: &[Track]) -> bool {
    let start = item.y;
    let rows = covered(tracks, start, start.saturating_add(item.row.span));
    !rows.is_empty()
        && tracks[rows]
            .iter()
            .all(|t| matches!(t.min, Sizing::Fixed(_)) && matches!(t.max, Sizing::Fixed(_)))
}
fn span_of(i: &Item, a: Axis) -> usize {
    if a == Axis::Columns {
        i.col.span
    } else {
        i.row.span
    }
}
fn start_of(i: &Item, a: Axis) -> usize {
    if a == Axis::Columns {
        i.x
    } else {
        i.y
    }
}
fn contribution_of(i: &Item, a: Axis) -> (f32, f32) {
    if a == Axis::Columns {
        let group = i.contribution.baseline_i;
        (
            i.contribution.min_i.max(group),
            i.contribution.max_i.max(group),
        )
    } else {
        (i.contribution.min_b, i.contribution.max_b)
    }
}

fn trial_space(
    ctx: &LayoutCtx<'_>,
    item: &Item,
    style: &BoxStyle,
    space: &ConstraintSpace,
    container: &BoxStyle,
    ai: f32,
    sub_c: Option<SubgridTracks>,
) -> ConstraintSpace {
    let (mode, dir) = (container.writing_mode, container.direction);
    let justify_items = container.justify_items();
    let basis = Some(ai);
    let p = style.padding().map(|v| v.resolve_or_zero(basis).max(0.0));
    let b = style.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(style.margin, basis, mode, dir);
    let ii = pb.inline_start + pb.inline_end;
    let im = [m.inline_start.unwrap_or(0.0), m.inline_end.unwrap_or(0.0)];
    let ic = auto_count(m.inline_start, m.inline_end);
    let ja = effective(
        style.justify_self(),
        justify_items,
        alignment_replaced(ctx, item.id),
    );
    let inline_value = axis_value(style, mode, Axis::Columns);
    let auto_i = inline_value.is_auto_sizing();
    let avail = (ai - ii - im[0] - im[1]).max(0.0);
    let iw = inline_value
        .resolve(basis)
        .filter(|v| v.is_finite())
        .map(|v| content_size(style, v.max(0.0), ii))
        .or_else(|| inline_value.stretch_size(avail, basis));
    let wi = iw.unwrap_or_else(|| {
        if ja == AlignValue::Stretch && ic == 0 && auto_i {
            inline_value.calc_size_auto(avail, ii, style.box_sizing, basis)
        } else {
            fit_content_inline(item, ii, im, avail)
        }
    });
    let wi = if style.aspect_ratio().is_some() && !alignment_replaced(ctx, item.id) {
        let stretches = ja == AlignValue::Stretch && ic == 0 && auto_i;
        let axis = RowlessInline {
            area: ai,
            available: avail,
            margins: im,
            size: iw,
            stretch: stretches.then(|| stretches_explicitly(style.justify_self(), justify_items)),
        };
        rowless_inline_size(item, style, mode, pb, axis)
    } else {
        let limit = |value: LengthPctAuto, auto_content: f32| {
            value
                .resolve(basis)
                .filter(|v| v.is_finite())
                .map(|v| content_size(style, v.max(0.0), ii))
                .or_else(|| {
                    value
                        .is_auto_basis_calc()
                        .then(|| value.calc_size_auto(auto_content, ii, style.box_sizing, basis))
                })
        };
        let most =
            limit(axis_max(style, mode, Axis::Columns), f32::INFINITY).unwrap_or(f32::INFINITY);
        wi.min(most)
            .max(limit(axis_min(style, mode, Axis::Columns), 0.0).unwrap_or(0.0))
    };
    let mut cs = space.clone();
    cs.writing_mode = style.writing_mode;
    cs.direction = style.direction;
    cs.set_annotation_space(0.0);
    cs.set_trim_start(false);
    cs.set_trim_end(false);
    cs.available = LogicalSize {
        inline: wi,
        block: 0.0,
    };
    cs.pct_inline = Some(ai);
    cs.fixed_inline = Some(wi);
    cs.used_inline = Some(wi);
    leave_height_open(&mut cs);
    cs.is_new_bfc = true;
    cs.set_fragmentainer_offset(0.0);
    cs.bfc_inline_offset = 0.0;
    cs.orthogonal = false;
    cs.set_subgrid_cols(sub_c);
    cs.ignore_preferred_inline = false;
    cs.set_subgrid_rows(None);
    cs.set_subgrid_gaps(None);
    cs
}

fn leave_height_open(space: &mut ConstraintSpace) {
    space.available.block = 0.0;
    space.pct_block = None;
    space.fixed_block = None;
    space.used_block = None;
    space.definite_block = false;
}

fn has_percentage_edges(s: &BoxStyle) -> bool {
    s.margin.iter().any(|v| v.has_percentage())
        || s.padding().iter().any(|v| match v {
            LengthPct::Percent(_)
            | LengthPct::Calc { .. }
            | LengthPct::MinConstPct { .. }
            | LengthPct::MaxConstPct { .. }
            | LengthPct::CalcExpr(_) => true,
            LengthPct::Px(_) => false,
        })
}

fn has_sticky_box(boxes: &crate::box_tree::BoxTree, id: BoxId) -> bool {
    let mut stack = vec![id];
    while let Some(current) = stack.pop() {
        let Some(node) = boxes.get(current) else {
            continue;
        };
        if boxes.style_by_id(node.style_id).position == PositionKind::Sticky {
            return true;
        }
        stack.extend(boxes.children(current));
    }
    false
}

fn has_pct_rows(style: &BoxStyle) -> bool {
    match style.grid_template_rows() {
        GridTrackList::Tracks(v) => v.iter().any(track_pct),
        GridTrackList::AutoRepeat {
            before,
            repeated,
            after,
            ..
        } => before.iter().chain(repeated).chain(after).any(track_pct),
        GridTrackList::Subgrid => false,
    }
}

/// Row heights measured so far, and a prefix sum for where a row starts. Unknown rows above use
/// the average of the known ones, or the track base when nothing is known. The prefix grows as
/// rows are asked in order and is cut back when a height changes or the order jumps back.
struct RowGuess {
    heights: Vec<f32>,
    known: Vec<bool>,
    known_sum: f32,
    known_count: usize,
    prefix: Vec<f32>,
}

impl RowGuess {
    fn new(rows: &[Track]) -> Self {
        Self {
            heights: rows.iter().map(|track| track.base).collect(),
            known: vec![false; rows.len()],
            known_sum: 0.0,
            known_count: 0,
            prefix: vec![0.0],
        }
    }

    fn note(&mut self, row: usize, span: usize, max_b: f32) {
        if span != 1 || row >= self.heights.len() {
            return;
        }
        let new = self.heights[row].max(max_b);
        if !self.known[row] {
            self.known[row] = true;
            self.known_count += 1;
            self.known_sum += new;
        } else if new != self.heights[row] {
            self.known_sum += new - self.heights[row];
        }
        self.heights[row] = new;
        if self.prefix.len() > row + 1 {
            self.prefix.truncate(row + 1);
        }
    }

    fn above(&mut self, row: usize, rows: &[Track], gap: f32) -> f32 {
        let average = if self.known_count > 0 {
            self.known_sum / self.known_count as f32
        } else {
            0.0
        };
        while self.prefix.len() <= row {
            let i = self.prefix.len() - 1;
            let height = if self.known.get(i).copied().unwrap_or(false) {
                self.heights.get(i).copied().unwrap_or(0.0)
            } else if self.known_count > 0 {
                average
            } else {
                rows.get(i).map_or(0.0, |track| track.base)
            };
            let next = self.prefix[i] + height + gap;
            self.prefix.push(next);
        }
        self.prefix[row]
    }
}

fn measure_auto_row_heights(
    ctx: &mut LayoutCtx<'_>,
    items: &mut [Item],
    style: &BoxStyle,
    space: &ConstraintSpace,
    columns: AutoRowCols<'_>,
    rows: &[Track],
    keep_trials: bool,
) {
    let AutoRowCols {
        cols,
        gap_c,
        col_names,
        gap_r,
        origin_b,
    } = columns;
    let boxes = ctx.boxes;
    let (mode, dir) = (style.writing_mode, style.direction);
    // The explicit height of the tallest item in each row, for stretched items that cannot stay.
    let mut row_explicit: Vec<f32> = vec![0.0; rows.len()];
    for item in items.iter() {
        if item.row.span != 1 || item.skip_rows {
            continue;
        }
        let Some(node) = boxes.get(item.id) else {
            continue;
        };
        let s = boxes.style_by_id(node.style_id);
        if s.writing_mode.is_vertical() != mode.is_vertical() {
            continue;
        }
        let Some(value) =
            resolve_non_pct(axis_value(s, mode, Axis::Rows)).filter(|v| v.is_finite())
        else {
            continue;
        };
        let ai = (span_size(cols, item.x, item.col.span, gap_c) - item.inset_i).max(0.0);
        let p = s.padding().map(|v| v.resolve_or_zero(Some(ai)).max(0.0));
        let b = s.border.map(|v| v.max(0.0));
        let pb = logical(add(p, b), mode, dir);
        let inset_b = pb.block_start + pb.block_end;
        let m = logical_margins(s.margin, Some(ai), mode, dir);
        let mb = m.block_start.unwrap_or(0.0) + m.block_end.unwrap_or(0.0);
        let outer = content_size(s, value.max(0.0), inset_b) + inset_b + mb + item.extra_b;
        if let Some(height) = row_explicit.get_mut(item.y) {
            *height = height.max(outer);
        }
    }
    let mut baseline_entries: Vec<(usize, WritingMode, bool, f32, f32, usize)> = Vec::new();
    // Only fragmentation and print pin text lines by place. Everywhere else the trial order is
    // free, so the largest item is tried first and sits at the bottom of the stack.
    let placed = space.fragmentainer_block_size.is_some() || space.keep_inline_extent.is_some();
    let mut order: Vec<usize> = (0..items.len()).collect();
    if placed {
        sort_keyed(&mut order, &mut |&idx| (items[idx].y, idx));
    } else {
        stable_by(&mut order, &mut |&a, &b| {
            ctx.boxes_inside(items[b].id)
                .cmp(&ctx.boxes_inside(items[a].id))
                .then(items[a].y.cmp(&items[b].y))
                .then(a.cmp(&b))
        });
    }
    let mut guess = RowGuess::new(rows);
    for idx in order {
        let row = items[idx].y;
        guess.note(row, items[idx].row.span, items[idx].contribution.max_b);
        let above = guess.above(row, rows, gap_r);
        let item = &mut items[idx];
        let Some(node) = boxes.get(item.id) else {
            continue;
        };
        if item.skip_rows {
            continue;
        }
        let replaced = node.kind == BoxKind::Replaced;
        let s = boxes.style_by_id(node.style_id);
        if s.writing_mode.is_vertical() != mode.is_vertical() {
            continue;
        }
        let align_b = effective(s.align_self(), style.align_items(), false);
        // A percentage size in an auto row depends on the row, so it cannot shape its baseline.
        let is_cyclic =
            axis_value(s, mode, Axis::Rows).has_percentage() && !rows_are_fixed(item, rows);
        let aligned =
            !is_cyclic && matches!(align_b, AlignValue::Baseline | AlignValue::LastBaseline);
        let explicit_block = resolve_non_pct(axis_value(s, mode, Axis::Rows))
            .filter(|v| v.is_finite())
            .is_some();
        // A percentage edge resolves against the column width, so the row still needs it.
        let pct_edges = has_percentage_edges(s);
        if explicit_block && !aligned && !pct_edges && !has_block_limits(s) {
            continue;
        }
        let ratio = crate::fc::replaced_oof::effective_ratio(s, boxes.meta_of(item.id, node))
            .filter(|v| v.is_finite() && *v > 0.0);
        let ratio = ratio.filter(|_| !replaced);
        let ai = (span_size(cols, item.x, item.col.span, gap_c) - item.inset_i).max(0.0);
        let ai = item.own_col.as_ref().map_or(ai, |column| column.width(ai));
        let limited = ctx
            .has_keyword_limits(item.id, s)
            .then(|| ctx.with_inline_limits(item.id, s, &area_space(space, mode, dir, (ai, 0.0))));
        let s = limited.as_deref().unwrap_or(s);
        let m = logical_margins(s.margin, Some(ai), mode, dir);
        let auto_inline = axis_value(s, mode, Axis::Columns).is_auto_sizing();
        let stretched_fixed = rows_are_fixed(item, rows)
            && effective(s.align_self(), style.align_items(), false) == AlignValue::Stretch
            && auto_count(m.block_start, m.block_end) == 0
            && auto_inline
            && axis_value(s, mode, Axis::Rows).is_auto_sizing();
        if stretched_fixed && ratio.is_none() {
            continue;
        }
        let sub_col = is_subgrid_in(s, Axis::Columns);
        let auto_block = axis_value(s, mode, Axis::Rows).is_auto_sizing();
        let stretched_not_blank = matches!(align_b, AlignValue::Stretch)
            && auto_block
            && auto_count(m.block_start, m.block_end) == 0
            && row_explicit.get(item.y).copied().unwrap_or(0.0) > 0.0
            && !ctx.stretches_blank(item.id, space);
        let known_reject = has_sticky_box(boxes, item.id)
            || stretched_not_blank
            || axis_value(s, mode, Axis::Rows).has_percentage()
            || has_pct_rows(style);
        let keepable = keep_trials
            && !sub_col
            && ratio.is_none()
            && !aligned
            && space.annotation_space == 0.0
            && !space.trim_start
            && !space.trim_end
            && !replaced
            && !known_reject;
        // The limit leaves items without a height. A trial that may stay has to come out as in
        // any other layout, so only the items that are probed count against the limit.
        let guard = (!keepable).then(ProbeGuard::enter);
        if matches!(guard, Some(None)) {
            continue;
        }
        let sub_c = sub_col.then(|| subgrid_slice(cols, item.x, item.col.span, gap_c));
        let auto_inline_stretches = auto_inline
            && effective(
                s.justify_self(),
                style.justify_items(),
                alignment_replaced(ctx, item.id),
            ) == AlignValue::Stretch;
        let (height, baseline, last_baseline, probed_inline) = if replaced && !auto_inline_stretches
        {
            let area = ConstraintSpace {
                available: crate::geometry::LogicalSize {
                    inline: ai,
                    block: space.available.block,
                },
                pct_inline: Some(ai),
                pct_block: None,
                used_inline: None,
                fixed_inline: None,
                orthogonal: false,
                ignore_preferred_inline: false,
                ..space.clone()
            };
            let meta = crate::fc::replaced_oof::metadata_in(ctx, item.id, &area);
            let size = crate::fc::replaced_oof::resolve_replaced_size(s, &meta, &area);
            (size.to_logical(mode).block, None, None, None)
        } else {
            if sub_col {
                let (axis, reversed) =
                    map_axis(mode, dir, s.writing_mode, s.direction, Axis::Columns);
                let mut names = slice_line_names(col_names, style, axis, item.x, item.col.span);
                if reversed {
                    names.reverse();
                }
                boxes
                    .subgrid_names()
                    .borrow_mut()
                    .insert((item.id, false), names);
            }
            let mut cs = trial_space(ctx, item, s, space, style, ai, sub_c);
            let (probed, trial) = if keepable {
                cs.abs_block_y += origin_b + above + m.block_start.unwrap_or(0.0);
                ctx.try_out(item.id, &cs)
            } else {
                (ctx.probe(item.id, &cs), None)
            };
            item.tried = Some(Tried {
                area_inline: ai,
                inline: cs.available.inline,
                outer: 0.0,
                abs_block_y: cs.abs_block_y,
                trial,
            });
            if sub_col {
                boxes.subgrid_names().borrow_mut().remove(&(item.id, false));
            }
            (
                probed.block_size(mode),
                probed.block_baseline(mode, false),
                probed.block_baseline(mode, true),
                Some(probed.inline_size(mode)),
            )
        };
        let p = s.padding().map(|v| v.resolve_or_zero(Some(ai)).max(0.0));
        let b = s.border.map(|v| v.max(0.0));
        let pb = logical(add(p, b), mode, dir);
        let inset_b = pb.block_start + pb.block_end;
        let mb = m.block_start.unwrap_or(0.0) + m.block_end.unwrap_or(0.0);
        let content_h = (height - inset_b).max(0.0);
        let min_b = resolve_non_pct(axis_min(s, mode, Axis::Rows))
            .map(|v| content_size(s, v.max(0.0), inset_b))
            .unwrap_or(0.0)
            .max(0.0);
        let max_b = resolve_non_pct(axis_max(s, mode, Axis::Rows))
            .map(|v| content_size(s, v.max(0.0), inset_b))
            .unwrap_or(f32::INFINITY)
            .max(min_b);
        let outer = content_h.max(min_b).min(max_b) + inset_b + mb + item.extra_b;
        if let Some(tried) = &mut item.tried {
            tried.outer = outer;
        }
        let from_ratio = ratio.zip(probed_inline).map(|(ratio, inline)| {
            let inset_i = pb.inline_start + pb.inline_end;
            let inline = (inline - inset_i).max(0.0);
            let border_box = ratio_border_box(s);
            ratio_block_from_inline(
                ratio,
                inline,
                inset_i,
                inset_b,
                mode.is_vertical(),
                border_box,
            )
        });
        // A table or flex container does not apply its ratio when its height is a percentage.
        let content_h = match from_ratio {
            Some(block)
                if !explicit_block
                    && matches!(
                        node.kind,
                        BoxKind::Table | BoxKind::AnonymousTableWrapper | BoxKind::Flex
                    ) =>
            {
                content_h.max(block)
            }
            _ => content_h,
        };
        let outer = content_h.max(min_b).min(max_b) + inset_b + mb + item.extra_b;
        // Only content that is taller than the ratio makes the box taller.
        let follows_ratio = from_ratio.is_some_and(|block| content_h <= block + EPSILON);
        item.contribution.natural_b = Some(if follows_ratio {
            outer - content_h
        } else {
            outer
        });
        if replaced {
            item.contribution.min_b = outer;
            item.contribution.max_b = outer;
        } else {
            item.contribution.min_b = item.contribution.min_b.max(outer);
            item.contribution.max_b = item.contribution.max_b.max(outer);
        }
        if aligned {
            let last = align_b == AlignValue::LastBaseline;
            let fallback = if style.uses_central_baseline() {
                height * 0.5
            } else {
                height
            };
            let base = if last { last_baseline } else { baseline }.unwrap_or(fallback);
            // The baseline sits inside the frames whose insets this row holds.
            let from_margin = item.frame_b + m.block_start.unwrap_or(0.0) + base;
            let descent = (outer - from_margin).max(0.0);
            // A spanning item shares the first baseline of its first row or the last of its last.
            let row = if last {
                item.y + item.row.span.max(1) - 1
            } else {
                item.y
            };
            baseline_entries.push((row, s.writing_mode, last, from_margin, descent, idx));
        }
        guess.note(item.y, item.row.span, item.contribution.max_b);
    }
    let mut groups: Vec<(usize, WritingMode, bool, f32, f32)> = Vec::new();
    for &(row, item_mode, last, base, descent, _) in &baseline_entries {
        if let Some(group) = groups
            .iter_mut()
            .find(|(r, m, l, _, _)| *r == row && *m == item_mode && *l == last)
        {
            group.3 = group.3.max(base);
            group.4 = group.4.max(descent);
        } else {
            groups.push((row, item_mode, last, base, descent));
        }
    }
    for &(row, item_mode, last, base, descent, idx) in &baseline_entries {
        let required = groups
            .iter()
            .find(|(r, m, l, _, _)| *r == row && *m == item_mode && *l == last)
            .map_or(base + descent, |(_, _, _, b, d)| *b + *d);
        if let Some(item) = items.get_mut(idx) {
            item.contribution.min_b = item.contribution.min_b.max(required);
            item.contribution.max_b = item.contribution.max_b.max(required);
        }
    }
}

/// Constraints that measure an item in its grid area, for limits that name the size of its content.
fn area_space(
    space: &ConstraintSpace,
    mode: WritingMode,
    dir: Direction,
    (inline, block): (f32, f32),
) -> ConstraintSpace {
    let size = LogicalSize { inline, block }.to_physical(mode);
    ConstraintSpace::for_viewport(size.width, size.height, mode, dir, space.quirks_mode)
}

fn layout_item(ctx: &mut LayoutCtx<'_>, input: ItemLayoutInput<'_>) -> Option<Laid> {
    let ItemLayoutInput {
        item: i,
        style: s,
        parent,
        mode,
        direction: dir,
        area,
        row_definite,
        subgrid_cols: sub_c,
        subgrid_rows: sub_r,
        subgrid_gaps,
        justify_items: ji,
        align_items: al,
        justify_items_safe: ji_safe,
        align_items_safe: al_safe,
        central_baseline,
        parent_style,
        col_names,
        row_names,
        margin_extra_i,
        margin_extra_b,
        dry,
    } = input;
    // Percentages count from the area without the room a subgrid's own gaps take or give.
    let (ai, ab) = (
        area.size.inline - margin_extra_i[0] - margin_extra_i[1],
        area.size.block - margin_extra_b[0] - margin_extra_b[1],
    );
    let (si, sb) = (area.origin.inline, area.origin.block);
    // The tracks that a subgrid takes over also decide the size of its content.
    let is_subgrid = is_subgrid_in(s, Axis::Columns) || is_subgrid_in(s, Axis::Rows);
    let limited = (!is_subgrid && ctx.has_keyword_limits(i.id, s)).then(|| {
        let space = area_space(parent, mode, dir, (ai, ab));
        let mut own = ctx.with_inline_limits(i.id, s, &space);
        if s.writing_mode.is_vertical() == mode.is_vertical() {
            ctx.set_block_limits(i.id, &mut own, &space);
        }
        own
    });
    let s = limited.as_deref().unwrap_or(s);
    let natural_b = i.contribution.natural_b.unwrap_or(i.contribution.max_b);
    let basis = Some(ai);
    let p = s.padding().map(|v| v.resolve_or_zero(basis).max(0.0));
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let orthogonal = s.writing_mode.is_vertical() != mode.is_vertical();
    let subgridded_cols = if orthogonal {
        sub_r.is_some()
    } else {
        sub_c.is_some()
    };
    let subgridded_rows = if orthogonal {
        sub_c.is_some()
    } else {
        sub_r.is_some()
    };
    let mut m = logical_margins(s.margin, basis, mode, dir);
    // A subgrid is always stretched in a subgridded axis, so its auto margins are zero there.
    if subgridded_cols {
        m.inline_start = Some(m.inline_start.unwrap_or(0.0));
        m.inline_end = Some(m.inline_end.unwrap_or(0.0));
    }
    if subgridded_rows {
        m.block_start = Some(m.block_start.unwrap_or(0.0));
        m.block_end = Some(m.block_end.unwrap_or(0.0));
    }
    let (ii, ib) = (
        pb.inline_start + pb.inline_end,
        pb.block_start + pb.block_end,
    );
    let (ic, bc) = (
        auto_count(m.inline_start, m.inline_end),
        auto_count(m.block_start, m.block_end),
    );
    let own_i = [m.inline_start.unwrap_or(0.0), m.inline_end.unwrap_or(0.0)];
    let own_b = [m.block_start.unwrap_or(0.0), m.block_end.unwrap_or(0.0)];
    let im = [own_i[0] + margin_extra_i[0], own_i[1] + margin_extra_i[1]];
    let bm = [own_b[0] + margin_extra_b[0], own_b[1] + margin_extra_b[1]];
    let ia = (area.size.inline - ii - im[0] - im[1]).max(0.0);
    let ba = (area.size.block - ib - bm[0] - bm[1]).max(0.0);
    let replaced = alignment_replaced(ctx, i.id);
    let meta = ctx.boxes.meta(i.id);
    let ratio =
        crate::fc::replaced_oof::effective_ratio(s, meta).filter(|v| v.is_finite() && *v > 0.0);
    let has_natural = meta.natural_width.is_some() || meta.natural_height.is_some();
    let (ja, ja_safe) = match s.justify_self() {
        AlignValue::Auto | AlignValue::Normal if replaced && ratio.is_some() && !has_natural => {
            let value = match ji {
                AlignValue::Auto | AlignValue::Normal => AlignValue::Stretch,
                value => value,
            };
            let safe = if s.justify_self() == AlignValue::Auto {
                ji_safe
            } else {
                s.justify_self_safe()
            };
            (value, safe)
        }
        _ => effective_safe(
            s.justify_self(),
            ji,
            replaced,
            s.justify_self_safe(),
            ji_safe,
        ),
    };
    let (aa, aa_safe) = effective_safe(s.align_self(), al, replaced, s.align_self_safe(), al_safe);
    let align_i = ja;
    let (ja, ja_safe) = if orthogonal {
        match ja {
            AlignValue::Baseline => (AlignValue::SelfStart, ja_safe),
            AlignValue::LastBaseline => (AlignValue::SelfEnd, ja_safe),
            _ => (ja, ja_safe),
        }
    } else {
        (ja, ja_safe)
    };
    let pct_block = match axis_value(s, mode, Axis::Rows) {
        LengthPctAuto::Percent(pct) => pct != 0.0,
        LengthPctAuto::Calc { pct, .. } | LengthPctAuto::MinConstPct { pct, .. } => pct != 0.0,
        _ => false,
    };
    let (aa, aa_safe) = if pct_block
        && !row_definite
        && matches!(aa, AlignValue::Baseline | AlignValue::LastBaseline)
    {
        (AlignValue::Start, aa_safe)
    } else {
        (aa, aa_safe)
    };
    let (ja, ja_safe) = if subgridded_cols {
        (AlignValue::Stretch, false)
    } else {
        (ja, ja_safe)
    };
    let align_i = if subgridded_cols {
        AlignValue::Stretch
    } else {
        align_i
    };
    let (aa, aa_safe) = if subgridded_rows {
        (AlignValue::Stretch, false)
    } else {
        (aa, aa_safe)
    };
    let inline_value = axis_value(s, mode, Axis::Columns);
    let block_value = axis_value(s, mode, Axis::Rows);
    let auto_i = subgridded_cols || inline_value.is_auto_sizing();
    let auto_b = subgridded_rows || block_value.is_auto_sizing();
    let inline_min = if subgridded_cols {
        0.0
    } else {
        let value = axis_min(s, mode, Axis::Columns);
        value
            .resolve(Some(ai))
            .map(|v| content_size(s, v.max(0.0), ii))
            .or_else(|| {
                value
                    .is_auto_basis_calc()
                    .then(|| value.calc_size_auto(0.0, ii, s.box_sizing, Some(ai)))
            })
            .or_else(|| value.stretch_size(ia, Some(ai)))
            .unwrap_or(0.0)
    };
    let inline_max = if subgridded_cols {
        f32::INFINITY
    } else {
        let value = axis_max(s, mode, Axis::Columns);
        value
            .resolve(Some(ai))
            .map(|v| content_size(s, v.max(0.0), ii))
            .or_else(|| {
                value
                    .is_auto_basis_calc()
                    .then(|| value.calc_size_auto(f32::INFINITY, ii, s.box_sizing, Some(ai)))
            })
            .or_else(|| value.stretch_size(ia, Some(ai)))
            .unwrap_or(f32::INFINITY)
    };
    let iw = if subgridded_cols {
        None
    } else if inline_value.is_auto_basis_calc() {
        let auto = if ja == AlignValue::Stretch && ic == 0 && auto_i {
            ia
        } else {
            let space = area_space(parent, mode, dir, (ai, ab));
            let sizes = ctx.measure_for_width(i.id, &space, inline_value);
            let min_c = sizes.min_content.max(0.0);
            let max_c = sizes.max_content.max(min_c);
            max_c.min(ia.max(min_c))
        };
        Some(inline_value.calc_size_auto(auto, ii, s.box_sizing, Some(ai)))
    } else if let Some(width) = inline_value.stretch_size(ia, Some(ai)) {
        Some(clamp(width, inline_min, inline_max))
    } else {
        inline_value
            .resolve(Some(ai))
            .filter(|v| v.is_finite())
            .map(|v| content_size(s, v.max(0.0), ii))
            .map(|v| clamp(v, inline_min, inline_max))
    };
    let bh = if subgridded_rows {
        None
    } else {
        let stretched = row_definite
            .then(|| block_value.stretch_size(ba, Some(ab)))
            .flatten();
        stretched.or_else(|| {
            block_value
                .resolve(Some(ab))
                .filter(|v| v.is_finite())
                .map(|v| content_size(s, v.max(0.0), ib))
        })
    };
    let block_limits = if subgridded_rows {
        (0.0, f32::INFINITY)
    } else {
        let limit = |value: LengthPctAuto, auto_content: f32| {
            value
                .resolve(Some(ab))
                .map(|v| content_size(s, v.max(0.0), ib))
                .or_else(|| {
                    value
                        .is_auto_basis_calc()
                        .then(|| value.calc_size_auto(auto_content, ib, s.box_sizing, Some(ab)))
                })
        };
        (
            limit(axis_min(s, mode, Axis::Rows), 0.0).unwrap_or(0.0),
            limit(axis_max(s, mode, Axis::Rows), f32::INFINITY).unwrap_or(f32::INFINITY),
        )
    };
    let ratio_size = ratio.map(|ratio| {
        let input = RatioItem {
            inline: iw,
            block: bh,
            area: (ia, ba),
            stretch: (
                (ja == AlignValue::Stretch && ic == 0 && auto_i)
                    .then(|| subgridded_cols || stretches_explicitly(s.justify_self(), ji)),
                (aa == AlignValue::Stretch && bc == 0 && auto_b)
                    .then(|| subgridded_rows || stretches_explicitly(s.align_self(), al)),
            ),
            content: (
                if replaced && crate::fc::replaced_oof::fills_available(s, ctx.boxes.meta(i.id)) {
                    ia
                } else {
                    fit_content_inline(i, ii, own_i, ia)
                },
                if replaced {
                    0.0
                } else {
                    (natural_b - ib - own_b[0] - own_b[1]).max(0.0)
                },
            ),
            limits: (inline_min, inline_max),
            block_limits: if replaced {
                (0.0, f32::INFINITY)
            } else {
                block_limits
            },
            edges: (ii, ib),
            border_box: ratio_border_box(s),
            vertical: mode.is_vertical(),
            ratio,
        };
        let size = input.size();
        if replaced && size == (0.0, 0.0) {
            // A natural size with a zero axis keeps its other axis.
            return (0.0, (natural_b - ib - own_b[0] - own_b[1]).max(0.0));
        }
        size
    });
    let (mut wi, mut hb) = match (iw, bh, ratio_size) {
        (Some(w), Some(h), _) => (w, h),
        (_, _, Some(size)) => size,
        (Some(w), None, None) => (
            w,
            if aa == AlignValue::Stretch && bc == 0 && auto_b {
                ba
            } else if s.writing_mode.is_vertical() != mode.is_vertical() {
                let min_c = (i.contribution.min_b - ib - own_b[0] - own_b[1]).max(0.0);
                let max_c = (i.contribution.max_b - ib - own_b[0] - own_b[1]).max(0.0);
                match axis_value(s, mode, Axis::Rows) {
                    LengthPctAuto::MaxContent => max_c,
                    LengthPctAuto::MinContent => min_c,
                    _ => max_c.min(ba).max(min_c),
                }
            } else {
                (natural_b - ib - own_b[0] - own_b[1]).max(0.0)
            },
        ),
        (None, Some(h), None) => (
            if ja == AlignValue::Stretch && ic == 0 && auto_i {
                ia
            } else {
                fit_content_inline(i, ii, own_i, ia)
            },
            h,
        ),
        (None, None, None) => (
            if ja == AlignValue::Stretch && ic == 0 && auto_i {
                ia
            } else {
                fit_content_inline(i, ii, own_i, ia)
            },
            if aa == AlignValue::Stretch && bc == 0 && auto_b {
                ba
            } else if s.writing_mode.is_vertical() != mode.is_vertical() {
                let min_c = (i.contribution.min_b - ib - own_b[0] - own_b[1]).max(0.0);
                let max_c = (i.contribution.max_b - ib - own_b[0] - own_b[1]).max(0.0);
                match axis_value(s, mode, Axis::Rows) {
                    LengthPctAuto::MaxContent => max_c,
                    LengthPctAuto::MinContent => min_c,
                    _ => max_c.min(ba).max(min_c),
                }
            } else {
                (natural_b - ib - own_b[0] - own_b[1]).max(0.0)
            },
        ),
    };
    if bh.is_none()
        && aa == AlignValue::Stretch
        && bc == 0
        && auto_b
        && block_value.is_auto_basis_calc()
    {
        hb = block_value.calc_size_auto(hb, ib, s.box_sizing, Some(ab));
    }
    if !subgridded_cols {
        wi = clamp(wi, inline_min, inline_max);
    }
    if !subgridded_rows {
        hb = clamp(hb, block_limits.0, block_limits.1);
    }
    let (mi0, fi) = auto_margins(
        m.inline_start,
        m.inline_end,
        area.size.inline - ii - im[0] - im[1] - wi,
    );
    let mi = [mi0[0] + margin_extra_i[0], mi0[1] + margin_extra_i[1]];
    let (mb0, fb) = auto_margins(
        m.block_start,
        m.block_end,
        area.size.block - ib - bm[0] - bm[1] - hb,
    );
    let mb = [mb0[0] + margin_extra_b[0], mb0[1] + margin_extra_b[1]];
    let x = si
        + mi[0]
        + if ic == 0 && !matches!(ja, AlignValue::Baseline | AlignValue::LastBaseline) {
            align_offset(
                ja,
                fi,
                true,
                ja_safe,
                mode,
                dir,
                s.writing_mode,
                s.direction,
            )
        } else {
            0.0
        };
    let y = sb
        + mb[0]
        + if matches!(aa, AlignValue::Baseline | AlignValue::LastBaseline) || bc > 0 {
            0.0
        } else {
            align_offset(
                aa,
                fb,
                false,
                aa_safe,
                mode,
                dir,
                s.writing_mode,
                s.direction,
            )
        };
    let width_definite = iw.is_some() || (ja == AlignValue::Stretch && ic == 0 && auto_i);
    let stretched_block = bh.is_none() && aa == AlignValue::Stretch && bc == 0 && auto_b;
    let height_definite = bh.is_some() || stretched_block;
    let has_other_edges = i.extra_b != 0.0 || margin_extra_b != [0.0, 0.0];
    let is_subgrid = sub_c.is_some() || sub_r.is_some();
    let keeps_height = auto_b
        && !(has_other_edges
            || is_subgrid
            || ratio.is_some()
            || parent.annotation_space != 0.0
            || parent.trim_start
            || parent.trim_end)
        && i.tried.is_some_and(|tried| {
            (tried.area_inline, tried.inline) == (ai, wi)
                && (!stretched_block
                    || tried.outer == area.size.block
                    || (tried.outer < area.size.block && ctx.stretches_blank(i.id, parent)))
        })
        && !ctx.reads_own_height(i.id, parent);
    let mut cs = parent.clone();
    cs.writing_mode = s.writing_mode;
    cs.direction = s.direction;
    cs.set_trim_start(false);
    cs.set_trim_end(false);
    if orthogonal {
        cs.available = LogicalSize {
            inline: hb,
            block: wi,
        };
        cs.pct_inline = Some(if stretched_block { hb } else { ab });
        cs.pct_block = Some(ai);
        cs.fixed_inline = Some(hb);
        cs.fixed_block = Some(wi);
        cs.used_inline = Some(hb);
        cs.used_block = width_definite.then_some(wi);
        cs.definite_block = width_definite;
        cs.orthogonal = false;
        cs.ignore_preferred_inline = false;
    } else {
        cs.available = LogicalSize {
            inline: wi,
            block: hb,
        };
        cs.pct_inline = Some(ai);
        cs.pct_block = Some(if height_definite { hb } else { ab });
        cs.fixed_inline = Some(wi);
        cs.fixed_block = Some(hb);
        cs.used_inline = Some(wi);
        cs.used_block = height_definite.then_some(hb);
        cs.definite_block = height_definite;
        cs.orthogonal = false;
        cs.ignore_preferred_inline = false;
    }
    cs.is_new_bfc = true;
    cs.set_fragmentainer_offset(0.0);
    cs.bfc_inline_offset = 0.0;
    cs.set_subgrid_cols(sub_c);
    cs.set_subgrid_rows(sub_r);
    cs.set_subgrid_gaps(subgrid_gaps);
    cs.abs_block_y = parent.abs_block_y + y;
    let lines = ParentLines {
        style: parent_style,
        mode,
        dir,
        cols: col_names,
        rows: row_names,
    };
    let covered = Lines {
        col: (i.x, i.col.span),
        row: (i.y, i.row.span),
    };
    let names = lend_names(ctx.boxes.subgrid_names(), i.id, s, lines, covered);
    if keeps_height {
        leave_height_open(&mut cs);
    }
    // Text far from the screen has no lines, so a trial somewhere else can lack some.
    // Its place was only a guess from the rows above it.
    let placed = parent.fragmentainer_block_size.is_some() || parent.keep_inline_extent.is_some();
    let kept = if dry {
        i.tried.and_then(|tried| {
            let is_in_place = !placed || (tried.abs_block_y - cs.abs_block_y).abs() <= 1.0;
            let trial = tried.trial?;
            let can_stay = keeps_height && is_in_place;
            ctx.can_settle(trial, can_stay).then_some(trial.fragment)
        })
    } else {
        // The dry pass accepted these trials, so they stay. Giving one up here would free what
        // was laid out since its mark, which includes later trials and finished items.
        i.tried
            .and_then(|tried| tried.trial.map(|trial| trial.fragment))
    };
    if dry && kept.is_none() {
        return None;
    }
    let frag = kept.unwrap_or_else(|| ctx.layout_child(i.id, &cs, &mut ExclusionSpace::new()));
    // A table is never smaller than its content, whatever size it gets here.
    let is_grid = ctx
        .boxes
        .get(i.id)
        .is_some_and(|node| node.kind == BoxKind::Grid);
    let laid = || {
        let rect = ctx.fragments.get(frag)?.border_rect;
        let (width, height) = (rect.width, rect.height);
        Some(PhysicalSize { width, height }.to_logical(mode))
    };
    let grid_size = if is_grid {
        laid()
    } else if is_table(ctx, i.id) {
        laid().map(|size| LogicalSize {
            inline: size.inline.max(wi + ii),
            block: size.block.max(hb + ib),
        })
    } else {
        None
    };
    drop(names);
    let block = hb + ib;
    let fallback = if central_baseline {
        block * 0.5
    } else if mode.is_vertical() {
        if mode.block_start_is_over() {
            block + bm[1]
        } else {
            -bm[0]
        }
    } else {
        block
    };
    let baseline = if orthogonal {
        fallback
    } else {
        ctx.measure_fragment(frag)
            .block_baseline(mode, false)
            .unwrap_or(fallback)
    };
    let last_baseline = if orthogonal {
        fallback
    } else {
        ctx.measure_fragment(frag)
            .block_baseline(mode, true)
            .unwrap_or(fallback)
    };
    let border_i = wi + ii;
    let inline_last = align_i == AlignValue::LastBaseline;
    let own = if orthogonal {
        ctx.measure_fragment(frag)
            .block_baseline(s.writing_mode, inline_last)
    } else {
        None
    };
    let (inline_end_group, inline_baseline) =
        inline_baseline_group(own, s.writing_mode, mode, dir, border_i, inline_last);
    let (laid_inline, laid_block, laid_x) = match grid_size {
        Some(size) => {
            let content = (size.inline - ii).max(0.0);
            let free = area.size.inline - ii - im[0] - im[1] - content;
            let x = si
                + mi[0]
                + if ic == 0 && !matches!(ja, AlignValue::Baseline | AlignValue::LastBaseline) {
                    align_offset(
                        ja,
                        free,
                        true,
                        ja_safe,
                        mode,
                        dir,
                        s.writing_mode,
                        s.direction,
                    )
                } else {
                    0.0
                };
            (size.inline, size.block, x)
        }
        None => (wi + ii, hb + ib, x),
    };
    let (rel_x, rel_y) = relative_offset(s, Some(ai), Some(ab), s.direction);
    Some(Laid {
        id: frag,
        row: i.y,
        last_row: i.y + i.row.span.max(1) - 1,
        area_end: sb + area.size.block,
        col: i.x,
        last_col: i.x + i.col.span.max(1) - 1,
        area_inline_end: si + area.size.inline,
        mode: s.writing_mode,
        direction: s.direction,
        inline: laid_inline,
        block: laid_block,
        padding: physical_edges(p),
        border: physical_edges(b),
        x: laid_x,
        y,
        im: mi,
        bm: mb,
        align_i,
        align_b: aa,
        baseline,
        last_baseline,
        inline_baseline,
        inline_end_group,
        rel_x,
        rel_y,
        auto_bm: bc > 0,
    })
}
fn slice_line_names(
    names: &[Vec<String>],
    style: &BoxStyle,
    axis: Axis,
    start: usize,
    span: usize,
) -> Vec<Vec<String>> {
    let end = start
        .saturating_add(span)
        .min(names.len().saturating_sub(1));
    let mut out = names
        .get(start..=end)
        .map(|slice| slice.to_vec())
        .unwrap_or_default();
    out.resize(span + 1, Vec::new());
    let end_line = start.saturating_add(span);
    if let Some(grid) = style.grid_rare() {
        for area in &grid.areas {
            let (area_start, area_end) = match axis {
                Axis::Columns => (area.col_start, area.col_end),
                Axis::Rows => (area.row_start, area.row_end),
            };
            let area_start = area_start.saturating_sub(1) as usize;
            let area_end = area_end.saturating_sub(1) as usize;
            if area_end < start || area_start > end_line {
                continue;
            }
            let local_start = area_start.clamp(start, end_line) - start;
            let local_end = area_end.clamp(start, end_line) - start;
            let name = format!("{}-start", area.name);
            if !out[local_start].contains(&name) {
                out[local_start].push(name);
            }
            let name = format!("{}-end", area.name);
            if !out[local_end].contains(&name) {
                out[local_end].push(name);
            }
        }
    }
    out
}

/// Adds a subgrid's own line names to those it inherits; lines past the end join the last one.
/// A name may be on a line twice: lookups only ask whether a line has it.
fn merge_subgrid_names(mut inherited: Vec<Vec<String>>, own: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let Some(last) = inherited.len().checked_sub(1) else {
        return inherited;
    };
    for (idx, list) in own.into_iter().enumerate() {
        inherited[idx.min(last)].extend(list);
    }
    inherited
}
fn collapse_auto_fit_names(names: &mut Vec<Vec<String>>, keep: &[bool]) {
    let mut out: Vec<Vec<String>> =
        Vec::with_capacity(keep.iter().filter(|kept| **kept).count() + 1);
    if let Some(first) = names.first() {
        out.push(first.clone());
    }
    for (index, kept) in keep.iter().enumerate() {
        let line = names.get(index + 1).cloned().unwrap_or_default();
        if *kept {
            out.push(line);
        } else if let Some(last) = out.last_mut() {
            last.extend(line);
        }
    }
    if names.len() > keep.len() + 1 {
        out.extend(names.iter().skip(keep.len() + 1).cloned());
    }
    *names = out;
}

pub(crate) fn fit_content_inline(i: &Item, inset: f32, margins: [f32; 2], available: f32) -> f32 {
    let min_i = (i.contribution.min_i - inset - margins[0] - margins[1]).max(0.0);
    let outer = i.contribution.widest_i.unwrap_or(i.contribution.max_i);
    let max_i = (outer - inset - margins[0] - margins[1]).max(0.0);
    max_i.min(available.max(min_i))
}
pub(crate) fn auto_count(a: Option<f32>, b: Option<f32>) -> usize {
    (if a.is_none() { 1 } else { 0 }) + (if b.is_none() { 1 } else { 0 })
}
// Form controls stretch under normal alignment even when they are replaced boxes.
fn alignment_replaced(ctx: &LayoutCtx<'_>, id: BoxId) -> bool {
    let Some(node) = ctx.boxes.get(id) else {
        return false;
    };
    if node.kind != BoxKind::Replaced {
        return false;
    }
    let form_control = node
        .node_id
        .and_then(|n| ctx.doc.and_then(|d| d.element(n).map(|el| (d, el))))
        .is_some_and(|(d, el)| {
            matches!(
                &**d.tag_name(el),
                "input" | "textarea" | "button" | "select"
            )
        });
    !form_control
}

pub(crate) fn effective_safe(
    a: AlignValue,
    b: AlignValue,
    replaced: bool,
    a_safe: bool,
    b_safe: bool,
) -> (AlignValue, bool) {
    let safe = if a == AlignValue::Auto {
        b_safe
    } else {
        a_safe
    };
    (effective(a, b, replaced), safe)
}

/// The offset of an item on an axis with `free` room, before any line distribution.
fn align_offset(
    a: AlignValue,
    free: f32,
    is_inline: bool,
    safe: bool,
    mode: WritingMode,
    dir: Direction,
    child_mode: WritingMode,
    child_dir: Direction,
) -> f32 {
    if safe && free < 0.0 {
        return 0.0;
    }
    if a == AlignValue::Center {
        return free / 2.0;
    }
    let ctx = AxisCtx {
        is_inline,
        reverse: false,
        mode,
        dir,
        item_mode: child_mode,
        item_dir: child_dir,
    };
    if let Some(offset) = physical_side_offset(a, is_inline, free, ctx.axis_start()) {
        return offset;
    }
    ctx.align_offset(a, free)
}

/// The offset of `left` or `right` on an axis starting at `start`, `None` for other values.
/// Those keywords name a side only on a horizontal inline axis; elsewhere they start the axis.
fn physical_side_offset(
    align: AlignValue,
    is_inline: bool,
    free: f32,
    start: PhysSide,
) -> Option<f32> {
    if !matches!(align, AlignValue::Left | AlignValue::Right) {
        return None;
    }
    if !is_inline {
        return Some(0.0);
    }
    if !start.is_horizontal() {
        return Some(if align == AlignValue::Right {
            free
        } else {
            0.0
        });
    }
    let side = if align == AlignValue::Left {
        PhysSide::Left
    } else {
        PhysSide::Right
    };
    Some(if side == start { 0.0 } else { free })
}

pub(crate) fn content_align_offset(
    align: AlignValue,
    free: f32,
    safe: bool,
    is_inline: bool,
    mode: WritingMode,
    dir: Direction,
) -> Option<f32> {
    if safe && free < 0.0 {
        return Some(0.0);
    }
    match align {
        AlignValue::Center => return Some(free / 2.0),
        AlignValue::SpaceBetween | AlignValue::SpaceAround | AlignValue::SpaceEvenly => {
            return None;
        }
        _ => {}
    }
    let ctx = AxisCtx {
        is_inline,
        reverse: false,
        mode,
        dir,
        item_mode: mode,
        item_dir: dir,
    };
    if let Some(offset) = physical_side_offset(align, is_inline, free, ctx.axis_start()) {
        return Some(offset);
    }
    Some(ctx.align_offset(align, free))
}
pub(crate) fn auto_margins(a: Option<f32>, b: Option<f32>, free: f32) -> ([f32; 2], f32) {
    let n = auto_count(a, b);
    if n == 0 {
        return ([a.unwrap_or(0.0), b.unwrap_or(0.0)], free);
    }
    let share = free.max(0.0) / n as f32;
    ([a.unwrap_or(share), b.unwrap_or(share)], 0.0)
}
fn container_baseline(
    ctx: &LayoutCtx<'_>,
    laid: &[Laid],
    last: bool,
    mode: WritingMode,
) -> Option<f32> {
    let row = if last {
        laid.iter().map(|c| c.row).max()?
    } else {
        laid.iter().map(|c| c.row).min()?
    };
    let aligned = if last {
        AlignValue::LastBaseline
    } else {
        AlignValue::Baseline
    };
    let mut aligned_pos: Option<f32> = None;
    let mut fallback: Option<f32> = None;
    for child in laid.iter().filter(|c| c.row == row) {
        let pos = if mode.is_vertical() {
            child.y
                + if last {
                    child.last_baseline
                } else {
                    child.baseline
                }
        } else {
            let Some(fragment) = ctx.fragments.get(child.id) else {
                continue;
            };
            fragment.border_rect.y
                + if last {
                    child.last_baseline
                } else {
                    child.baseline
                }
        };
        if child.align_b == aligned && !child.auto_bm {
            aligned_pos = Some(aligned_pos.map_or(pos, |value| value.max(pos)));
        }
        if last {
            fallback = Some(pos);
        } else {
            fallback.get_or_insert(pos);
        }
    }
    aligned_pos.or(fallback)
}

/// For each row, the largest distance its aligned items keep between their baseline and the
/// row's start, or its end for last baselines.
fn row_baselines(items: &[Laid], rows: usize, last: bool) -> Vec<Vec<(WritingMode, f32)>> {
    let target = if last {
        AlignValue::LastBaseline
    } else {
        AlignValue::Baseline
    };
    let mut out: Vec<Vec<(WritingMode, f32)>> = vec![Vec::new(); rows];
    for i in items.iter().filter(|i| i.align_b == target) {
        if let Some(groups) = out.get_mut(if last { i.last_row } else { i.row }) {
            let value = if last {
                i.block - i.last_baseline + i.bm[1]
            } else {
                i.bm[0] + i.baseline
            };
            if let Some((_, existing)) = groups.iter_mut().find(|(mode, _)| *mode == i.mode) {
                *existing = existing.max(value);
            } else {
                groups.push((i.mode, value));
            }
        }
    }
    out
}

/// For each column, the largest distance its aligned items keep between their baseline and the
/// column's start, or its end for the items that share a group there.
fn col_inline_baselines(items: &[Laid], cols: usize, end: bool) -> Vec<Vec<(WritingMode, f32)>> {
    let mut out: Vec<Vec<(WritingMode, f32)>> = vec![Vec::new(); cols];
    for i in items
        .iter()
        .filter(|i| i.inline_baseline_aligned() && i.inline_end_group == end)
    {
        let col = if end { i.last_col } else { i.col };
        if let Some(groups) = out.get_mut(col) {
            let value = if end {
                i.inline - i.inline_baseline + i.im[1]
            } else {
                i.im[0] + i.inline_baseline
            };
            if let Some((_, existing)) = groups.iter_mut().find(|(mode, _)| *mode == i.mode) {
                *existing = existing.max(value);
            } else {
                groups.push((i.mode, value));
            }
        }
    }
    out
}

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

fn route_oof(ctx: &mut LayoutCtx<'_>, items: &[Item], grid: &OofGridContext<'_>) {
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

fn route_descendant_oof(ctx: &mut LayoutCtx<'_>, mark: usize, grid: &OofGridContext<'_>) {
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
                content_h = Some(super::replaced_oof::shrink_inline_size(
                    ctx, id, cb.width, cb.height, style, available,
                ));
            }
        } else if content_w.is_none() {
            let available = (cb.width - ml - mr - extra_w).max(0.0);
            content_w = Some(super::replaced_oof::shrink_inline_size(
                ctx, id, cb.width, cb.height, style, available,
            ));
        }
        let space = super::replaced_oof::child_constraint_space(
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
fn subgrid_slice(v: &[f32], start: usize, span: usize, gutter: f32) -> SubgridTracks {
    let end = start.saturating_add(span).min(v.len());
    SubgridTracks {
        track_sizes: v.get(start..end).unwrap_or(&[]).to_vec(),
        gutter,
    }
}
/// The gap between adjacent tracks after the parent distributed free space.
fn slice_gutter(sizes: &[f32], positions: &[f32], start: usize, span: usize, gap: f32) -> f32 {
    if span > 1 && start + 1 < positions.len() && start < sizes.len() {
        (positions[start + 1] - positions[start] - sizes[start]).max(0.0)
    } else {
        gap
    }
}
fn push_gap_entry(list: &mut Vec<(i32, usize, f32)>, start: i32, count: usize, delta: f32) {
    list.push((start, count, delta));
}
fn gap_extra_at(list: &[(i32, usize, f32)], line: usize) -> f32 {
    if line == 0 {
        return 0.0;
    }
    let line = line as i32;
    list.iter()
        .filter(|&&(start, count, _)| start < line && line < start + count as i32)
        .map(|&(_, _, delta)| delta)
        .sum()
}
/// The tracks of a subgrid that starts or ends at a line where it leaves room for a gap.
fn without_edge_gaps(mut slice: SubgridTracks, extra: [f32; 2]) -> SubgridTracks {
    if let Some(first) = slice.track_sizes.first_mut() {
        *first -= extra[0];
    }
    if let Some(last) = slice.track_sizes.last_mut() {
        *last -= extra[1];
    }
    slice
}
fn reverse_subgrid(slice: SubgridTracks, reversed: bool) -> SubgridTracks {
    if reversed {
        SubgridTracks {
            track_sizes: slice.track_sizes.into_iter().rev().collect(),
            gutter: slice.gutter,
        }
    } else {
        slice
    }
}
pub(crate) fn positions_aligned(
    v: &[f32],
    gap: f32,
    origin: f32,
    available: f32,
    align: AlignValue,
    safe: bool,
    is_inline: bool,
    mode: WritingMode,
    dir: Direction,
) -> Vec<f32> {
    let n = v.len();
    let used = v.iter().sum::<f32>() + gap * n.saturating_sub(1) as f32;
    let free = available - used;
    let (mut offset, mut extra) = (0.0f32, 0.0f32);
    match align {
        AlignValue::SpaceBetween if free > 0.0 && n > 1 => extra = free / (n - 1) as f32,
        AlignValue::SpaceAround if free > 0.0 && n > 0 => {
            extra = free / n as f32;
            offset = extra / 2.0;
        }
        AlignValue::SpaceEvenly if free > 0.0 => {
            extra = free / (n + 1) as f32;
            offset = extra;
        }
        AlignValue::SpaceBetween | AlignValue::SpaceAround | AlignValue::SpaceEvenly => {}
        _ => offset = content_align_offset(align, free, safe, is_inline, mode, dir).unwrap_or(0.0),
    }
    let mut out = Vec::with_capacity(n);
    let mut x = origin + offset;
    for &size in v {
        out.push(x);
        x += size + gap + extra;
    }
    out
}
/// Reinsert collapsed auto-fit tracks as zero-sized tracks for computed-style reporting.
fn expand_collapsed_tracks(
    sizes: &[f32],
    positions: &[f32],
    offset: usize,
    keep: &[bool],
) -> (Vec<f32>, Vec<f32>) {
    let kept = keep.iter().filter(|kept| **kept).count();
    let prefix = offset.min(sizes.len());
    let explicit_end = offset.saturating_add(kept).min(sizes.len());
    let mut out_sizes = sizes[..prefix].to_vec();
    let mut out_positions = positions[..prefix.min(positions.len())].to_vec();
    let mut src = offset;
    for &kept in keep {
        if kept {
            out_sizes.push(sizes.get(src).copied().unwrap_or(0.0));
            out_positions.push(positions.get(src).copied().unwrap_or(0.0));
            src += 1;
            continue;
        }
        let next = positions.get(src).copied();
        let end = positions.last().copied().unwrap_or(0.0) + sizes.last().copied().unwrap_or(0.0);
        out_sizes.push(0.0);
        out_positions.push(next.unwrap_or(end));
    }
    out_sizes.extend_from_slice(&sizes[explicit_end..]);
    out_positions.extend_from_slice(&positions[explicit_end.min(positions.len())..]);
    (out_positions, out_sizes)
}

pub(crate) fn collapsed_auto_fit(
    list: &GridTrackList,
    offset: usize,
    items: &[Item],
    axis: Axis,
    expanded_len: usize,
) -> Option<Vec<bool>> {
    let GridTrackList::AutoRepeat {
        auto_fit: true,
        before,
        repeated,
        after,
    } = list
    else {
        return None;
    };
    if repeated.is_empty() {
        return None;
    }
    let count = expanded_len.saturating_sub(before.len() + after.len()) / repeated.len();
    if count == 0 {
        return None;
    }
    let rep_start = before.len();
    let rep_end = (rep_start + count * repeated.len()).min(expanded_len);
    let mut occupied = vec![false; expanded_len];
    for item in items {
        let (start, span) = if axis == Axis::Columns {
            (item.x, item.col.span)
        } else {
            (item.y, item.row.span)
        };
        for idx in start..start.saturating_add(span) {
            if idx >= offset {
                let def_idx = idx - offset;
                if def_idx < expanded_len {
                    occupied[def_idx] = true;
                }
            }
        }
    }
    let mut keep = vec![true; expanded_len];
    let mut any_collapsed = false;
    for idx in rep_start..rep_end {
        if !occupied[idx] {
            keep[idx] = false;
            any_collapsed = true;
        }
    }
    any_collapsed.then_some(keep)
}
pub(crate) fn apply_auto_fit_collapse(
    keep: &[bool],
    offset: usize,
    items: &mut [Item],
    axis: Axis,
) -> usize {
    let mut prefix = vec![0usize; keep.len() + 1];
    for (idx, kept) in keep.iter().enumerate() {
        prefix[idx + 1] = prefix[idx] + usize::from(!kept);
    }
    let shift = |grid_idx: usize| -> usize {
        if grid_idx <= offset {
            return grid_idx;
        }
        let def_idx = (grid_idx - offset).min(keep.len());
        grid_idx - prefix[def_idx]
    };
    let kept_span = |start: usize, span: usize| -> usize {
        let mut kept = 0usize;
        for idx in start..start.saturating_add(span) {
            if idx < offset {
                kept += 1;
                continue;
            }
            let def_idx = idx - offset;
            if keep.get(def_idx).copied().unwrap_or(true) {
                kept += 1;
            }
        }
        kept.max(1)
    };
    let mut max_end = offset;
    for item in items.iter_mut() {
        let (start, span) = if axis == Axis::Columns {
            (item.x, item.col.span)
        } else {
            (item.y, item.row.span)
        };
        let new_start = shift(start);
        let new_span = kept_span(start, span);
        if axis == Axis::Columns {
            item.x = new_start;
            item.col.span = new_span;
        } else {
            item.y = new_start;
            item.row.span = new_span;
        }
        max_end = max_end.max(new_start + new_span);
    }
    max_end
}
fn at(v: &[f32], i: usize, fallback: f32) -> f32 {
    v.get(i).copied().unwrap_or(fallback)
}
pub(crate) fn span_size(v: &[f32], start: usize, span: usize, gap: f32) -> f32 {
    let end = start.saturating_add(span).min(v.len());
    if start >= end {
        0.0
    } else {
        (v[start..end].iter().sum::<f32>() + gap * (end - start - 1) as f32).max(0.0)
    }
}
fn row_span_size(v: &[f32], start: usize, span: usize, gap: f32) -> Option<f32> {
    let end = start.saturating_add(span).min(v.len());
    (start < end).then(|| span_size(v, start, span, gap))
}
fn area_span(
    sizes: &[f32],
    positions: &[f32],
    start: usize,
    span: usize,
    gap: f32,
    fallback: f32,
) -> (f32, f32) {
    let origin = at(positions, start, fallback);
    let end = start.saturating_add(span).min(sizes.len());
    if start >= end {
        return (origin, 0.0);
    }
    let mut size = 0.0;
    for i in start..end {
        size += sizes[i];
        if i + 1 < end {
            let step = positions
                .get(i + 1)
                .map_or(sizes[i] + gap, |&next| next - positions[i]);
            size += (step - sizes[i]).max(0.0);
        }
    }
    (origin, size.max(0.0))
}
fn fixed_row_tracks(defs: &[TrackSize], basis: Option<f32>) -> Vec<Option<f32>> {
    defs.iter()
        .map(|track| match track {
            TrackSize::Px(value) => Some((*value).max(0.0)),
            TrackSize::Percent(_) | TrackSize::Calc { .. } | TrackSize::Math(_) => {
                fixed_track_px(track, basis)
            }
            _ => None,
        })
        .collect()
}

/// Per-row block sizes when every track is px, percent or fr and the block size is definite.
pub(crate) fn item_row_tracks(
    defs: &[TrackSize],
    count: usize,
    gap: f32,
    available: Option<f32>,
) -> Vec<Option<f32>> {
    let count = count.max(1);
    if let Some(sizes) = definite_row_sizes(defs, count, gap, available) {
        return sizes.into_iter().map(Some).collect();
    }
    let mut out = fixed_row_tracks(defs, available);
    out.resize(count, None);
    out
}

/// Resolved row track sizes when every track is definite (px, percent or fr).
fn definite_row_sizes(
    defs: &[TrackSize],
    count: usize,
    gap: f32,
    available: Option<f32>,
) -> Option<Vec<f32>> {
    let count = count.max(1);
    let mut sizes = vec![0.0; count];
    let (mut flex, mut fixed) = (0.0, 0.0);
    for i in 0..count {
        match defs.get(i).unwrap_or(&TrackSize::Auto) {
            TrackSize::Px(v) => {
                sizes[i] = v.max(0.0);
                fixed += sizes[i];
            }
            TrackSize::Percent(v) => {
                let avail = available?;
                sizes[i] = percent_length(avail, *v).max(0.0);
                fixed += sizes[i];
            }
            TrackSize::Calc { px, pct } => {
                let avail = available?;
                sizes[i] = layout_length(px + avail * pct).max(0.0);
                fixed += sizes[i];
            }
            TrackSize::Math(math) => {
                sizes[i] = math.resolve(available?).max(0.0);
                fixed += sizes[i];
            }
            TrackSize::Fr(v) => flex += v.max(0.0),
            _ => return None,
        }
    }
    if flex > 0.0 {
        let avail = available?;
        let gaps = gap * count.saturating_sub(1) as f32;
        let unit = (avail - gaps - fixed).max(0.0) / flex;
        for i in 0..count {
            if let Some(TrackSize::Fr(v)) = defs.get(i) {
                sizes[i] = unit * v.max(0.0);
            }
        }
    }
    Some(sizes)
}
pub(crate) fn row_span_basis(
    fixed: &[Option<f32>],
    start: usize,
    span: usize,
    gap: f32,
) -> Option<f32> {
    let end = start.saturating_add(span).min(fixed.len());
    if start >= end {
        return None;
    }
    let mut total = 0.0;
    for value in &fixed[start..end] {
        total += (*value)?;
    }
    Some(total + gap * (end - start - 1) as f32)
}

fn container_size(
    s: &BoxStyle,
    mode: WritingMode,
    a: Axis,
    basis: Option<f32>,
    inset: f32,
    auto: f32,
) -> f32 {
    let value = axis_value(s, mode, a);
    let preferred = value.resolve(basis).filter(|v| v.is_finite());
    let content = preferred.map_or_else(
        || {
            let auto = (auto - inset).max(0.0);
            value.calc_size_auto(auto, inset, s.box_sizing, basis)
        },
        |v| content_size(s, v.max(0.0), inset),
    );
    clamp_container_content(s, mode, a, basis, inset, content)
}
fn container_size_forced(
    s: &BoxStyle,
    mode: WritingMode,
    a: Axis,
    basis: Option<f32>,
    inset: f32,
    content: f32,
) -> f32 {
    clamp_container_content(s, mode, a, basis, inset, content.max(0.0))
}
fn clamp_container_content(
    s: &BoxStyle,
    mode: WritingMode,
    a: Axis,
    basis: Option<f32>,
    inset: f32,
    content: f32,
) -> f32 {
    let min_value = axis_min(s, mode, a);
    let min = min_value
        .resolve(basis)
        .filter(|v| v.is_finite())
        .map(|v| content_size(s, v.max(0.0), inset))
        .or_else(|| {
            min_value
                .is_auto_basis_calc()
                .then(|| min_value.calc_size_auto(0.0, inset, s.box_sizing, basis))
        })
        .unwrap_or(0.0);
    let max_value = axis_max(s, mode, a);
    let max = max_value
        .resolve(basis)
        .filter(|v| v.is_finite())
        .map(|v| content_size(s, v.max(0.0), inset))
        .or_else(|| {
            max_value
                .is_auto_basis_calc()
                .then(|| max_value.calc_size_auto(f32::INFINITY, inset, s.box_sizing, basis))
        })
        .unwrap_or(f32::INFINITY)
        .max(min);
    (content.max(min).min(max) + inset).max(inset)
}
pub(crate) fn content_size(s: &BoxStyle, v: f32, inset: f32) -> f32 {
    match s.box_sizing {
        BoxSizing::BorderBox => (v - inset).max(0.0),
        BoxSizing::ContentBox => v,
    }
}
pub(crate) fn border_size(s: &BoxStyle, v: f32, inset: f32) -> f32 {
    border_box_size(v, inset, s.box_sizing)
}
pub(crate) fn edges(s: &BoxStyle, basis: Option<f32>) -> (E4, E4, E4) {
    (
        s.padding().map(|v| v.resolve_or_zero(basis).max(0.0)),
        s.border.map(|v| v.max(0.0)),
        s.margin
            .map(|v| v.resolve(basis).filter(|n| n.is_finite()).unwrap_or(0.0)),
    )
}
#[derive(Clone, Copy)]
pub(crate) struct OptMargins {
    pub(crate) inline_start: Option<f32>,
    pub(crate) inline_end: Option<f32>,
    pub(crate) block_start: Option<f32>,
    pub(crate) block_end: Option<f32>,
}

pub(crate) fn logical_margins(
    v: [LengthPctAuto; 4],
    basis: Option<f32>,
    mode: WritingMode,
    dir: Direction,
) -> OptMargins {
    let values = v.map(|x| x.resolve(basis).filter(|n| n.is_finite()).unwrap_or(0.0));
    let flags = v.map(|x| if x.is_auto() { 1.0 } else { 0.0 });
    let values = physical_edges(values).to_logical(mode, dir);
    let flags = physical_edges(flags).to_logical(mode, dir);
    OptMargins {
        inline_start: (flags.inline_start == 0.0).then_some(values.inline_start),
        inline_end: (flags.inline_end == 0.0).then_some(values.inline_end),
        block_start: (flags.block_start == 0.0).then_some(values.block_start),
        block_end: (flags.block_end == 0.0).then_some(values.block_end),
    }
}
pub(crate) fn logical(v: E4, mode: WritingMode, dir: Direction) -> LogicalEdges {
    physical_edges(v).to_logical(mode, dir)
}
pub(crate) fn add(a: E4, b: E4) -> E4 {
    std::array::from_fn(|i| a[i] + b[i])
}
fn finite(v: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        0.0
    }
}
pub(crate) fn clamp(v: f32, min: f32, max: f32) -> f32 {
    finite(v).max(min).min(max.max(min))
}
fn inline_from_block(v: f32, r: f32, m: WritingMode) -> f32 {
    if m.is_vertical() {
        v / r
    } else {
        v * r
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::box_tree::{BoxKind, BoxTree};
    use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LayoutCache};
    use crate::style_extract::{DisplayMode, LengthPct};
    use wave_text::TextContext;

    fn add_box(t: &mut BoxTree, p: Option<BoxId>, kind: BoxKind, mut s: BoxStyle) -> BoxId {
        if kind == BoxKind::Grid {
            s.display = DisplayMode::Grid;
        }
        let id = t.alloc_box_with_style(kind, None, s);
        if let Some(p) = p {
            t.append_child(p, id);
        }
        id
    }
    fn grid(t: &mut BoxTree, s: BoxStyle) -> BoxId {
        add_box(t, None, BoxKind::Grid, s)
    }
    fn child(t: &mut BoxTree, p: BoxId, s: BoxStyle) -> BoxId {
        add_box(t, Some(p), BoxKind::Block, s)
    }
    fn space(w: f32, h: f32) -> ConstraintSpace {
        ConstraintSpace::for_viewport(w, h, WritingMode::HorizontalTb, Direction::Ltr, false)
    }
    fn text(t: &mut BoxTree, p: BoxId, value: &str, s: BoxStyle) {
        let sid = t.push_style(s);
        let id = t.alloc_synthetic_text(value.into(), sid);
        t.append_child(p, id);
    }
    fn banded_space(w: f32, h: f32) -> ConstraintSpace {
        let mut s = space(w, h);
        s.keep_inline_band = (-2.0 * h, 3.0 * h);
        s
    }
    fn layout(t: &BoxTree, id: BoxId, s: &ConstraintSpace) -> (FragmentTree, FragmentId) {
        let (mut text, mut fragments, mut cache) =
            (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let root = {
            let mut ctx = LayoutCtx::new(None, t, &mut text, &mut fragments, &mut cache);
            layout_grid(&mut ctx, id, s)
        };
        (fragments, root)
    }
    fn find(t: &FragmentTree, root: FragmentId, id: BoxId) -> &Fragment {
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            let f = t.get(i).expect("fragment");
            if f.box_id == id {
                return f;
            }
            stack.extend(t.children(i));
        }
        panic!("missing fragment")
    }
    fn info(t: &FragmentTree, root: FragmentId) -> &DetailedGridInfo {
        let f = t.get(root).expect("grid fragment");
        let FragmentPayload::Grid(i) = f.payload() else {
            panic!("missing grid payload")
        };
        t.grid_info(i).expect("grid data")
    }
    fn close(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-3, "expected {b}, got {a}");
    }

    #[test]
    fn fixed_percent_fr_tracks_and_gaps_resolve_together() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                display: DisplayMode::Grid,
                width: LengthPctAuto::Px(400.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.column_gap = LengthPct::Px(10.0);
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(
                    vec![
                        TrackSize::Px(50.0),
                        TrackSize::Percent(0.25),
                        TrackSize::Fr(1.0),
                        TrackSize::Fr(2.0),
                    ]
                    .into(),
                );
            }),
        );
        child(&mut t, root, BoxStyle::default());
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        let g = info(&f, r);
        assert_eq!(g.col_sizes.len(), 4);
        close(g.col_sizes[0], 50.0);
        close(g.col_sizes[1], 100.0);
        close(g.col_sizes[2], 220.0 / 3.0);
        close(g.col_sizes[3], 440.0 / 3.0);
        assert_eq!(g.col_gutter, 10.0);
        close(g.col_positions[1], 60.0);
        close(g.col_positions[2], 170.0);
        close(g.col_positions[3], 253.33333);
    }

    #[test]
    fn explicit_positive_negative_and_span_lines_place_items() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(120.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(40.0); 3].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(20.0)].into());
            }),
        );
        let positive = child(
            &mut t,
            root,
            BoxStyle {
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(2), GridLine::Line(3));
                rare.grid.get_or_insert_with(Default::default).row_line =
                    (GridLine::Line(1), GridLine::Line(2));
            }),
        );
        let negative = child(
            &mut t,
            root,
            BoxStyle {
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(-1), GridLine::Span(2));
                rare.grid.get_or_insert_with(Default::default).row_line =
                    (GridLine::Line(1), GridLine::Line(2));
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        assert_eq!(info(&f, r).col_sizes.len(), 5);
        close(find(&f, r, positive).border_rect.x, 40.0);
        close(find(&f, r, negative).border_rect.x, 120.0);
    }

    #[test]
    fn row_column_and_dense_auto_placement() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(50.0); 2].into());
            }),
        );
        for _ in 0..3 {
            child(
                &mut t,
                root,
                BoxStyle {
                    height: LengthPctAuto::Px(10.0),
                    ..BoxStyle::default()
                },
            );
        }
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        assert_eq!(info(&f, r).row_sizes.len(), 2);
        let mut t = BoxTree::new();
        let root = grid(&mut t, {
            let mut __style = BoxStyle {
                height: LengthPctAuto::Px(80.0),
                ..BoxStyle::default()
            };
            __style = __style.with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(40.0); 2].into());
            });
            __style.set_grid_auto_flow_column(true);
            __style
        });
        for _ in 0..3 {
            child(&mut t, root, BoxStyle::default());
        }
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        assert_eq!(info(&f, r).col_sizes.len(), 2);
        let dense = dense_case(true);
        let sparse = dense_case(false);
        assert_eq!(dense, (0.0, 0.0));
        assert_eq!(sparse, (100.0, 20.0));
    }
    fn dense_case(dense: bool) -> (f32, f32) {
        let mut t = BoxTree::new();
        let root = grid(&mut t, {
            let mut __style = BoxStyle {
                width: LengthPctAuto::Px(150.0),
                ..BoxStyle::default()
            };
            __style = __style.with_rare_field(|rare| {
                rare.row_gap = LengthPct::Px(10.0);
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(50.0); 3].into());
            });
            __style.set_grid_auto_flow_dense(dense);
            __style
        });
        child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(2), GridLine::Line(3));
                rare.grid.get_or_insert_with(Default::default).row_line =
                    (GridLine::Line(1), GridLine::Line(2));
            }),
        );
        child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Span(2), GridLine::Auto);
            }),
        );
        let last = child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        let rect = find(&f, r, last).border_rect;
        (rect.x, rect.y)
    }

    #[test]
    fn native_subgrid_adopts_parent_tracks_and_gutter() {
        let mut t = BoxTree::new();
        let parent = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(213.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.column_gap = LengthPct::Px(13.0);
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns =
                    GridTrackList::Tracks(vec![TrackSize::Px(80.0), TrackSize::Px(120.0)].into());
            }),
        );
        let (f, r) = layout(&t, parent, &space(800.0, 600.0));
        let p = info(&f, r).clone();
        let mut cs = space(500.0, 300.0);
        cs.set_subgrid_cols(Some(SubgridTracks {
            track_sizes: p.col_sizes.clone(),
            gutter: p.col_gutter,
        }));
        let sub = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(250.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Subgrid;
            }),
        );
        let (f, r) = layout(&t, sub, &cs);
        let g = info(&f, r);
        assert_eq!(g.col_sizes, p.col_sizes);
        assert_eq!(g.col_gutter, 13.0);
        assert_eq!(g.col_positions, vec![0.0, 93.0]);
    }

    #[test]
    fn tall_grid_evicts_far_below_glyphs() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(400.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(400.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(500.0); 10].into());
            }),
        );
        let ids: Vec<BoxId> = (0..10)
            .map(|_| {
                let item = child(&mut t, root, BoxStyle::default());
                text(
                    &mut t,
                    item,
                    "hello world",
                    BoxStyle {
                        font_size: 16.0,
                        ..BoxStyle::default()
                    },
                );
                item
            })
            .collect();
        let (f, r) = layout(&t, root, &banded_space(800.0, 800.0));
        close(find(&f, r, ids[0]).border_rect.y, 0.0);
        close(find(&f, r, ids[9]).border_rect.y, 4500.0);
        assert!(matches!(
            find(&f, r, ids[0]).payload(),
            FragmentPayload::LineRange { .. }
        ));
        assert!(matches!(
            find(&f, r, ids[9]).payload(),
            FragmentPayload::EvictedInline { .. }
        ));
        assert!(!f.glyphs().is_empty());
    }
    #[test]
    fn auto_fill_and_auto_fit_expand_and_collapse_tracks() {
        let minmax =
            || TrackSize::MinMax(Box::new(TrackSize::Px(100.0)), Box::new(TrackSize::Fr(1.0)));
        let mut t = BoxTree::new();
        let fill = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(420.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.column_gap = LengthPct::Px(10.0);
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::AutoRepeat {
                    auto_fit: false,
                    before: vec![].into(),
                    repeated: vec![TrackSize::Px(100.0)].into(),
                    after: vec![].into(),
                };
            }),
        );
        let item = child(&mut t, fill, BoxStyle::default());
        let (f, r) = layout(&t, fill, &space(800.0, 600.0));
        let g = info(&f, r);
        assert_eq!(g.col_sizes.len(), 3);
        close(find(&f, r, item).border_rect.width, 100.0);

        let mut t = BoxTree::new();
        let fit = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(400.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::AutoRepeat {
                    auto_fit: true,
                    before: vec![].into(),
                    repeated: vec![minmax()].into(),
                    after: vec![].into(),
                };
            }),
        );
        let item = child(&mut t, fit, BoxStyle::default());
        let (f, r) = layout(&t, fit, &space(800.0, 600.0));
        let g = info(&f, r);
        assert_eq!(g.col_sizes, vec![400.0, 0.0, 0.0, 0.0]);
        close(find(&f, r, item).border_rect.width, 400.0);
    }

    #[test]
    fn justify_content_center_and_align_content_space_between() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(300.0),
                height: LengthPctAuto::Px(300.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.justify_content = AlignValue::Center;
                rare.align_content = AlignValue::SpaceBetween;
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns =
                    GridTrackList::Tracks(vec![TrackSize::Px(50.0), TrackSize::Px(50.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(50.0), TrackSize::Px(50.0)].into());
            }),
        );
        let first = child(
            &mut t,
            root,
            BoxStyle {
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).row_line =
                    (GridLine::Line(1), GridLine::Line(2));
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(1), GridLine::Line(2));
            }),
        );
        let second = child(
            &mut t,
            root,
            BoxStyle {
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).row_line =
                    (GridLine::Line(2), GridLine::Line(3));
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(1), GridLine::Line(2));
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        let g = info(&f, r);
        close(g.col_positions[0], 100.0);
        close(find(&f, r, first).border_rect.x, 100.0);
        close(find(&f, r, first).border_rect.y, 0.0);
        close(find(&f, r, second).border_rect.y, 250.0);
    }

    #[test]
    fn stretched_grid_item_gives_child_definite_height() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(200.0)].into());
            }),
        );
        let item = child(&mut t, root, BoxStyle::default());
        let inner = child(
            &mut t,
            item,
            BoxStyle {
                height: LengthPctAuto::Percent(1.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, item).border_rect.height, 200.0);
        close(find(&f, r, inner).border_rect.height, 200.0);
    }

    #[test]
    fn relative_offset_shifts_grid_item() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(200.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            }),
        );
        let item = child(
            &mut t,
            root,
            BoxStyle {
                position: PositionKind::Relative,
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.inset = [
                    LengthPctAuto::Px(10.0),
                    LengthPctAuto::Auto,
                    LengthPctAuto::Auto,
                    LengthPctAuto::Px(15.0),
                ];
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, item).border_rect.x, 15.0);
        close(find(&f, r, item).border_rect.y, 10.0);
    }

    fn replaced(t: &mut BoxTree, p: Option<BoxId>, s: BoxStyle, w: f32, h: f32) -> BoxId {
        let sid = t.push_style(s);
        let mid = t.push_meta(crate::box_tree::BoxMetadata {
            natural_width: Some(w),
            natural_height: Some(h),
            ..Default::default()
        });
        let node = crate::box_tree::BoxNode::new(BoxKind::Replaced, None, sid);
        let id = t.alloc_box_with_extra(node, mid);
        if let Some(p) = p {
            t.append_child(p, id);
        }
        id
    }

    #[test]
    fn auto_row_measures_auto_height_item() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            }),
        );
        let item = child(&mut t, root, BoxStyle::default());
        child(
            &mut t,
            item,
            BoxStyle {
                height: LengthPctAuto::Px(30.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(info(&f, r).row_sizes[0], 30.0);
        close(find(&f, r, item).border_rect.height, 30.0);
        close(find(&f, r, root).border_rect.height, 30.0);
    }

    #[test]
    fn percent_height_ignores_indefinite_block_basis() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                height: LengthPctAuto::Percent(0.5),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            }),
        );
        let item = child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Percent(0.5),
                ..BoxStyle::default()
            },
        );
        child(
            &mut t,
            item,
            BoxStyle {
                height: LengthPctAuto::Px(20.0),
                ..BoxStyle::default()
            },
        );
        let mut s = space(800.0, 600.0);
        s.pct_block = None;
        let (f, r) = layout(&t, root, &s);
        close(find(&f, r, root).border_rect.height, 20.0);
    }

    #[test]
    fn content_alignment_controls_auto_track_stretching() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(300.0),
                height: LengthPctAuto::Px(300.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.justify_content = AlignValue::Center;
                rare.align_content = AlignValue::Center;
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Auto].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Auto].into());
            }),
        );
        let item = child(
            &mut t,
            root,
            BoxStyle {
                width: LengthPctAuto::Px(50.0),
                height: LengthPctAuto::Px(50.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        let g = info(&f, r);
        close(g.col_sizes[0], 50.0);
        close(g.row_sizes[0], 50.0);
        close(find(&f, r, item).border_rect.x, 125.0);
        close(find(&f, r, item).border_rect.y, 125.0);

        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(300.0),
                height: LengthPctAuto::Px(300.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Auto].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Auto].into());
            }),
        );
        child(&mut t, root, BoxStyle::default());
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        let g = info(&f, r);
        close(g.col_sizes[0], 300.0);
        close(g.row_sizes[0], 300.0);
    }

    #[test]
    fn auto_repeat_gap_formula_counts_multiple_tracks() {
        let mut t = BoxTree::new();
        let first = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(480.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.column_gap = LengthPct::Px(10.0);
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::AutoRepeat {
                    auto_fit: false,
                    before: vec![TrackSize::Px(50.0)].into(),
                    repeated: vec![TrackSize::Px(100.0)].into(),
                    after: vec![].into(),
                };
            }),
        );
        let (f, r) = layout(&t, first, &space(800.0, 600.0));
        assert_eq!(info(&f, r).col_sizes.len(), 4);

        let mut t = BoxTree::new();
        let second = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(640.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.column_gap = LengthPct::Px(10.0);
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::AutoRepeat {
                    auto_fit: false,
                    before: vec![].into(),
                    repeated: vec![TrackSize::Px(100.0), TrackSize::Px(100.0)].into(),
                    after: vec![].into(),
                };
            }),
        );
        let (f, r) = layout(&t, second, &space(800.0, 600.0));
        assert_eq!(info(&f, r).col_sizes.len(), 4);
    }

    #[test]
    fn item_alignment_subtracts_fixed_margins() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(200.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(200.0)].into());
            }),
        );
        let item = child(
            &mut t,
            root,
            BoxStyle {
                width: LengthPctAuto::Px(50.0),
                height: LengthPctAuto::Px(20.0),
                margin: [
                    LengthPctAuto::Px(0.0),
                    LengthPctAuto::Px(20.0),
                    LengthPctAuto::Px(0.0),
                    LengthPctAuto::Px(10.0),
                ],
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.justify_self = AlignValue::Center;
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, item).border_rect.x, 70.0);
    }

    #[test]
    fn negative_abspos_does_not_shift_grid_items() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(50.0)].into());
            }),
        );
        let normal = child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
        child(
            &mut t,
            root,
            BoxStyle {
                position: PositionKind::Absolute,
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(-3), GridLine::Span(1));
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        assert_eq!(info(&f, r).col_sizes.len(), 1);
        close(find(&f, r, normal).border_rect.x, 0.0);
    }

    #[test]
    fn replaced_item_keeps_intrinsic_size_by_default() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                height: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            }),
        );
        let img = replaced(&mut t, Some(root), BoxStyle::default(), 40.0, 20.0);
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, img).border_rect.width, 40.0);
        close(find(&f, r, img).border_rect.height, 20.0);
    }

    #[test]
    fn min_max_height_clamp_grid_container() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.min_height = LengthPctAuto::Px(200.0);
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            }),
        );
        let item = child(&mut t, root, BoxStyle::default());
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(info(&f, r).row_sizes[0], 200.0);
        close(find(&f, r, item).border_rect.height, 200.0);
        close(find(&f, r, root).border_rect.height, 200.0);

        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.max_height = LengthPctAuto::Px(50.0);
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(40.0), TrackSize::Px(40.0)].into());
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, root).border_rect.height, 50.0);
    }

    #[test]
    fn calc_track_size_resolves_px_and_pct() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(400.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(
                    vec![TrackSize::Calc {
                        px: 20.0,
                        pct: 0.25,
                    }]
                    .into(),
                );
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(info(&f, r).col_sizes[0], 120.0);
    }

    #[test]
    fn block_auto_margins_center_grid_container() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(200.0),
                margin: [
                    LengthPctAuto::Px(0.0),
                    LengthPctAuto::Auto,
                    LengthPctAuto::Px(0.0),
                    LengthPctAuto::Auto,
                ],
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        let margin = find(&f, r, root).margin(&f);
        close(margin.left, 300.0);
        close(margin.right, 300.0);
    }

    #[test]
    fn nested_auto_row_grids_lay_out_in_linear_time() {
        let mut t = BoxTree::new();
        let grid_style = || {
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Auto].into());
            })
        };
        let root = grid(&mut t, grid_style());
        let mut parent = root;
        for _ in 0..24 {
            parent = add_box(&mut t, Some(parent), BoxKind::Grid, grid_style());
        }
        add_box(
            &mut t,
            Some(parent),
            BoxKind::Block,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
        let started = std::time::Instant::now();
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        assert!(
            started.elapsed().as_millis() < 1000,
            "nested grid layout took {:?}",
            started.elapsed()
        );
        assert!(f.get(r).is_some());
        close(find(&f, r, root).border_rect.height, 10.0);
    }

    #[test]
    fn triple_nested_grid_auto_row_height() {
        let mut t = BoxTree::new();
        let grid_style = || {
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Auto].into());
            })
        };
        let g1 = grid(&mut t, grid_style());
        let g2 = add_box(&mut t, Some(g1), BoxKind::Grid, grid_style());
        let g3 = add_box(&mut t, Some(g2), BoxKind::Grid, grid_style());
        let leaf = add_box(
            &mut t,
            Some(g3),
            BoxKind::Block,
            BoxStyle {
                height: LengthPctAuto::Px(50.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, g1, &space(800.0, 600.0));
        close(find(&f, r, g1).border_rect.height, 50.0);
        close(find(&f, r, g2).border_rect.height, 50.0);
        close(find(&f, r, g3).border_rect.height, 50.0);
        close(find(&f, r, leaf).border_rect.height, 50.0);
    }

    #[test]
    fn fixed_row_track_stretches_explicit_width_item_to_track_height() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            }),
        );
        let item = child(
            &mut t,
            root,
            BoxStyle {
                width: LengthPctAuto::Px(50.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, root).border_rect.height, 100.0);
        close(find(&f, r, item).border_rect.height, 100.0);
    }

    #[test]
    fn fixed_row_track_measures_content_height_for_non_stretch_item() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.align_items = AlignValue::Start;
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            }),
        );
        let item = child(&mut t, root, BoxStyle::default());
        child(
            &mut t,
            item,
            BoxStyle {
                height: LengthPctAuto::Px(30.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, item).border_rect.height, 30.0);
    }

    #[test]
    fn fixed_row_track_auto_block_margin_item_uses_content_height() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            }),
        );
        let item = child(
            &mut t,
            root,
            BoxStyle {
                margin: [
                    LengthPctAuto::Auto,
                    LengthPctAuto::Px(0.0),
                    LengthPctAuto::Auto,
                    LengthPctAuto::Px(0.0),
                ],
                ..BoxStyle::default()
            },
        );
        child(
            &mut t,
            item,
            BoxStyle {
                height: LengthPctAuto::Px(30.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, item).border_rect.height, 30.0);
    }

    #[test]
    fn grid_paint_contain_sets_clips_overflow() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                height: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| rare.clips_paint_contain = true),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        assert!(f.get(r).expect("fragment").clips_overflow());
    }

    #[test]
    fn calc_row_track_resolves_against_the_content_height_of_an_auto_grid() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Calc { px: 10.0, pct: 0.5 }].into());
            }),
        );
        child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(40.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(info(&f, r).row_sizes[0], 30.0);
        close(find(&f, r, root).border_rect.height, 40.0);
    }

    #[test]
    fn non_stretch_auto_width_item_lays_out_children_at_item_width() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(200.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(200.0)].into());
            }),
        );
        let item = child(
            &mut t,
            root,
            BoxStyle {
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.justify_self = AlignValue::Start;
            }),
        );
        child(
            &mut t,
            item,
            BoxStyle {
                width: LengthPctAuto::Px(50.0),
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
        let auto_child = child(
            &mut t,
            item,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, item).border_rect.width, 50.0);
        close(find(&f, r, auto_child).border_rect.width, 50.0);
    }

    #[test]
    fn size_tracks_single_span_items_size_auto_columns() {
        let items = vec![
            Item {
                id: BoxId::from_index(0).expect("box"),
                col: Placement {
                    start: None,
                    span: 1,
                },
                row: Placement::default(),
                x: 0,
                y: 0,
                contribution: Contribution {
                    min_i: 10.0,
                    max_i: 10.0,
                    min_b: 0.0,
                    max_b: 0.0,
                    ..Contribution::default()
                },
                skip_cols: false,
                skip_rows: false,
                overflow_line: None,
                inset_i: 0.0,
                extra_b: 0.0,
                frame_b: 0.0,
                frame_i: 0.0,
                inherited_rows: false,
                own_col: None,
                tried: None,
            },
            Item {
                id: BoxId::from_index(0).expect("box"),
                col: Placement {
                    start: None,
                    span: 1,
                },
                row: Placement::default(),
                x: 1,
                y: 0,
                contribution: Contribution {
                    min_i: 10.0,
                    max_i: 10.0,
                    min_b: 0.0,
                    max_b: 0.0,
                    ..Contribution::default()
                },
                skip_cols: false,
                skip_rows: false,
                overflow_line: None,
                inset_i: 0.0,
                extra_b: 0.0,
                frame_b: 0.0,
                frame_i: 0.0,
                inherited_rows: false,
                own_col: None,
                tried: None,
            },
        ];
        let tracks = vec![
            Track::new(&TrackSize::Auto, None, 0),
            Track::new(&TrackSize::Auto, None, 1),
        ];
        let sizes = size_tracks(
            tracks,
            ItemSet {
                items: &items,
                extra: &[],
            },
            Axis::Columns,
            0.0,
            Some(200.0),
            false,
            AlignValue::Normal,
        );
        close(sizes[0], 100.0);
        close(sizes[1], 100.0);
    }

    #[test]
    fn grid_item_ink_overflow_stays_border_local() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(200.0),
                height: LengthPctAuto::Px(50.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0); 2].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(50.0)].into());
            }),
        );
        child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
        let item = child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
        child(
            &mut t,
            item,
            BoxStyle {
                width: LengthPctAuto::Px(200.0),
                height: LengthPctAuto::Px(20.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        let item_ink = find(&f, r, item).ink_overflow(&f);
        assert!((item_ink.x - 0.0).abs() < 1e-3, "ink x={}", item_ink.x);
        assert!(
            (item_ink.width - 200.0).abs() < 1e-3,
            "ink width={}",
            item_ink.width
        );
        let root_ink = find(&f, r, root).ink_overflow(&f);
        assert!(root_ink.width >= 299.0, "root ink width={}", root_ink.width);
    }

    #[test]
    fn row_locked_item_scans_columns_from_zero() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(150.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(50.0); 3].into());
            }),
        );
        child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
        let locked = child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).row_line =
                    (GridLine::Line(2), GridLine::Line(3));
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, locked).border_rect.x, 0.0);
    }

    #[test]
    fn percent_item_height_treats_percent_as_auto_during_track_sizing() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            }),
        );
        let item = child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Percent(0.5),
                ..BoxStyle::default()
            },
        );
        child(
            &mut t,
            item,
            BoxStyle {
                height: LengthPctAuto::Px(30.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(info(&f, r).row_sizes[0], 30.0);
        close(find(&f, r, item).border_rect.height, 15.0);
    }

    #[test]
    fn percent_row_track_resolves_against_the_content_height_of_an_auto_grid() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Percent(0.5)].into());
            }),
        );
        child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(40.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(info(&f, r).row_sizes[0], 20.0);
        close(find(&f, r, root).border_rect.height, 40.0);
    }

    #[test]
    fn relative_percent_insets_resolve_against_grid_area() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(200.0),
                height: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0); 2].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(50.0); 2].into());
            }),
        );
        let item = child(
            &mut t,
            root,
            BoxStyle {
                position: PositionKind::Relative,
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.inset = [
                    LengthPctAuto::Percent(0.1),
                    LengthPctAuto::Auto,
                    LengthPctAuto::Auto,
                    LengthPctAuto::Percent(0.1),
                ];
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        let rect = find(&f, r, item).border_rect;
        close(rect.x, 10.0);
        close(rect.y, 5.0);
    }

    #[test]
    fn stretch_auto_width_definite_height_item_fills_grid_area() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                display: DisplayMode::Grid,
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            }),
        );
        let with_text = child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
        text(&mut t, with_text, "x", BoxStyle::default());
        let empty = child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, with_text).border_rect.width, 100.0);
        close(find(&f, r, with_text).border_rect.height, 10.0);
        close(find(&f, r, empty).border_rect.width, 100.0);
        close(find(&f, r, empty).border_rect.height, 10.0);
    }

    #[test]
    fn detailed_grid_info_is_attached_to_fragment() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(35.0)].into());
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        assert!(matches!(
            f.get(r).unwrap().payload(),
            FragmentPayload::Grid(_)
        ));
        assert_eq!(info(&f, r).col_sizes, vec![35.0]);
    }

    #[test]
    fn percentage_margins_resolve_against_grid_area_width() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            },
        );
        let pct = child(
            &mut t,
            root,
            BoxStyle {
                margin: [LengthPctAuto::Percent(0.5); 4],
                width: LengthPctAuto::Px(25.0),
                height: LengthPctAuto::Px(25.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        let rect = find(&f, r, pct).border_rect;
        close(rect.x, 50.0);
        close(rect.y, 50.0);
        close(find(&f, r, root).border_rect.height, 125.0);

        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            },
        );
        let px = child(
            &mut t,
            root,
            BoxStyle {
                margin: [LengthPctAuto::Px(50.0); 4],
                width: LengthPctAuto::Px(25.0),
                height: LengthPctAuto::Px(25.0),
                ..BoxStyle::default()
            },
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        let rect = find(&f, r, px).border_rect;
        close(rect.x, 50.0);
        close(rect.y, 50.0);
        close(find(&f, r, root).border_rect.height, 125.0);

        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns =
                    GridTrackList::Tracks(vec![TrackSize::Px(40.0), TrackSize::Px(60.0)].into());
            }),
        );
        let first = child(
            &mut t,
            root,
            BoxStyle {
                margin: [LengthPctAuto::Percent(0.1); 4],
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(1), GridLine::Line(2));
            }),
        );
        let second = child(
            &mut t,
            root,
            BoxStyle {
                margin: [LengthPctAuto::Percent(0.1); 4],
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(2), GridLine::Line(3));
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, first).border_rect.x, 4.0);
        close(find(&f, r, second).border_rect.x, 46.0);
    }

    #[test]
    fn orthogonal_inline_baselines_share_a_group_edge() {
        fn item_style(mode: WritingMode, width: f32, border_left: f32) -> BoxStyle {
            BoxStyle {
                writing_mode: mode,
                width: LengthPctAuto::Px(width),
                height: LengthPctAuto::Px(30.0),
                border: [0.0, 0.0, 0.0, border_left],
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).row_line =
                    (GridLine::Line(1), GridLine::Line(2));
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(1), GridLine::Line(2));
            })
        }
        let cases: Vec<(Direction, Vec<BoxStyle>, Vec<f32>)> = vec![
            (
                Direction::Ltr,
                vec![
                    item_style(WritingMode::VerticalRl, 20.0, 0.0),
                    item_style(WritingMode::VerticalRl, 14.0, 0.0),
                ],
                vec![80.0, 80.0],
            ),
            (
                Direction::Rtl,
                vec![
                    item_style(WritingMode::VerticalRl, 20.0, 0.0),
                    item_style(WritingMode::VerticalRl, 14.0, 0.0),
                ],
                vec![80.0, 80.0],
            ),
            (
                Direction::Ltr,
                vec![item_style(WritingMode::VerticalRl, 20.0, 0.0)],
                vec![80.0],
            ),
            (
                Direction::Ltr,
                vec![
                    item_style(WritingMode::VerticalLr, 20.0, 0.0),
                    item_style(WritingMode::VerticalLr, 14.0, 0.0),
                ],
                vec![0.0, 0.0],
            ),
            (
                Direction::Rtl,
                vec![
                    item_style(WritingMode::VerticalRl, 20.0, 0.0),
                    item_style(WritingMode::VerticalLr, 14.0, 0.0),
                ],
                vec![80.0, 0.0],
            ),
            (
                Direction::Ltr,
                vec![
                    item_style(WritingMode::VerticalRl, 20.0, 0.0),
                    item_style(WritingMode::VerticalRl, 14.0, 4.0),
                ],
                vec![80.0, 80.0],
            ),
            (
                Direction::Ltr,
                vec![
                    item_style(WritingMode::HorizontalTb, 20.0, 0.0),
                    item_style(WritingMode::HorizontalTb, 14.0, 0.0),
                ],
                vec![0.0, 0.0],
            ),
        ];
        for (case, (direction, styles, expected)) in cases.into_iter().enumerate() {
            let mut t = BoxTree::new();
            let root = grid(
                &mut t,
                BoxStyle {
                    direction,
                    width: LengthPctAuto::Px(100.0),
                    height: LengthPctAuto::Px(50.0),
                    ..BoxStyle::default()
                }
                .with_rare_field(|rare| {
                    rare.justify_items = AlignValue::Baseline;
                    rare.grid
                        .get_or_insert_with(Default::default)
                        .template_columns =
                        GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                    rare.grid.get_or_insert_with(Default::default).template_rows =
                        GridTrackList::Tracks(vec![TrackSize::Px(50.0)].into());
                }),
            );
            let ids: Vec<BoxId> = styles
                .into_iter()
                .map(|style| child(&mut t, root, style))
                .collect();
            let (f, r) = layout(&t, root, &space(800.0, 600.0));
            for (index, (id, x)) in ids.iter().zip(expected).enumerate() {
                let got = find(&f, r, *id).border_rect.x;
                assert!(
                    (got - x).abs() < 1e-3,
                    "case {case} item {index}: expected {x}, got {got}"
                );
            }
        }
    }

    #[test]
    fn vertical_lr_subgrid_item_joins_parent_row_baseline_group() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.align_items = AlignValue::Baseline;
                rare.justify_items = AlignValue::Start;
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(50.0); 2].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Auto; 2].into());
            }),
        );
        let _first = child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(28.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).row_line =
                    (GridLine::Line(2), GridLine::Line(3));
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(1), GridLine::Line(2));
            }),
        );
        let subgrid = add_box(
            &mut t,
            Some(root),
            BoxKind::Grid,
            BoxStyle {
                writing_mode: WritingMode::VerticalLr,
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.padding = [
                    LengthPct::Px(0.0),
                    LengthPct::Px(0.0),
                    LengthPct::Px(20.0),
                    LengthPct::Px(0.0),
                ];
                rare.align_items = AlignValue::Start;
                rare.justify_items = AlignValue::Baseline;
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Subgrid;
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Auto].into());
                rare.grid.get_or_insert_with(Default::default).row_line =
                    (GridLine::Line(1), GridLine::Line(3));
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(2), GridLine::Line(3));
            }),
        );
        let second = child(
            &mut t,
            subgrid,
            BoxStyle {
                writing_mode: WritingMode::HorizontalTb,
                height: LengthPctAuto::Px(32.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid.get_or_insert_with(Default::default).column_line =
                    (GridLine::Line(2), GridLine::Line(3));
            }),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, second).border_rect.y, 12.0);
    }

    #[test]
    fn subgrid_names_are_owned_by_the_box_tree_and_restored_on_drop() {
        let tree_a = crate::box_tree::BoxTree::new();
        let tree_b = crate::box_tree::BoxTree::new();
        let parent_style = BoxStyle::default();
        let child_style = BoxStyle::default().with_rare_field(|rare| {
            let grid = rare.grid.get_or_insert_with(Default::default);
            grid.template_columns = GridTrackList::Subgrid;
            grid.template_rows = GridTrackList::Subgrid;
        });
        let names = [vec!["a".to_string()], vec!["b".to_string()]];
        let parent = ParentLines {
            style: &parent_style,
            mode: WritingMode::HorizontalTb,
            dir: Direction::Ltr,
            cols: &names,
            rows: &names,
        };
        let lines = Lines {
            col: (0, 1),
            row: (0, 1),
        };
        let id = BoxId::from_index(1).expect("box id");
        let lent = lend_names(tree_a.subgrid_names(), id, &child_style, parent, lines);
        assert!(!tree_a.subgrid_names().borrow().is_empty());
        assert!(tree_b.subgrid_names().borrow().is_empty());
        drop(lent);
        assert!(tree_a.subgrid_names().borrow().is_empty());
    }

    #[test]
    fn auto_repeat_line_names_keep_every_repeated_name() {
        let raw = GridLineNameList {
            auto_repeat: true,
            repeated: vec![(0..10).map(|i| format!("n{i}")).collect()],
            ..GridLineNameList::default()
        };
        let names = expand_line_names(&raw, 1024);
        let total: usize = names.iter().map(Vec::len).sum();
        assert_eq!(total, 10 * 1024);
    }

    #[test]
    fn merge_subgrid_names_keeps_duplicates_for_line_lookup() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        let inherited = vec![names(&["a"]), names(&["b"]), Vec::new()];
        let own = vec![names(&["a"]), names(&["c"]), names(&["a"])];
        let merged = merge_subgrid_names(inherited, own);
        let named = NamedGridLine {
            name: "a".to_string(),
            line_num: 2,
            is_span: false,
        };
        let line = axis_line(
            GridLine::Auto,
            Some(&named),
            &LineIndex::new(&merged),
            4,
            true,
        );
        assert!(
            matches!(line, AxisLine::Line(2)),
            "duplicate on line 0 counts once"
        );
    }

    #[test]
    fn auto_repeat_keeps_each_line_name_group() {
        let thousand = |prefix: &str| {
            (0..1000)
                .map(|i| format!("{prefix}{i}"))
                .collect::<Vec<String>>()
        };
        let raw = GridLineNameList {
            auto_repeat: true,
            repeated: vec![Vec::new(), thousand("n"), thousand("m")],
            after: vec![thousand("a"), vec!["z".to_string()]],
            ..GridLineNameList::default()
        };
        let names = expand_line_names(&raw, 1);
        assert_eq!(names.len(), 4, "one group per line is kept");
        let total: usize = names.iter().map(Vec::len).sum();
        assert_eq!(total, 3001);
    }

    #[test]
    fn auto_placed_rows_are_not_capped() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(10.0)].into());
            }),
        );
        let mut last = root;
        for _ in 0..3000 {
            last = child(
                &mut t,
                root,
                BoxStyle {
                    height: LengthPctAuto::Px(10.0),
                    ..BoxStyle::default()
                },
            );
        }
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        close(find(&f, r, root).border_rect.height, 30000.0);
        close(find(&f, r, last).border_rect.y, 29990.0);
    }

    #[test]
    fn occupancy_marks_beyond_32_bit_bitmap_size() {
        let mut occ = Occupancy {
            spans: Vec::new(),
            rows: 10_000,
            cols: 27_500_000,
        };
        occ.mark(10_000, 27_500_000, 1, 1);
        let is_free = |at, size| occ.blocked(at, size).next().is_none();
        assert!(!is_free((10_000, 27_500_000), (1, 1)));
        assert!(is_free((10_000, 27_500_001), (1, 1)));
        assert!(is_free((10_000, 27_499_999), (1, 1)));
        assert!(is_free((9_999, 27_500_000), (1, 1)));
        assert!(is_free((10_000, 27_500_000), (1, 0)));
        assert_eq!(occ.rows, 10_001);
        assert_eq!(occ.cols, 27_500_001);
    }

    #[test]
    fn a_slot_search_finds_the_first_free_slot() {
        let mut state = 7_u64;
        let mut next = |below: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) as usize % below
        };
        for _ in 0..20_000 {
            let mut occ = Occupancy {
                spans: Vec::new(),
                rows: 0,
                cols: 0,
            };
            let mut taken = [[false; 40]; 40];
            for _ in 0..next(14) {
                let (r, c, rs, cs) = (next(6), next(6), next(4) + 1, next(4) + 1);
                occ.mark(r, c, rs, cs);
                for row in &mut taken[r..r + rs] {
                    row[c..c + cs].fill(true);
                }
            }
            let (rs, cs, column_flow) = (next(4) + 1, next(4) + 1, next(2) == 0);
            let start = (next(6), next(6));
            let minor = next(12) + 1;
            let is_free = |&(r, c): &(usize, usize)| {
                taken[r..r + rs]
                    .iter()
                    .all(|row| !row[c..c + cs].contains(&true))
            };
            let (fixed_row, fixed_column, expected) = match next(3) {
                0 => {
                    let found = (start.1..20).map(|c| (start.0, c)).find(is_free);
                    (Some(start.0), None, found)
                }
                1 => {
                    let found = (start.0..20).map(|r| (r, start.1)).find(is_free);
                    (None, Some(start.1), found)
                }
                _ => {
                    let (major, along, span) = if column_flow {
                        (start.1, start.0, rs)
                    } else {
                        (start.0, start.1, cs)
                    };
                    let last = minor.saturating_sub(span);
                    let slots = (major..20).flat_map(|line| {
                        let first = if line == major { along.min(last) } else { 0 };
                        (first..=last).map(move |at| (line, at))
                    });
                    let found = slots
                        .map(|(line, at)| if column_flow { (at, line) } else { (line, at) })
                        .find(is_free);
                    (None, None, found)
                }
            };
            let search = SlotSearch {
                fixed_row,
                fixed_column,
                row_span: rs,
                column_span: cs,
                column_flow,
                start,
                origin: (0, 0),
                minor,
            };
            assert_eq!(find_slot(&occ, search), expected);
        }
    }

    #[test]
    fn a_tall_item_is_passed_in_one_step() {
        let mut occ = Occupancy {
            spans: Vec::new(),
            rows: 0,
            cols: 0,
        };
        for index in 0..200 {
            let search = SlotSearch {
                fixed_row: None,
                fixed_column: None,
                row_span: MAX_GRID_LINE,
                column_span: 1,
                column_flow: false,
                start: (0, 0),
                origin: (0, 0),
                minor: 1,
            };
            let slot = find_slot(&occ, search);
            assert_eq!(slot, Some((index * MAX_GRID_LINE, 0)));
            occ.mark(index * MAX_GRID_LINE, 0, MAX_GRID_LINE, 1);
        }
    }

    #[test]
    fn named_line_occurrence_and_named_span_place_items() {
        let mut t = BoxTree::new();
        let named = |line_num: i16, is_span: bool| NamedGridLine {
            name: "a".to_string(),
            line_num,
            is_span,
        };
        let root = grid(
            &mut t,
            BoxStyle {
                width: LengthPctAuto::Px(200.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                let grid = rare.grid.get_or_insert_with(Default::default);
                grid.template_columns = GridTrackList::Tracks(vec![TrackSize::Px(40.0); 5].into());
                grid.template_rows = GridTrackList::Tracks(vec![TrackSize::Px(20.0)].into());
                let mut before = vec![Vec::new(); 6];
                before[0].push("a".to_string());
                before[2].push("a".to_string());
                before[4].push("a".to_string());
                grid.col_names = GridLineNameList {
                    before,
                    ..GridLineNameList::default()
                };
            }),
        );
        let item = |t: &mut BoxTree,
                    start: Option<NamedGridLine>,
                    end: Option<NamedGridLine>,
                    line: (GridLine, GridLine)| {
            child(
                t,
                root,
                BoxStyle::default().with_rare_field(|rare| {
                    let grid = rare.grid.get_or_insert_with(Default::default);
                    grid.column_line = line;
                    grid.col_start = start;
                    grid.col_end = end;
                    grid.row_line = (GridLine::Line(1), GridLine::Line(2));
                }),
            )
        };
        let third = item(
            &mut t,
            Some(named(3, false)),
            None,
            (GridLine::Auto, GridLine::Auto),
        );
        let last = item(
            &mut t,
            Some(named(-1, false)),
            None,
            (GridLine::Auto, GridLine::Auto),
        );
        let forward = item(
            &mut t,
            None,
            Some(named(2, true)),
            (GridLine::Line(1), GridLine::Auto),
        );
        let backward = item(
            &mut t,
            Some(named(2, true)),
            Some(named(-1, false)),
            (GridLine::Auto, GridLine::Auto),
        );
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        for (id, x, width) in [(third, 160.0, 40.0), (last, 160.0, 40.0)] {
            close(find(&f, r, id).border_rect.x, x);
            close(find(&f, r, id).border_rect.width, width);
        }
        for (id, x, width) in [(forward, 0.0, 160.0), (backward, 0.0, 160.0)] {
            close(find(&f, r, id).border_rect.x, x);
            close(find(&f, r, id).border_rect.width, width);
        }
    }
}
