// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS multi-column layout: column sizing, balancing, and fragment placement.

use rustc_hash::FxHashMap;

use crate::box_tree::BoxTree;
use crate::fragment::{ColumnInfo, FragmentPayload, FragmentTree};
use crate::geometry::{Direction, WritingMode};
use crate::style_extract::{BoxStyle, ColumnFill, ColumnSpan};
use crate::FragmentId;

mod slice;
use slice::{
    choose_cut, collect_breaks, columns_needed_strict, count_splits, sort_breaks, split_fragment,
    BlockAxis, Breaks,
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
    let mut lo = ideal;
    let mut hi = upper;
    let mut steps = 0u32;
    while hi - lo > 1.0 / 64.0 && steps < MAX_BALANCE_STEPS {
        let mid = 0.5 * (lo + hi);
        if columns_needed_strict(breaks, mid) <= count {
            hi = mid;
        } else {
            lo = mid;
        }
        steps += 1;
    }
    hi
}

#[allow(clippy::too_many_arguments)]
fn place_segment_columns(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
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
    slice_budget: &mut usize,
) -> (f32, u32, Vec<FragmentId>) {
    if remaining.is_empty() {
        return (0.0, 0, Vec::new());
    }
    let mut breaks = Breaks::default();
    collect_breaks(boxes, tree, &remaining, axis, seg_origin_flow, &mut breaks);
    sort_breaks(&mut breaks);
    let height = choose_column_height(&breaks, spec, fill, definite, min_height, max_height, limit);
    let mut source_of: FxHashMap<FragmentId, usize> = FxHashMap::default();
    let mut ordered: Vec<(usize, usize, FragmentId)> = Vec::with_capacity(remaining.len());
    let mut next_seq = remaining.len();
    for (index, &id) in remaining.iter().enumerate() {
        source_of.insert(id, index);
        ordered.push((index, index, id));
    }
    let mut columns: Vec<(f32, Vec<FragmentId>)> = Vec::new();
    let mut cursor = 0.0f32;
    let mut column_start = 0.0f32;
    let mut column = 0usize;
    let mut stopped = false;
    while !remaining.is_empty() && column < MAX_COLUMNS && !stopped {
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
            if child_bottom <= cut + EPS || hit_budget || is_float {
                placed.push((child_id, cursor));
                continue;
            }
            let needed = count_splits(tree, child_id, child_top, cut, axis);
            if needed > *slice_budget {
                hit_budget = true;
                placed.push((child_id, cursor));
                continue;
            }
            *slice_budget -= needed;
            if let Some(continuation) = split_fragment(boxes, tree, child_id, child_top, cut, axis)
            {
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
            let ids = placed.into_iter().map(|(id, _)| id).collect();
            columns.push((column_start, ids));
            column_start = cut;
        }
        cursor = cut;
        column += 1;
        if cut >= breaks.end - EPS {
            break;
        }
    }
    if !remaining.is_empty() {
        if let Some(last) = columns.last_mut() {
            last.1.extend(remaining);
        } else {
            columns.push((0.0, remaining));
        }
    }
    let mut used_height = 0.0f32;
    for (index, (col_start, placed)) in columns.iter().enumerate() {
        let inline_offset = index as f32 * (spec.width + spec.gap);
        let inline_shift = if inline_reversed {
            inline_size - spec.width - inline_offset
        } else {
            inline_offset
        };
        for &id in placed {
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
            let new_flow = axis.flow(rect) + seg_output - col_start - start_margin;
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
    ordered.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    let ordered_ids = ordered.into_iter().map(|(_, _, id)| id).collect();
    let output_height = if breaks.forced.is_empty() {
        height
    } else {
        used_height
    };
    (output_height, columns.len() as u32, ordered_ids)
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
                let seg_output = output_block - tall_cursor;
                let fragment_limit = fragmentainer.map(|(_, available)| available);
                let (height, columns, ordered) = place_segment_columns(
                    boxes,
                    tree,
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
                    &mut slice_budget,
                );
                used_columns = used_columns.max(columns);
                output_block += height;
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
