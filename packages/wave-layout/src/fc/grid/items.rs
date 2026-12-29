// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collecting grid items, probing orthogonal ones and inherited subgrid state.

use std::cell::RefCell;

use rustc_hash::FxHashMap;

use crate::context::{ConstraintSpace, SubgridTracks};
use crate::fc::{is_out_of_flow as is_oof, LayoutCtx};
use crate::geometry::LogicalSize;
use crate::sort::{ordered_i32, sort_keyed};
use crate::style_extract::{BoxStyle, GridTrackList};
use crate::BoxId;
use super::{
    add, clamp_to_subgrid, contribution, edges, is_subgrid_in, lend_names, logical, map_axis,
    merge_subgrid_names, resolve_axis, row_span_basis, Axis, Contribution, Item, LineIndex, Lines,
    ParentLines,
};

pub(super) fn collect(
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
pub(super) fn probe_orthogonal_item(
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

pub(super) fn probe_orthogonal_block(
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
pub(super) fn merge_inherited_names(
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
pub(super) fn row_subgrid_space(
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
