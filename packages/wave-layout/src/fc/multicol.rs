// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS multi-column layout: column sizing, balancing, and fragment placement.

use rustc_hash::FxHashMap;

use crate::box_tree::BoxTree;
use crate::fragment::{ColumnInfo, FragmentPayload, FragmentTree};
use crate::style_extract::{BoxStyle, ColumnFill, ColumnSpan};
use crate::FragmentId;

mod slice;
use slice::{
    choose_cut, collect_breaks, columns_needed, count_splits, sort_breaks, split_fragment, Breaks,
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
) -> f32 {
    if let Some(height) = definite {
        let height = height
            .clamp(min_height, max_height.max(min_height))
            .max(0.0);
        return if fill == ColumnFill::Balance {
            balance_height(breaks, spec.count, height)
        } else {
            height
        };
    }
    if fill == ColumnFill::Auto {
        return breaks.end.max(0.0);
    }
    balance_height(breaks, spec.count, breaks.end.max(0.0))
}

fn balance_height(breaks: &Breaks, count: usize, upper: f32) -> f32 {
    if breaks.end <= EPS {
        return 0.0;
    }
    let upper = upper.max(0.0);
    if columns_needed(breaks, upper) > count {
        return upper;
    }
    let mut candidates: Vec<f32> = breaks
        .cuts
        .iter()
        .copied()
        .filter(|&y| y > EPS && y <= upper + EPS)
        .collect();
    for spans in [&breaks.avoid, &breaks.monolithic] {
        for &(a, b) in spans {
            let height = b - a;
            if height > EPS && height <= upper + EPS {
                candidates.push(height);
            }
        }
    }
    candidates.push(upper);
    candidates.sort_by(f32::total_cmp);
    candidates.dedup_by(|a, b| (*a - *b).abs() < EPS);
    let mut lo = 0usize;
    let mut hi = candidates.len().saturating_sub(1);
    let mut steps = 0u32;
    while lo < hi && steps < MAX_BALANCE_STEPS {
        let mid = lo + (hi - lo) / 2;
        if columns_needed(breaks, candidates[mid]) <= count {
            hi = mid;
        } else {
            lo = mid + 1;
        }
        steps += 1;
    }
    candidates.get(lo).copied().unwrap_or(upper)
}

#[allow(clippy::too_many_arguments)]
fn place_segment_columns(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    spec: ColumnSpec,
    mut remaining: Vec<FragmentId>,
    seg_origin_abs: f32,
    output_y: f32,
    fill: ColumnFill,
    definite: Option<f32>,
    min_height: f32,
    max_height: f32,
    slice_budget: &mut usize,
) -> (f32, u32, Vec<FragmentId>) {
    if remaining.is_empty() {
        return (0.0, 0, Vec::new());
    }
    let mut breaks = Breaks::default();
    collect_breaks(boxes, tree, &remaining, seg_origin_abs, &mut breaks);
    sort_breaks(&mut breaks);
    let height = choose_column_height(&breaks, spec, fill, definite, min_height, max_height);
    let mut source_of: FxHashMap<FragmentId, usize> = FxHashMap::default();
    let mut ordered: Vec<(usize, usize, FragmentId)> = Vec::with_capacity(remaining.len());
    let mut next_seq = remaining.len();
    for (index, &id) in remaining.iter().enumerate() {
        source_of.insert(id, index);
        ordered.push((index, index, id));
    }
    let mut columns: Vec<Vec<(FragmentId, f32)>> = Vec::new();
    let mut cursor = 0.0f32;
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
            let child_top = child.border_rect.y - seg_origin_abs;
            let child_bottom = child_top + child.border_rect.height;
            if child_top >= cut - EPS {
                next_remaining.push(child_id);
                continue;
            }
            if child_bottom <= cut + EPS || hit_budget {
                placed.push((child_id, cursor));
                continue;
            }
            let cut_abs = seg_origin_abs + cut;
            let needed = count_splits(tree, child_id, child.border_rect.y, cut_abs);
            if needed > *slice_budget {
                hit_budget = true;
                placed.push((child_id, cursor));
                continue;
            }
            *slice_budget -= needed;
            if let Some(continuation) =
                split_fragment(boxes, tree, child_id, child.border_rect.y, cut_abs)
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
            columns.push(placed);
        }
        cursor = cut;
        column += 1;
        if cut >= breaks.end - EPS {
            break;
        }
    }
    if !remaining.is_empty() {
        if let Some(last) = columns.last_mut() {
            let start = last.first().map_or(cursor, |&(_, start)| start);
            for id in remaining {
                last.push((id, start));
            }
        } else {
            columns.push(remaining.into_iter().map(|id| (id, 0.0)).collect());
        }
    }
    let mut used_height = 0.0f32;
    for (index, placed) in columns.iter().enumerate() {
        let col_start = placed.first().map_or(0.0, |&(_, start)| start);
        let dx = index as f32 * (spec.width + spec.gap);
        let dy = output_y - col_start;
        for &(id, _) in placed {
            let Some(fragment) = tree.get_mut(id) else {
                continue;
            };
            let flow_bottom = fragment.border_rect.y - seg_origin_abs + fragment.border_rect.height;
            used_height = used_height.max(flow_bottom - col_start);
            fragment.border_rect.x += dx;
            fragment.border_rect.y += dy;
        }
    }
    ordered.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    let ordered_ids = ordered.into_iter().map(|(_, _, id)| id).collect();
    (used_height, columns.len() as u32, ordered_ids)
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
    _content_origin_x: f32,
    content_origin_y: f32,
) -> (f32, u32) {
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
    let mut output_y = 0.0f32;
    let mut tall_cursor = 0.0f32;
    let mut used_columns = 0u32;
    let mut final_children: Vec<FragmentId> = Vec::new();
    for segment in segments {
        match segment {
            Segment::Flow(children) => {
                let seg_origin_abs = content_origin_y + tall_cursor;
                let tall_end = children
                    .iter()
                    .filter_map(|&id| tree.get(id))
                    .map(|f| f.border_rect.y + f.border_rect.height - content_origin_y)
                    .fold(tall_cursor, f32::max);
                let seg_output_y = output_y - tall_cursor;
                let (height, columns, ordered) = place_segment_columns(
                    boxes,
                    tree,
                    spec,
                    children,
                    seg_origin_abs,
                    seg_output_y,
                    style.column_fill(),
                    definite_height,
                    min_height,
                    max_height,
                    &mut slice_budget,
                );
                used_columns = used_columns.max(columns);
                output_y += height;
                final_children.extend(ordered);
                tall_cursor = tall_end;
            }
            Segment::Spanner(id) => {
                let Some(spanner) = tree.get(id) else {
                    continue;
                };
                let tall_top = spanner.border_rect.y - content_origin_y;
                let height = spanner.border_rect.height;
                if let Some(spanner) = tree.get_mut(id) {
                    spanner.border_rect.y += output_y - tall_top;
                }
                output_y += height;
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
        content_height: output_y,
    };
    let index = tree.push_column_info(info);
    if let Some(fragment) = tree.get_mut(container) {
        fragment.set_payload(FragmentPayload::Columns(index));
    }
    (output_y, used_columns)
}
