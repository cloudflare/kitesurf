// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS multi-column layout: column sizing, balancing, and fragment placement.

use rustc_hash::FxHashMap;

use crate::box_tree::BoxTree;
use crate::context::OofCandidate;
use crate::fragment::{ColumnInfo, FragmentPayload, FragmentTree};
use crate::geometry::{Direction, WritingMode};
use crate::style_extract::{BoxStyle, ColumnFill, ColumnSpan, ColumnWrap};
use crate::FragmentId;

mod slice;
use slice::{
    choose_cut, collect_breaks, columns_needed_strict, count_splits, fill_strict, sort_breaks,
    split_fragment, BlockAxis, Breaks,
};

const MAX_COLUMNS: usize = 1024;
const MAX_BALANCE_STEPS: u32 = 32;
const EPS: f32 = 1e-4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ColumnSpec {
    pub count: usize,
    pub width: f32,
    pub gap: f32,
}

/// Resolve used column count, column width, and gap from style and the content width.
pub(crate) fn column_spec(
    style: &BoxStyle,
    content_inline: f32,
    multicol: bool,
) -> Option<ColumnSpec> {
    if !multicol {
        return None;
    }
    let available = content_inline.max(0.0);
    let gap = if style.column_gap_normal() {
        style.font_size.max(0.0)
    } else {
        style.column_gap.resolve_or_zero(Some(available)).max(0.0)
    };
    let requested = usize::from(style.column_count()).clamp(1, MAX_COLUMNS);
    let auto_count = style.column_count() == 0;
    let fit = |width: f32| -> usize {
        let w = width.max(1.0);
        (((available + gap) / (w + gap)).floor().max(1.0) as usize).clamp(1, MAX_COLUMNS)
    };
    let (count, width) = match (auto_count, style.column_width()) {
        (true, None) => return None,
        (false, None) => (
            requested,
            (available - gap * (requested as f32 - 1.0)).max(0.0) / requested as f32,
        ),
        (true, Some(w)) => {
            let n = fit(w);
            (n, (available - gap * (n as f32 - 1.0)).max(0.0) / n as f32)
        }
        (false, Some(w)) => {
            let n = requested.min(fit(w));
            (n, (available - gap * (n as f32 - 1.0)).max(0.0) / n as f32)
        }
    };
    Some(ColumnSpec {
        count,
        width: width.max(0.0),
        gap,
    })
}

fn choose_column_height(
    breaks: &Breaks,
    spec: ColumnSpec,
    fill: ColumnFill,
    definite: Option<f32>,
    min_height: f32,
    max_height: f32,
    limit: Option<f32>,
) -> f32 {
    let cap = |height: f32| limit.map_or(height, |limit| height.min(limit.max(0.0)));
    if let Some(height) = definite {
        let height = height
            .clamp(min_height, max_height.max(min_height))
            .max(0.0);
        let height = cap(height);
        return if fill == ColumnFill::Balance {
            balance_height(breaks, spec.count, height)
        } else {
            height
        };
    }
    let natural = breaks.end.max(0.0);
    let upper = cap(natural.min(max_height.max(min_height)));
    if fill == ColumnFill::Auto {
        return upper;
    }
    balance_height(breaks, spec.count, upper)
}

fn balance_height(breaks: &Breaks, count: usize, upper: f32) -> f32 {
    if breaks.end <= EPS {
        return 0.0;
    }
    let upper = upper.max(0.0);
    let ideal = (breaks.end / count as f32).clamp(0.0, upper);
    if columns_needed_strict(breaks, ideal) <= count {
        return ideal;
    }
    if columns_needed_strict(breaks, upper) > count {
        return upper;
    }
    smallest_height(ideal, upper, |height| {
        columns_needed_strict(breaks, height) <= count
    })
}

/// How columns are arranged in rows (`column-height`, `column-wrap`).
#[derive(Clone, Copy)]
struct RowSpec {
    /// Height of a full row, when `column-height` sets it.
    height: Option<f32>,
    gap: f32,
    wraps: bool,
    /// Block size that earlier segments already used in the first row.
    used: f32,
}

impl RowSpec {
    fn new(style: &BoxStyle, content_inline: f32) -> Self {
        let height = style.column_height().map(|height| height.max(1.0));
        let gap = if style.row_gap_normal() {
            style.font_size.max(0.0)
        } else {
            style.row_gap.resolve_or_zero(Some(content_inline)).max(0.0)
        };
        let wraps = match style.column_wrap() {
            ColumnWrap::Wrap => true,
            ColumnWrap::Nowrap => false,
            ColumnWrap::Auto => height.is_some(),
        };
        Self {
            height,
            gap,
            wraps,
            used: 0.0,
        }
    }
}

/// Position of a row of columns below the start of its segment.
#[derive(Clone, Copy, Default)]
struct RowPlace {
    offset: f32,
    height: f32,
}

/// Column height of the row that starts at content position `start`, at most `upper`. Only a
/// balanced row that holds all remaining content, or that has no set height, gets lower columns.
fn row_column_height(
    breaks: &Breaks,
    start: f32,
    count: usize,
    upper: f32,
    fill: ColumnFill,
    set_height: bool,
) -> f32 {
    if fill != ColumnFill::Balance {
        return upper;
    }
    let mut end = start;
    for _ in 0..count {
        if end >= breaks.end - EPS {
            break;
        }
        end = choose_cut(breaks, end, upper)
            .max(end + EPS)
            .min(breaks.end);
    }
    if set_height && end < breaks.end - EPS {
        return upper;
    }
    let fits = |height: f32| {
        fill_strict(breaks, start, height, count).is_some_and(|(reached, _)| reached >= end - EPS)
    };
    let ideal = ((end - start) / count as f32).clamp(0.0, upper);
    if fits(ideal) {
        return ideal;
    }
    if !fits(upper) {
        return upper;
    }
    smallest_height(ideal, upper, fits)
}

/// Smallest height in `lo..=hi` that `fits`, given that `hi` does and `lo` does not.
fn smallest_height(mut lo: f32, mut hi: f32, fits: impl Fn(f32) -> bool) -> f32 {
    let mut steps = 0u32;
    while hi - lo > 1.0 / 64.0 && steps < MAX_BALANCE_STEPS {
        let mid = 0.5 * (lo + hi);
        if fits(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
        steps += 1;
    }
    hi
}

/// Columns of one segment, with the row and the column of the row that each one takes.
struct PlacedColumn {
    start: f32,
    row: usize,
    index: usize,
    children: Vec<FragmentId>,
}

#[allow(clippy::too_many_arguments)]
fn place_segment_columns(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    container: FragmentId,
    oof: &mut [OofCandidate],
    content_block_origin: f32,
    spec: ColumnSpec,
    mut remaining: Vec<FragmentId>,
    axis: BlockAxis,
    seg_origin_flow: f32,
    seg_output: f32,
    inline_size: f32,
    inline_reversed: bool,
    fill: ColumnFill,
    definite: Option<f32>,
    min_height: f32,
    max_height: f32,
    limit: Option<f32>,
    rows: RowSpec,
    slice_budget: &mut usize,
) -> (RowPlace, u32, Vec<FragmentId>) {
    if remaining.is_empty() {
        return (RowPlace::default(), 0, Vec::new());
    }
    let mut breaks = Breaks::default();
    collect_breaks(boxes, tree, &remaining, axis, seg_origin_flow, &mut breaks);
    sort_breaks(&mut breaks);
    let set_height = rows.height.or(definite);
    let mut height = choose_column_height(
        &breaks,
        spec,
        fill,
        match (rows.height, definite) {
            (Some(row), Some(own)) => Some(row.min(own)),
            _ => set_height,
        },
        min_height,
        max_height,
        limit,
    );
    let mut source_of: FxHashMap<FragmentId, usize> = FxHashMap::default();
    let mut ordered: Vec<(usize, usize, FragmentId)> = Vec::with_capacity(remaining.len());
    let mut next_seq = remaining.len();
    for (index, &id) in remaining.iter().enumerate() {
        source_of.insert(id, index);
        ordered.push((index, index, id));
    }
    let full_height = {
        let cap = limit.unwrap_or(f32::INFINITY).max(0.0);
        let own = definite
            .unwrap_or(f32::INFINITY)
            .min(max_height.max(min_height));
        rows.height.unwrap_or(f32::INFINITY).min(own).min(cap)
    };
    let mut places = vec![RowPlace {
        offset: 0.0,
        height,
    }];
    let mut row_columns = 0usize;
    let mut row_used = 0.0f32;
    let mut columns: Vec<PlacedColumn> = Vec::new();
    let mut cursor = 0.0f32;
    let mut column_start = 0.0f32;
    let mut column = 0usize;
    let mut stopped = false;
    while !remaining.is_empty() && column < MAX_COLUMNS && !stopped {
        if rows.wraps && (column == 0 || row_columns == spec.count) {
            let used = if places.len() == 1 { rows.used } else { 0.0 };
            if row_columns == spec.count {
                let last = places.last_mut().map_or(RowPlace::default(), |place| {
                    place.height = if set_height.is_some() {
                        full_height - used
                    } else {
                        row_used
                    };
                    *place
                });
                places.push(RowPlace {
                    offset: last.offset + last.height + rows.gap,
                    height: 0.0,
                });
                row_columns = 0;
                row_used = 0.0;
            }
            let used = if places.len() == 1 { rows.used } else { 0.0 };
            let upper = (full_height - used).min(breaks.end - cursor).max(0.0);
            let is_set = rows.height.is_some();
            height = row_column_height(&breaks, cursor, spec.count, upper, fill, is_set);
        }
        let cut = if height <= EPS {
            breaks.end
        } else {
            choose_cut(&breaks, cursor, height)
        };
        let cut = cut.max(cursor + EPS).min(breaks.end);
        let mut next_remaining = Vec::new();
        let mut placed = Vec::new();
        let mut hit_budget = false;
        for child_id in remaining {
            let Some(child) = tree.get(child_id) else {
                continue;
            };
            let child_flow = axis.flow(child.border_rect) - seg_origin_flow;
            let child_extent = axis.extent(child.border_rect);
            let child_top = child_flow;
            let child_bottom = child_top + child_extent;
            if child_top >= cut - EPS {
                next_remaining.push(child_id);
                continue;
            }
            let is_float = tree.get(child_id).is_some_and(|f| f.is_float());
            let deepest = breaks.overflow.bottom_of(child_id, child_bottom);
            if deepest <= cut + EPS || hit_budget || is_float {
                placed.push((child_id, cursor));
                continue;
            }
            let needed = count_splits(tree, &breaks.overflow, child_id, child_top, cut, axis);
            if needed > *slice_budget {
                hit_budget = true;
                placed.push((child_id, cursor));
                continue;
            }
            *slice_budget -= needed;
            if let Some(continuation) = split_fragment(
                boxes,
                tree,
                &mut breaks.overflow,
                child_id,
                child_top,
                cut,
                axis,
            ) {
                let source = source_of.get(&child_id).copied().unwrap_or(0);
                let seq = next_seq;
                next_seq += 1;
                source_of.insert(continuation, source);
                ordered.push((source, seq, continuation));
                next_remaining.push(continuation);
            }
            placed.push((child_id, cursor));
        }
        if hit_budget {
            for id in next_remaining.drain(..) {
                placed.push((id, cursor));
            }
            remaining = Vec::new();
            stopped = true;
        } else {
            remaining = next_remaining;
        }
        if !placed.is_empty() {
            columns.push(PlacedColumn {
                start: column_start,
                row: places.len() - 1,
                index: if rows.wraps {
                    row_columns
                } else {
                    columns.len()
                },
                children: placed.into_iter().map(|(id, _)| id).collect(),
            });
            column_start = cut;
        }
        row_columns += 1;
        row_used = row_used.max(cut - cursor);
        cursor = cut;
        column += 1;
        if cut >= breaks.end - EPS {
            break;
        }
    }
    if !remaining.is_empty() {
        if let Some(last) = columns.last_mut() {
            last.children.extend(remaining);
        } else {
            columns.push(PlacedColumn {
                start: 0.0,
                row: 0,
                index: 0,
                children: remaining,
            });
        }
    }
    let mut used_height = 0.0f32;
    let mut column_shifts: Vec<(f32, f32, f32)> = Vec::with_capacity(columns.len());
    for column in &columns {
        let col_start = column.start;
        let row_offset = places.get(column.row).map_or(0.0, |place| place.offset);
        let inline_offset = column.index as f32 * (spec.width + spec.gap);
        let inline_shift = if inline_reversed {
            inline_size - spec.width - inline_offset
        } else {
            inline_offset
        };
        column_shifts.push((
            column.start,
            inline_shift,
            seg_output + row_offset - col_start,
        ));
        for &id in &column.children {
            let Some(fragment) = tree.get(id) else {
                continue;
            };
            let rect = fragment.border_rect;
            let start_margin = if fragment.is_float() {
                let style = boxes
                    .get(fragment.box_id)
                    .map(|node| boxes.style_by_id(node.style_id));
                let mode = style.map_or(WritingMode::HorizontalTb, |s| s.writing_mode);
                let dir = style.map_or(Direction::Ltr, |s| s.direction);
                fragment.margin(tree).to_logical(mode, dir).block_start
            } else {
                0.0
            };
            let flow_end = axis.flow(rect) - seg_origin_flow + axis.extent(rect);
            used_height = used_height.max(flow_end - col_start);
            let new_flow = axis.flow(rect) + seg_output + row_offset - col_start - start_margin;
            let Some(fragment) = tree.get_mut(id) else {
                continue;
            };
            axis.place(&mut fragment.border_rect, new_flow);
            if axis.vertical {
                fragment.border_rect.y += inline_shift;
            } else {
                fragment.border_rect.x += inline_shift;
            }
        }
    }
    for candidate in oof.iter_mut() {
        if candidate.origin.is_some_and(|origin| origin != container) {
            continue;
        }
        let flow = candidate.static_pos.y - content_block_origin - seg_origin_flow;
        if flow < -EPS || flow > breaks.end + EPS {
            continue;
        }
        let Some(index) = column_shifts
            .iter()
            .rposition(|&(start, _, _)| start <= flow + EPS)
        else {
            continue;
        };
        let (_, inline_shift, block_shift) = column_shifts[index];
        candidate.static_pos.x += inline_shift;
        candidate.static_pos.y += block_shift;
    }
    ordered.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    let ordered_ids = ordered.into_iter().map(|(_, _, id)| id).collect();
    let mut last = places.last().copied().unwrap_or_default();
    last.height = if rows.wraps && set_height.is_none() {
        row_used
    } else if rows.wraps || breaks.forced.is_empty() {
        height
    } else {
        used_height
    };
    let used_columns = columns.iter().map(|column| column.index + 1).max();
    (last, used_columns.unwrap_or(0) as u32, ordered_ids)
}

enum Segment {
    Flow(Vec<FragmentId>),
    Spanner(FragmentId),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_columns(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    container: FragmentId,
    oof: &mut [OofCandidate],
    content_block_origin: f32,
    style: &BoxStyle,
    spec: ColumnSpec,
    definite_height: Option<f32>,
    min_height: f32,
    max_height: f32,
    content_origin_x: f32,
    content_origin_y: f32,
    fragmentainer: Option<(f32, f32)>,
) -> (f32, u32) {
    let mode = style.writing_mode;
    let dir = style.direction;
    let vertical = mode.is_vertical();
    let provisional_block = definite_height.unwrap_or(0.0);
    let origin = if vertical {
        if mode.starts_right() {
            content_origin_x + provisional_block
        } else {
            content_origin_x
        }
    } else {
        content_origin_y
    };
    let axis = BlockAxis::new(mode, origin);
    let inline_size =
        spec.width * spec.count as f32 + spec.gap * (spec.count as f32 - 1.0).max(0.0);
    let inline_reversed = match (mode, dir) {
        (WritingMode::SidewaysLr, Direction::Ltr) => true,
        (_, Direction::Rtl) => true,
        _ => false,
    };
    let initial_fragments = tree.len();
    let mut slice_budget = initial_fragments.saturating_mul(4).saturating_add(1024);
    let children: Vec<FragmentId> = tree.children(container).collect();
    let is_spanner = |id: FragmentId| -> bool {
        tree.get(id)
            .and_then(|f| boxes.get(f.box_id))
            .is_some_and(|node| boxes.style_by_id(node.style_id).column_span() == ColumnSpan::All)
    };
    let mut segments = Vec::new();
    let mut flow = Vec::new();
    for id in children {
        if is_spanner(id) {
            if !flow.is_empty() {
                segments.push(Segment::Flow(std::mem::take(&mut flow)));
            }
            segments.push(Segment::Spanner(id));
        } else {
            flow.push(id);
        }
    }
    if !flow.is_empty() {
        segments.push(Segment::Flow(flow));
    }
    let mut rows = RowSpec::new(style, inline_size);
    let mut row_start = 0.0f32;
    let mut output_block = 0.0f32;
    let mut tall_cursor = 0.0f32;
    let mut used_columns = 0u32;
    let mut final_children: Vec<FragmentId> = Vec::new();
    for segment in segments {
        match segment {
            Segment::Flow(children) => {
                let tall_end = children
                    .iter()
                    .filter_map(|&id| tree.get(id))
                    .map(|f| axis.flow(f.border_rect) + axis.extent(f.border_rect))
                    .fold(tall_cursor, f32::max);
                let row_height = rows.height.filter(|_| rows.wraps);
                if let Some(height) = row_height.filter(|&h| output_block - row_start >= h - EPS) {
                    output_block = output_block.max(row_start + height) + rows.gap;
                    row_start = output_block;
                }
                rows.used = if row_height.is_some() {
                    output_block - row_start
                } else {
                    0.0
                };
                let seg_output = output_block - tall_cursor;
                let fragment_limit = fragmentainer.map(|(_, available)| available);
                let (last_row, columns, ordered) = place_segment_columns(
                    boxes,
                    tree,
                    container,
                    oof,
                    content_block_origin,
                    spec,
                    children,
                    axis,
                    tall_cursor,
                    seg_output,
                    inline_size,
                    inline_reversed,
                    style.column_fill(),
                    definite_height,
                    min_height,
                    max_height,
                    fragment_limit,
                    rows,
                    &mut slice_budget,
                );
                used_columns = used_columns.max(columns);
                if last_row.offset > 0.0 {
                    row_start = output_block + last_row.offset;
                }
                output_block += last_row.offset + last_row.height;
                final_children.extend(ordered);
                tall_cursor = tall_end;
            }
            Segment::Spanner(id) => {
                let Some(spanner) = tree.get(id) else {
                    continue;
                };
                let tall_top = axis.flow(spanner.border_rect);
                let height = axis.extent(spanner.border_rect);
                if let Some(spanner) = tree.get_mut(id) {
                    axis.place(&mut spanner.border_rect, output_block);
                }
                output_block += height;
                tall_cursor = tall_top + height;
                used_columns = used_columns.max(1);
                final_children.push(id);
            }
        }
    }
    if let Some(height) = rows.height {
        output_block = output_block.max(row_start + height);
    }
    tree.set_children(container, &final_children);
    let info = ColumnInfo {
        count: spec.count as u32,
        used_columns,
        width: spec.width,
        gap: spec.gap,
        content_height: output_block,
    };
    let index = tree.push_column_info(info);
    if let Some(fragment) = tree.get_mut(container) {
        fragment.set_payload(FragmentPayload::Columns(index));
    }
    (output_block, used_columns)
}

/// Recompute a multicol container's baselines from its placed columns.
#[inline(never)]
pub(crate) fn update_baselines(tree: &mut FragmentTree, container: FragmentId, style: &BoxStyle) {
    let axis = BlockAxis::new(style.writing_mode, 0.0);
    let container_extent = tree
        .get(container)
        .map_or(0.0, |fragment| axis.extent(fragment.border_rect));
    let mut first: Option<f32> = None;
    let mut last: Option<f32> = None;
    let children: Vec<FragmentId> = tree.children(container).collect();
    for child in children {
        let Some(fragment) = tree.get(child) else {
            continue;
        };
        let Some(base) = fragment.first_baseline().or(fragment.last_baseline()) else {
            continue;
        };
        let Some(last_base) = fragment.last_baseline().or(fragment.first_baseline()) else {
            continue;
        };
        let offset = if axis.vertical {
            if axis.reversed {
                container_extent - (fragment.border_rect.x + fragment.border_rect.width)
            } else {
                fragment.border_rect.x
            }
        } else {
            fragment.border_rect.y
        };
        first = Some(first.map_or(offset + base, |current: f32| current.min(offset + base)));
        last = Some(last.map_or(offset + last_base, |current: f32| {
            current.max(offset + last_base)
        }));
    }
    if let Some(fragment) = tree.get_mut(container) {
        fragment.set_first_baseline(first);
        fragment.set_last_baseline(last);
    }
}
