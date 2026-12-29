// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::box_tree::BoxTree;

#[derive(Clone, Copy)]
struct AxisMap {
    root: Axis,
    start: usize,
    span: usize,
    reversed: bool,
}

impl AxisMap {
    fn range(&self, local_start: usize, local_span: usize) -> (usize, usize) {
        let total = self.span.max(1);
        let span = local_span.clamp(1, total);
        let start = local_start.min(total.saturating_sub(span));
        let root_start = if self.reversed {
            self.start + total - start - span
        } else {
            self.start + start
        };
        (root_start, span)
    }

    fn edge(&self, start_edge: bool) -> usize {
        let high = self.reversed == start_edge;
        if high {
            self.start + self.span.max(1) - 1
        } else {
            self.start
        }
    }
}

#[derive(Clone, Copy)]
struct Area {
    x: usize,
    y: usize,
    col_span: usize,
    row_span: usize,
}

pub(super) struct RootTracks<'a> {
    pub(super) space: &'a ConstraintSpace,
    pub(super) fixed_rows: &'a [Option<f32>],
    pub(super) gap_c: f32,
    pub(super) gap_r: f32,
}

pub(super) struct RootGrid<'a> {
    pub(super) id: BoxId,
    pub(super) style: &'a BoxStyle,
    pub(super) cols: usize,
    pub(super) rows: usize,
    pub(super) col_names: &'a [Vec<String>],
    pub(super) row_names: &'a [Vec<String>],
    pub(super) tracks: RootTracks<'a>,
}

#[derive(Clone, Copy)]
struct EdgeInset {
    start_track: usize,
    end_track: usize,
    start: f32,
    end: f32,
    /// Room that items leave at a line inside the subgrid, because its gap is not the outer one.
    gap: f32,
}

struct SubgridFrame {
    id: BoxId,
    map_c: Option<AxisMap>,
    map_r: Option<AxisMap>,
    col_names: Vec<Vec<String>>,
    row_names: Vec<Vec<String>>,
    nc: usize,
    nr: usize,
    row_sizes: Option<Vec<f32>>,
    mode: WritingMode,
    dir: Direction,
    align_items: AlignValue,
    gap_c: f32,
    gap_r: f32,
    subgrid_cols: bool,
    subgrid_rows: bool,
    col_edge: Option<EdgeInset>,
    ancestors: Vec<EdgeInset>,
    row_edge: Option<EdgeInset>,
    ancestors_r: Vec<EdgeInset>,
    root_col_range: Option<(usize, usize)>,
    root_row_range: Option<(usize, usize)>,
}

struct ChildAxes {
    pc: Axis,
    pr: Axis,
    parent_map_c: Option<AxisMap>,
    parent_map_r: Option<AxisMap>,
    pc_start: usize,
    pc_span: usize,
    pr_start: usize,
    pr_span: usize,
    box_map_c: Option<AxisMap>,
    box_map_r: Option<AxisMap>,
    child_sub_c: bool,
    child_sub_r: bool,
    rev_c: bool,
    rev_r: bool,
    child_map_c: Option<AxisMap>,
    child_map_r: Option<AxisMap>,
    skip_cols: bool,
    skip_rows: bool,
}

fn physical_axis(mode: WritingMode, axis: Axis) -> Axis {
    if mode.is_vertical() {
        match axis {
            Axis::Columns => Axis::Rows,
            Axis::Rows => Axis::Columns,
        }
    } else {
        axis
    }
}

fn axis_starts_high(mode: WritingMode, dir: Direction, axis: Axis) -> bool {
    if physical_axis(mode, axis) == Axis::Rows {
        return mode.is_vertical() && dir == Direction::Rtl;
    }
    if mode.is_vertical() {
        mode.starts_right()
    } else {
        dir == Direction::Rtl
    }
}

pub(super) fn map_axis(
    parent_mode: WritingMode,
    parent_dir: Direction,
    child_mode: WritingMode,
    child_dir: Direction,
    child_axis: Axis,
) -> (Axis, bool) {
    let phys = physical_axis(child_mode, child_axis);
    let parent_axis = if physical_axis(parent_mode, Axis::Columns) == phys {
        Axis::Columns
    } else {
        Axis::Rows
    };
    let reversed = axis_starts_high(child_mode, child_dir, child_axis)
        != axis_starts_high(parent_mode, parent_dir, parent_axis);
    (parent_axis, reversed)
}

pub(super) fn synthetic_id() -> BoxId {
    BoxId::from_index(u32::MAX - 1).expect("box")
}

fn gap_delta(gap: f32, normal: bool, parent_gap: f32) -> f32 {
    if normal {
        0.0
    } else {
        (gap - parent_gap) * 0.5
    }
}

fn edge_item(id: BoxId, map: AxisMap, track: usize, value: f32) -> Item {
    let mut contribution = Contribution::default();
    let (skip_cols, skip_rows) = if map.root == Axis::Columns {
        contribution.min_i = value;
        contribution.max_i = value;
        (false, true)
    } else {
        contribution.min_b = value;
        contribution.max_b = value;
        (true, false)
    };
    Item {
        id,
        col: Placement {
            start: Some(if map.root == Axis::Columns {
                track as isize
            } else {
                0
            }),
            span: 1,
        },
        row: Placement {
            start: Some(if map.root == Axis::Rows {
                track as isize
            } else {
                0
            }),
            span: 1,
        },
        x: if map.root == Axis::Columns { track } else { 0 },
        y: if map.root == Axis::Rows { track } else { 0 },
        contribution,
        skip_cols,
        skip_rows,
        overflow_line: None,
        inset_i: 0.0,
        extra_b: 0.0,
        frame_b: 0.0,
        frame_i: 0.0,
        inherited_rows: false,
        own_col: None,
        tried: None,
    }
}

/// The edge tracks of a subgrid hold its own insets and those of the subgrids around it that end
/// at the same edge, even when it has no items there.
fn push_edge_insets(
    out: &mut Vec<Item>,
    map: AxisMap,
    ancestors: &[EdgeInset],
    own: Option<EdgeInset>,
) {
    let Some(edge) = own else {
        return;
    };
    let id = synthetic_id();
    for track in [edge.start_track, edge.end_track] {
        let mut inset = insets_within(ancestors.iter().chain(own.iter()), track, 1);
        let reversed = edge.end_track < edge.start_track;
        if track == edge.start_track {
            inset += gap_at(ancestors.iter(), track + usize::from(reversed));
        }
        if track == edge.end_track {
            inset += gap_at(ancestors.iter(), track + usize::from(!reversed));
        }
        if inset != 0.0 {
            out.push(edge_item(id, map, track, inset));
        }
        if edge.start_track == edge.end_track {
            break;
        }
    }
}

fn frame_insets(style: &BoxStyle, mode: WritingMode, dir: Direction) -> ((f32, f32), (f32, f32)) {
    let p = style.padding().map(|v| v.resolve_or_zero(None).max(0.0));
    let b = style.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(style.margin, None, mode, dir);
    let inline = (
        pb.inline_start + m.inline_start.unwrap_or(0.0),
        pb.inline_end + m.inline_end.unwrap_or(0.0),
    );
    let block = (
        pb.block_start + m.block_start.unwrap_or(0.0),
        pb.block_end + m.block_end.unwrap_or(0.0),
    );
    (inline, block)
}

fn add_frame_insets(frame: &SubgridFrame, out: &mut Vec<Item>) {
    for map in [frame.map_c, frame.map_r].into_iter().flatten() {
        let (ancestors, edge) = match map.root {
            Axis::Columns => (&frame.ancestors, frame.col_edge),
            Axis::Rows => (&frame.ancestors_r, frame.row_edge),
        };
        push_edge_insets(out, map, ancestors, edge);
    }
}

fn root_axis_edge(
    map_c: Option<AxisMap>,
    map_r: Option<AxisMap>,
    insets_i: (f32, f32),
    insets_b: (f32, f32),
    gaps: (f32, f32),
    root: Axis,
) -> Option<EdgeInset> {
    let (map, insets, gap) = match (map_c, map_r) {
        (Some(m), _) if m.root == root => (m, insets_i, gaps.0),
        (_, Some(m)) if m.root == root => (m, insets_b, gaps.1),
        _ => return None,
    };
    if insets.0 == 0.0 && insets.1 == 0.0 && gap == 0.0 {
        return None;
    }
    Some(EdgeInset {
        start_track: map.edge(true),
        end_track: map.edge(false),
        start: insets.0,
        end: insets.1,
        gap,
    })
}

fn root_range(
    map_c: Option<AxisMap>,
    map_r: Option<AxisMap>,
    root: Axis,
) -> Option<(usize, usize)> {
    let map = match (map_c, map_r) {
        (Some(m), _) if m.root == root => m,
        (_, Some(m)) if m.root == root => m,
        _ => return None,
    };
    Some((map.start, map.span))
}

fn map_child_axes(frame: &SubgridFrame, child_style: &BoxStyle, area: Area) -> ChildAxes {
    let child_mode = child_style.writing_mode;
    let child_dir = child_style.direction;
    let child_sub_c = is_subgrid_in(child_style, Axis::Columns);
    let child_sub_r = is_subgrid_in(child_style, Axis::Rows);
    let (pc, rev_c) = map_axis(frame.mode, frame.dir, child_mode, child_dir, Axis::Columns);
    let (pr, rev_r) = map_axis(frame.mode, frame.dir, child_mode, child_dir, Axis::Rows);
    let parent_map_c = if pc == Axis::Columns {
        frame.map_c
    } else {
        frame.map_r
    };
    let parent_map_r = if pr == Axis::Columns {
        frame.map_c
    } else {
        frame.map_r
    };
    let (pc_start, pc_span) = if pc == Axis::Columns {
        (area.x, area.col_span)
    } else {
        (area.y, area.row_span)
    };
    let (pr_start, pr_span) = if pr == Axis::Columns {
        (area.x, area.col_span)
    } else {
        (area.y, area.row_span)
    };
    let box_map_c = parent_map_c.map(|m| {
        let (rs, rspan) = m.range(pc_start, pc_span);
        AxisMap {
            root: m.root,
            start: rs,
            span: rspan,
            reversed: m.reversed ^ rev_c,
        }
    });
    let box_map_r = parent_map_r.map(|m| {
        let (rs, rspan) = m.range(pr_start, pr_span);
        AxisMap {
            root: m.root,
            start: rs,
            span: rspan,
            reversed: m.reversed ^ rev_r,
        }
    });
    let child_map_c = if child_sub_c { box_map_c } else { None };
    let child_map_r = if child_sub_r { box_map_r } else { None };
    let mut skip_cols = false;
    let mut skip_rows = false;
    if child_sub_c {
        if let Some(map) = parent_map_c {
            match map.root {
                Axis::Columns => skip_cols = true,
                Axis::Rows => skip_rows = true,
            }
        }
    }
    if child_sub_r {
        if let Some(map) = parent_map_r {
            match map.root {
                Axis::Columns => skip_cols = true,
                Axis::Rows => skip_rows = true,
            }
        }
    }
    ChildAxes {
        pc,
        pr,
        parent_map_c,
        parent_map_r,
        pc_start,
        pc_span,
        pr_start,
        pr_span,
        box_map_c,
        box_map_r,
        child_sub_c,
        child_sub_r,
        rev_c,
        rev_r,
        child_map_c,
        child_map_r,
        skip_cols,
        skip_rows,
    }
}

fn child_names(
    style: &BoxStyle,
    parent_style: &BoxStyle,
    axis: Axis,
    parent_axis: Axis,
    subgrid: bool,
    parent_names: &[Vec<String>],
    parent_start: usize,
    parent_span: usize,
    reversed: bool,
    gap: f32,
) -> Vec<Vec<String>> {
    if subgrid {
        let mut inherited = slice_line_names(
            parent_names,
            parent_style,
            parent_axis,
            parent_start,
            parent_span,
        );
        if reversed {
            inherited.reverse();
        }
        merge_subgrid_names(inherited, subgrid_line_names(style, axis, parent_span))
    } else {
        let list = match axis {
            Axis::Columns => style.grid_template_columns(),
            Axis::Rows => style.grid_template_rows(),
        };
        let len = expanded_tracks(list, None, None, None, gap).len();
        let auto = auto_repeat_iterations(style, axis, len);
        axis_line_names(style, axis, len, auto)
    }
}

fn build_child_frame(
    child_id: BoxId,
    child_style: &BoxStyle,
    parent_style: &BoxStyle,
    parent: &SubgridFrame,
    axes: &ChildAxes,
) -> Option<SubgridFrame> {
    if axes.child_map_c.is_none() && axes.child_map_r.is_none() {
        return None;
    }
    let mode = child_style.writing_mode;
    let dir = child_style.direction;
    let gap_c = child_style.column_gap().resolve(0.0).max(0.0);
    let gap_r = child_style.row_gap().resolve(0.0).max(0.0);
    let effective_gap_c = if child_style.column_gap_normal() {
        parent.gap_c
    } else {
        gap_c
    };
    let effective_gap_r = if child_style.row_gap_normal() {
        parent.gap_r
    } else {
        gap_r
    };
    let subgrid_cols = axes.child_sub_c;
    let subgrid_rows = axes.child_sub_r;
    let col_parent_names = if axes.pc == Axis::Columns {
        &parent.col_names
    } else {
        &parent.row_names
    };
    let row_parent_names = if axes.pr == Axis::Columns {
        &parent.col_names
    } else {
        &parent.row_names
    };
    let col_names = child_names(
        child_style,
        parent_style,
        Axis::Columns,
        axes.pc,
        subgrid_cols,
        col_parent_names,
        axes.pc_start,
        axes.pc_span,
        axes.rev_c,
        gap_c,
    );
    let row_names = child_names(
        child_style,
        parent_style,
        Axis::Rows,
        axes.pr,
        subgrid_rows,
        row_parent_names,
        axes.pr_start,
        axes.pr_span,
        axes.rev_r,
        gap_r,
    );
    let nc = if subgrid_cols {
        axes.pc_span.max(1)
    } else {
        track_count(
            child_style.grid_template_columns(),
            None,
            None,
            None,
            None,
            gap_c,
        )
        .max(area_extent(child_style, Axis::Columns))
        .max(1)
    };
    let nr = if subgrid_rows {
        axes.pr_span.max(1)
    } else {
        track_count(
            child_style.grid_template_rows(),
            None,
            None,
            None,
            None,
            gap_r,
        )
        .max(area_extent(child_style, Axis::Rows))
        .max(1)
    };
    let parent_row_span = if axes.pr == Axis::Rows {
        parent.row_sizes.as_ref().and_then(|sizes| {
            let start = axes.pr_start;
            let end = start.saturating_add(axes.pr_span).min(sizes.len());
            (start < end).then(|| {
                sizes[start..end].iter().sum::<f32>() + parent.gap_r * (end - start - 1) as f32
            })
        })
    } else {
        None
    };
    let child_pb = logical(
        add(
            child_style
                .padding()
                .map(|v| v.resolve_or_zero(None).max(0.0)),
            child_style.border.map(|v| v.max(0.0)),
        ),
        mode,
        dir,
    );
    let child_inset_b = child_pb.block_start + child_pb.block_end;
    let explicit_block = axis_value(child_style, mode, Axis::Rows)
        .resolve(None)
        .filter(|v| v.is_finite())
        .map(|v| content_size(child_style, v.max(0.0), child_inset_b));
    let row_sizes = if subgrid_rows {
        if axes.pr == Axis::Rows {
            parent.row_sizes.as_ref().map(|sizes| {
                let start = axes.pr_start;
                let end = start.saturating_add(axes.pr_span).min(sizes.len());
                if start < end {
                    sizes[start..end].to_vec()
                } else {
                    Vec::new()
                }
            })
        } else {
            None
        }
    } else {
        let defs = expanded_tracks(child_style.grid_template_rows(), None, None, None, gap_r);
        definite_row_sizes(&defs, nr, gap_r, explicit_block.or(parent_row_span))
    };
    let (insets_i, insets_b) = frame_insets(child_style, mode, dir);
    let gap_i = gap_delta(gap_c, child_style.column_gap_normal(), parent.gap_c);
    let gap_b = gap_delta(gap_r, child_style.row_gap_normal(), parent.gap_r);
    let gaps = (
        if subgrid_cols { gap_i } else { 0.0 },
        if subgrid_rows { gap_b } else { 0.0 },
    );
    let col_edge = root_axis_edge(
        axes.box_map_c,
        axes.box_map_r,
        insets_i,
        insets_b,
        gaps,
        Axis::Columns,
    );
    let row_edge = root_axis_edge(
        axes.box_map_c,
        axes.box_map_r,
        insets_i,
        insets_b,
        gaps,
        Axis::Rows,
    );
    let root_col_range = root_range(axes.box_map_c, axes.box_map_r, Axis::Columns);
    let root_row_range = root_range(axes.box_map_c, axes.box_map_r, Axis::Rows);
    let mut ancestors = parent.ancestors.clone();
    if let Some(edge) = parent.col_edge {
        ancestors.push(edge);
    }
    let mut ancestors_r = parent.ancestors_r.clone();
    if let Some(edge) = parent.row_edge {
        ancestors_r.push(edge);
    }
    Some(SubgridFrame {
        id: child_id,
        map_c: axes.child_map_c,
        map_r: axes.child_map_r,
        col_names,
        row_names,
        nc,
        nr,
        row_sizes,
        mode,
        dir,
        align_items: child_style.align_items(),
        gap_c: effective_gap_c,
        gap_r: effective_gap_r,
        subgrid_cols,
        subgrid_rows,
        col_edge,
        ancestors,
        row_edge,
        ancestors_r,
        root_col_range,
        root_row_range,
    })
}

/// Insets of the subgrids that start or end inside the given tracks.
fn insets_within<'e>(
    edges: impl Iterator<Item = &'e EdgeInset>,
    root_start: usize,
    root_span: usize,
) -> f32 {
    let tracks = root_start..root_start.saturating_add(root_span);
    edges
        .map(|edge| {
            let start = tracks.contains(&edge.start_track).then_some(edge.start);
            let end = tracks.contains(&edge.end_track).then_some(edge.end);
            start.unwrap_or(0.0) + end.unwrap_or(0.0)
        })
        .sum()
}

/// Room at a grid line for the gaps of every subgrid that has the line inside it.
fn gap_at<'e>(edges: impl Iterator<Item = &'e EdgeInset>, line: usize) -> f32 {
    edges
        .filter(|edge| {
            let first = edge.start_track.min(edge.end_track);
            first < line && line <= edge.start_track.max(edge.end_track)
        })
        .map(|edge| edge.gap)
        .sum()
}

/// Room around an item in the given tracks for the insets and gaps of the subgrids it is in.
fn item_inset(
    ancestors: &[EdgeInset],
    own: Option<EdgeInset>,
    root_start: usize,
    root_span: usize,
) -> f32 {
    let edges = || ancestors.iter().chain(own.iter());
    insets_within(edges(), root_start, root_span)
        + gap_at(edges(), root_start)
        + gap_at(edges(), root_start.saturating_add(root_span))
}

fn item_inset_i(frame: &SubgridFrame, root_x: usize, root_col_span: usize) -> f32 {
    item_inset(&frame.ancestors, frame.col_edge, root_x, root_col_span)
}

fn item_inset_b(frame: &SubgridFrame, root_y: usize, root_row_span: usize) -> f32 {
    item_inset(&frame.ancestors_r, frame.row_edge, root_y, root_row_span)
}

fn item_inset_b_start(frame: &SubgridFrame, root_y: usize, root_row_span: usize) -> f32 {
    let end = root_y.saturating_add(root_row_span);
    let edges = || frame.ancestors_r.iter().chain(frame.row_edge.iter());
    let insets: f32 = edges()
        .filter(|edge| edge.start_track >= root_y && edge.start_track < end)
        .map(|edge| edge.start)
        .sum();
    insets + gap_at(edges(), root_y)
}

fn build_contribution_item(
    ctx: &mut LayoutCtx<'_>,
    child_id: BoxId,
    child_style: &BoxStyle,
    parent_style: &BoxStyle,
    frame: &SubgridFrame,
    axes: &ChildAxes,
    area: Area,
    root: &RootTracks<'_>,
) -> Option<Item> {
    let block_basis = match frame.map_r {
        Some(m) => {
            if m.root == Axis::Rows {
                let (rs, rspan) = m.range(area.y, area.row_span);
                row_span_basis(root.fixed_rows, rs, rspan, root.gap_r)
            } else {
                None
            }
        }
        None => frame.row_sizes.as_ref().and_then(|sizes| {
            let start = area.y;
            let end = start.saturating_add(area.row_span).min(sizes.len());
            (start < end).then(|| {
                sizes[start..end].iter().sum::<f32>() + frame.gap_r * (end - start - 1) as f32
            })
        }),
    };
    let measure_block = axes.parent_map_r.is_some_and(|m| m.root == Axis::Columns);
    let lines = ParentLines {
        style: parent_style,
        mode: frame.mode,
        dir: frame.dir,
        cols: &frame.col_names,
        rows: &frame.row_names,
    };
    let covered = Lines {
        col: (area.x, area.col_span),
        row: (area.y, area.row_span),
    };
    let gaps = (frame.gap_c, frame.gap_r);
    let names = lend_names(
        ctx.boxes.subgrid_names(),
        child_id,
        child_style,
        lines,
        covered,
    );
    let space = unsized_tracks(child_style, lines, covered, gaps, root.space);
    let c = contribution(
        ctx,
        child_id,
        child_style,
        &space,
        frame.mode,
        frame.dir,
        frame.align_items,
        block_basis,
        measure_block,
    );
    drop(names);
    let own_content = (c.min_i, c.max_i);
    let mut contribution = Contribution::default();
    let mut root_x = frame.root_col_range.map_or(0, |(start, _)| start);
    let mut root_col_span = frame.root_col_range.map_or(1, |(_, span)| span);
    let mut root_y = frame.root_row_range.map_or(0, |(start, _)| start);
    let mut root_row_span = frame.root_row_range.map_or(1, |(_, span)| span);
    let mut has_col = false;
    let mut has_row = false;
    for axis in [Axis::Columns, Axis::Rows] {
        let (parent_axis, parent_map, local_start, local_span, child_is_sub) =
            if axis == Axis::Columns {
                (
                    axes.pc,
                    axes.parent_map_c,
                    axes.pc_start,
                    axes.pc_span,
                    axes.child_sub_c,
                )
            } else {
                (
                    axes.pr,
                    axes.parent_map_r,
                    axes.pr_start,
                    axes.pr_span,
                    axes.child_sub_r,
                )
            };
        let Some(map) = parent_map else {
            continue;
        };
        let (rs, rspan) = map.range(local_start, local_span);
        if map.root == Axis::Columns {
            root_x = rs;
            root_col_span = rspan;
        } else {
            root_y = rs;
            root_row_span = rspan;
        }
        if child_is_sub {
            continue;
        }
        let (min, max, zero, auto) = if parent_axis == Axis::Columns {
            (c.min_i, c.max_i, c.zero_min_i, c.inline_auto)
        } else {
            (c.min_b, c.max_b, c.zero_min_b, c.block_auto)
        };
        if map.root == Axis::Columns {
            contribution.min_i = min;
            contribution.max_i = max;
            contribution.zero_min_i = zero;
            contribution.inline_auto = auto;
            has_col = true;
        } else {
            contribution.min_b = min;
            contribution.max_b = max;
            contribution.zero_min_b = zero;
            contribution.block_auto = auto;
            has_row = true;
        }
    }
    if !has_col && !has_row {
        return None;
    }
    let inset_i = item_inset_i(frame, root_x, root_col_span);
    if has_col {
        contribution.min_i = (contribution.min_i + inset_i).max(0.0);
        contribution.max_i = (contribution.max_i + inset_i).max(0.0);
        contribution.zero_min_i = contribution.zero_min_i.map(|v| (v + inset_i).max(0.0));
    }
    let inset_b = item_inset_b(frame, root_y, root_row_span);
    if has_row {
        contribution.min_b = (contribution.min_b + inset_b).max(0.0);
        contribution.max_b = (contribution.max_b + inset_b).max(0.0);
        contribution.zero_min_b = contribution.zero_min_b.map(|v| (v + inset_b).max(0.0));
    }
    let of_rows = |value: f32| if has_row { value } else { 0.0 };
    let list = parent_style.grid_template_columns();
    let has_own_columns = !has_col
        && axes.parent_map_c.is_none()
        && !matches!(list, GridTrackList::Subgrid)
        && frame.mode.is_vertical() == root.space.writing_mode.is_vertical();
    let own_col = has_own_columns.then(|| {
        let available = (root.space.available.inline - inset_i).max(0.0);
        let tracks = expanded_tracks(list, Some(available), None, None, frame.gap_c);
        let track = tracks.get(area.x).cloned().unwrap_or(TrackSize::Auto);
        OwnColumn {
            track,
            content: own_content,
        }
    });
    Some(Item {
        id: child_id,
        col: Placement {
            start: Some(root_x as isize),
            span: root_col_span,
        },
        row: Placement {
            start: Some(root_y as isize),
            span: root_row_span,
        },
        x: root_x,
        y: root_y,
        contribution,
        skip_cols: !has_col,
        skip_rows: !has_row,
        overflow_line: None,
        inset_i,
        extra_b: of_rows(inset_b),
        frame_b: of_rows(item_inset_b_start(frame, root_y, root_row_span)),
        frame_i: if has_col { inset_i } else { 0.0 },
        inherited_rows: frame.subgrid_rows,
        own_col,
        tried: None,
    })
}

fn collect_frame_items(frame: &SubgridFrame, frame_style: &BoxStyle, boxes: &BoxTree) -> Vec<Item> {
    let col_index = LineIndex::new(&frame.col_names);
    let row_index = LineIndex::new(&frame.row_names);
    let mut raw: Vec<(i32, usize, Item)> = Vec::new();
    for (index, child_id) in boxes.children(frame.id).enumerate() {
        let Some(child_node) = boxes.get(child_id) else {
            continue;
        };
        let child_style = boxes.style_by_id(child_node.style_id);
        if is_oof(child_style) {
            continue;
        }
        let mut col = resolve_axis(
            child_style.grid_column(),
            child_style.grid_rare(),
            Axis::Columns,
            &col_index,
            frame.nc,
        );
        let mut row = resolve_axis(
            child_style.grid_row(),
            child_style.grid_rare(),
            Axis::Rows,
            &row_index,
            frame.nr,
        );
        let col_unclamped = col.start;
        let row_unclamped = row.start;
        if frame.subgrid_cols {
            col = clamp_to_subgrid(col, frame.nc);
        }
        if frame.subgrid_rows {
            row = clamp_to_subgrid(row, frame.nr);
        }
        let flow_line = if frame_style.grid_auto_flow_column() {
            if frame.subgrid_cols {
                col_unclamped
            } else {
                None
            }
        } else if frame.subgrid_rows {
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
        raw.push((
            child_style.order(),
            index,
            Item {
                id: child_id,
                col,
                row,
                x: 0,
                y: 0,
                contribution: Contribution::default(),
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
            },
        ));
    }
    sort_keyed(&mut raw, &mut |entry| (ordered_i32(entry.0), entry.1));
    raw.into_iter().map(|entry| entry.2).collect()
}

fn handle_direct_items(
    items: &mut [Item],
    boxes: &BoxTree,
    parent_style: &BoxStyle,
    root_frame: &SubgridFrame,
    frames: &mut Vec<SubgridFrame>,
) {
    for item in items.iter_mut() {
        let Some(node) = boxes.get(item.id) else {
            continue;
        };
        let child_style = boxes.style_by_id(node.style_id);
        if is_oof(child_style) {
            continue;
        }
        let sub_c = is_subgrid_in(child_style, Axis::Columns);
        let sub_r = is_subgrid_in(child_style, Axis::Rows);
        if !sub_c && !sub_r {
            continue;
        }
        let area = Area {
            x: item.x,
            y: item.y,
            col_span: item.col.span,
            row_span: item.row.span,
        };
        let axes = map_child_axes(root_frame, child_style, area);
        if let Some(child_frame) =
            build_child_frame(item.id, child_style, parent_style, root_frame, &axes)
        {
            frames.push(child_frame);
        }
        item.skip_cols |= axes.skip_cols;
        item.skip_rows |= axes.skip_rows;
    }
}

pub(super) fn collect_subgrid_items(
    ctx: &mut LayoutCtx<'_>,
    items: &mut [Item],
    root: &RootGrid<'_>,
) -> Vec<Item> {
    let boxes = ctx.boxes;
    let has_subgrid = items.iter().any(|item| {
        boxes.get(item.id).is_some_and(|node| {
            let s = boxes.style_by_id(node.style_id);
            is_subgrid_in(s, Axis::Columns) || is_subgrid_in(s, Axis::Rows)
        })
    });
    if !has_subgrid {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut frames: Vec<SubgridFrame> = Vec::new();
    let root_frame = SubgridFrame {
        id: root.id,
        map_c: Some(AxisMap {
            root: Axis::Columns,
            start: 0,
            span: root.cols.max(1),
            reversed: false,
        }),
        map_r: Some(AxisMap {
            root: Axis::Rows,
            start: 0,
            span: root.rows.max(1),
            reversed: false,
        }),
        col_names: root.col_names.to_vec(),
        row_names: root.row_names.to_vec(),
        nc: root.cols.max(1),
        nr: root.rows.max(1),
        row_sizes: None,
        mode: root.style.writing_mode,
        dir: root.style.direction,
        align_items: root.style.align_items(),
        gap_c: root.tracks.gap_c,
        gap_r: root.tracks.gap_r,
        subgrid_cols: matches!(root.style.grid_template_columns(), GridTrackList::Subgrid),
        subgrid_rows: matches!(root.style.grid_template_rows(), GridTrackList::Subgrid),
        col_edge: None,
        ancestors: Vec::new(),
        row_edge: None,
        ancestors_r: Vec::new(),
        root_col_range: Some((0, root.cols.max(1))),
        root_row_range: Some((0, root.rows.max(1))),
    };
    handle_direct_items(items, boxes, root.style, &root_frame, &mut frames);
    while let Some(frame) = frames.pop() {
        let boxes = ctx.boxes;
        let Some(frame_node) = boxes.get(frame.id) else {
            continue;
        };
        let frame_style = boxes.style_by_id(frame_node.style_id);
        add_frame_insets(&frame, &mut out);
        let mut child_items = collect_frame_items(&frame, frame_style, boxes);
        let (ro, co) = offsets(&child_items);
        let _ = place(&mut child_items, frame_style, frame.nr, frame.nc, ro, co);
        for child in &child_items {
            let Some(node) = boxes.get(child.id) else {
                continue;
            };
            let child_style = boxes.style_by_id(node.style_id);
            let area = Area {
                x: child.x,
                y: child.y,
                col_span: child.col.span,
                row_span: child.row.span,
            };
            let axes = map_child_axes(&frame, child_style, area);
            if let Some(child_frame) =
                build_child_frame(child.id, child_style, frame_style, &frame, &axes)
            {
                frames.push(child_frame);
            }
            if let Some(item) = build_contribution_item(
                ctx,
                child.id,
                child_style,
                frame_style,
                &frame,
                &axes,
                area,
                &root.tracks,
            ) {
                out.push(item);
            }
        }
    }
    out
}
