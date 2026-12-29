// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS multi-column layout: column sizing, balancing, and fragment placement.

use rustc_hash::FxHashMap;

use crate::box_tree::{BoxKind, BoxTree};
use crate::context::OofCandidate;
use crate::fragment::{ColumnInfo, FragmentPayload, FragmentTree};
use crate::geometry::{Direction, WritingMode};
use crate::sort::sort_keyed;
use crate::style_extract::{BoxStyle, BreakValue, ColumnFill, ColumnWrap, FloatSide, PositionKind};
use crate::{BoxId, FragmentId};

mod slice;
mod spanner;
use slice::{
    continues_after, ColumnCut, choose_cut, collect_breaks, columns_needed_strict, count_splits,
    end_with_column, fill_strict, sort_breaks, split_fragment, BlockAxis, Breaks,
};
use spanner::{Lifter, Piece, Spanner};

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
        style.column_gap().resolve_or_zero(Some(available)).max(0.0)
    };
    let requested = usize::from(style.column_count()).max(1);
    let auto_count = style.column_count() == 0;
    let fit = |width: f32| -> usize {
        let w = width.max(1.0);
        // `even_height` counts columns in a u16, which bounds the count a page may ask for.
        let n = ((available + gap) / (w + gap)).floor().max(1.0);
        (n as usize).min(usize::from(u16::MAX))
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
    let natural = (breaks.end + breaks.end_margin).max(0.0);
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
    let ideal = breaks
        .even_height(0.0, breaks.end + breaks.end_margin, count)
        .max(breaks.tallest)
        .clamp(0.0, upper);
    if columns_needed_strict(breaks, ideal) <= count {
        return ideal;
    }
    if columns_needed_strict(breaks, upper) > count {
        return upper;
    }
    let grow = |height| breaks.shortage(0.0, height, count);
    smallest_height(ideal, upper, grow, |height| {
        columns_needed_strict(breaks, height) <= count
    })
}

/// A balanced multi-column box laid out again because it has other columns in it.
#[derive(Clone, Copy)]
pub(crate) struct ColumnTrial {
    pub(crate) box_id: BoxId,
    /// The column height that its content is laid out for.
    pub(crate) height: f32,
    /// The highest column height that did not hold the content laid out for it.
    pub(crate) too_low: f32,
}

/// How columns are arranged in rows (`column-height`, `column-wrap`).
#[derive(Clone, Copy)]
struct RowSpec {
    /// Height of a full row, when `column-height` sets it.
    height: Option<f32>,
    /// How much more than the set height the columns take, so that content can advance.
    excess: f32,
    gap: f32,
    wraps: bool,
    /// The rows are the columns of an outer multi-column box, which cuts this box between them.
    outer: bool,
    /// Block size of the outer columns this box is in and its start in the first one, when it wraps
    /// its own rows of columns.
    outer_column: Option<(f32, f32)>,
    /// Whether content that does not fit in the rest of the first outer column may skip it.
    may_restart: bool,
    /// Block size that earlier segments already used in the first row.
    used: f32,
    /// Block size of the box that all earlier segments take together.
    taken: f32,
}

impl RowSpec {
    fn new(style: &BoxStyle, content_inline: f32) -> Self {
        let set_height = style.column_height();
        let height = set_height.map(|height| height.max(1.0));
        let excess = height.unwrap_or(0.0) - set_height.unwrap_or(0.0);
        let gap = if style.row_gap_normal() {
            style.font_size.max(0.0)
        } else {
            style
                .row_gap()
                .resolve_or_zero(Some(content_inline))
                .max(0.0)
        };
        let wraps = match style.column_wrap() {
            ColumnWrap::Wrap => true,
            ColumnWrap::Nowrap => false,
            ColumnWrap::Auto => height.is_some(),
        };
        Self {
            height,
            excess,
            gap,
            wraps,
            outer: false,
            outer_column: None,
            may_restart: false,
            used: 0.0,
            taken: 0.0,
        }
    }

    /// Rows that fill the columns of the box around this one, each `block` high.
    fn of_outer_columns(block: f32) -> Self {
        Self {
            height: Some(block.max(1.0)),
            excess: 0.0,
            gap: 0.0,
            wraps: true,
            outer: true,
            outer_column: None,
            may_restart: true,
            used: 0.0,
            taken: 0.0,
        }
    }

    /// Where the outer column ends that holds the place `at` of this box.
    fn outer_end(&self, at: f32) -> f32 {
        self.outer_column.map_or(f32::INFINITY, |(block, offset)| {
            (((at + offset + EPS) / block).floor() + 1.0) * block - offset
        })
    }

    /// Where the next row starts after one of `height` at `start` of this box. A row that does not
    /// fit in the rest of the outer column starts at the top of the next one.
    fn after_row(&self, start: f32, height: f32) -> f32 {
        let next = start + height + self.gap;
        let end = self.outer_end(start);
        if next + self.height.unwrap_or(0.0) > end + EPS {
            end
        } else {
            next
        }
    }
}

/// Position of a row of columns below the start of its segment.
#[derive(Clone, Copy, Default)]
struct RowPlace {
    offset: f32,
    height: f32,
    /// Nothing fitted in what was left of the first row, so the segment starts a new one.
    restarted: bool,
    /// Height of the columns when there are other columns in them, else zero.
    around_columns: f32,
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
        let cut = choose_cut(breaks, end, upper).max(end + EPS);
        end = breaks.after_margin(cut.min(breaks.end));
    }
    if set_height && end < breaks.end - EPS {
        return upper;
    }
    let fits = |height: f32| {
        fill_strict(breaks, start, height, count).is_some_and(|(reached, _)| reached >= end - EPS)
    };
    let ideal = breaks.even_height(start, end, count).clamp(0.0, upper);
    if fits(ideal) {
        return ideal;
    }
    if !fits(upper) {
        return upper;
    }
    let grow = |height| breaks.shortage(start, height, count);
    smallest_height(ideal, upper, grow, fits)
}

/// Smallest height in `lo..=hi` that `fits`, given that `hi` does and `lo` does not. Heights
/// `grow` by as much as the content needs that is the closest to fitting.
fn smallest_height(
    mut lo: f32,
    mut hi: f32,
    grow: impl Fn(f32) -> Option<f32>,
    fits: impl Fn(f32) -> bool,
) -> f32 {
    for _ in 0..MAX_BALANCE_STEPS {
        let Some(more) = grow(lo) else { break };
        if lo + more >= hi {
            return hi;
        }
        lo += more;
        if fits(lo) {
            return lo;
        }
    }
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
    /// Block size of the edges that come back above the content from `start`.
    lead: f32,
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
    margin_end: f32,
    inline_size: f32,
    inline_reversed: bool,
    fill: ColumnFill,
    definite: Option<f32>,
    min_height: f32,
    max_height: f32,
    mut rows: RowSpec,
    trial: Option<ColumnTrial>,
    slice_budget: &mut usize,
) -> (RowPlace, u32, Vec<FragmentId>) {
    if remaining.is_empty() {
        return (RowPlace::default(), 0, Vec::new());
    }
    let mut breaks = Breaks::default();
    collect_breaks(boxes, tree, &remaining, axis, seg_origin_flow, &mut breaks);
    sort_breaks(&mut breaks);
    // An empty box at the end already sits below the margin before it.
    breaks.end_margin = (margin_end - seg_origin_flow - breaks.end).max(0.0);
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
        None,
    );
    // The columns inside may take less room in the height tried now than in a lower one, which
    // was too low all the same.
    if let Some(trial) = trial.filter(|_| breaks.holds_columns && !rows.wraps) {
        if height <= trial.too_low + EPS {
            height = trial.height;
        }
    }
    // A set height makes columns of at least a pixel, however low the box is.
    if set_height.is_some() {
        height = height.max(1.0);
    }
    let mut source_of: FxHashMap<FragmentId, usize> = FxHashMap::default();
    let mut ordered: Vec<(usize, usize, FragmentId)> = Vec::with_capacity(remaining.len());
    let mut next_seq = remaining.len();
    for (index, &id) in remaining.iter().enumerate() {
        source_of.insert(id, index);
        ordered.push((index, index, id));
    }
    let full_height = {
        let own = definite
            .unwrap_or(f32::INFINITY)
            .min(max_height.max(min_height));
        rows.height.unwrap_or(f32::INFINITY).min(own)
    };
    let own_height = definite.unwrap_or(max_height.max(min_height));
    let left = full_height - rows.used;
    let restarted = rows.may_restart
        && rows.used > 0.0
        && breaks.end > EPS
        && fill_strict(&breaks, 0.0, left.max(EPS), 1).is_none();
    if restarted {
        rows.used = 0.0;
    }
    // Only the first row can start in the middle of an outer column that is too low for it.
    let outer_left = |offset: f32| rows.outer_end(rows.taken + offset) - rows.taken - offset;
    let mut places = vec![RowPlace {
        height,
        restarted,
        ..RowPlace::default()
    }];
    // Rows in outer columns share the height of the box; what does not fit goes on to the side.
    let left_below = |offset: f32| {
        if rows.outer {
            own_height - rows.taken - offset
        } else {
            f32::INFINITY
        }
    };
    let mut row_columns = 0usize;
    let mut row_used = 0.0f32;
    let mut row_height = 0.0f32;
    let mut columns: Vec<PlacedColumn> = Vec::new();
    let mut cursor = 0.0f32;
    let mut column_start = 0.0f32;
    let mut column = 0usize;
    let mut stopped = false;
    let mut ends_in_margin = false;
    while !remaining.is_empty() && !stopped {
        let row_end = places.last().map_or(0.0, |place| {
            place.offset + if rows.outer { row_height } else { 0.0 }
        });
        // Content that cannot be cut skips the rest of a first row that is too low for it.
        let skips_row = rows.outer
            && rows.may_restart
            && fill == ColumnFill::Auto
            && rows.used > 0.0
            && places.len() == 1
            && row_columns > 0
            && fill_strict(&breaks, cursor, height, 1).is_none();
        let row_is_full = (row_columns == spec.count || skips_row) && left_below(row_end) > EPS;
        if rows.wraps && (column == 0 || row_is_full) {
            let used = if places.len() == 1 { rows.used } else { 0.0 };
            if row_is_full {
                let last = places.last_mut().map_or(RowPlace::default(), |place| {
                    place.height = if rows.outer {
                        row_height
                    } else if set_height.is_some() {
                        (full_height - used).min(outer_left(place.offset)) - rows.excess
                    } else {
                        row_used
                    };
                    *place
                });
                let offset = rows.after_row(rows.taken + last.offset, last.height) - rows.taken;
                places.push(RowPlace {
                    offset,
                    ..RowPlace::default()
                });
                row_columns = 0;
                row_used = 0.0;
            }
            let used = if places.len() == 1 { rows.used } else { 0.0 };
            let offset = places.last().map_or(0.0, |place| place.offset);
            row_height = (full_height - used)
                .min(left_below(offset))
                .min(outer_left(offset));
            let upper = row_height.min(breaks.end - cursor).max(0.0);
            let is_set = rows.height.is_some();
            height = row_column_height(&breaks, cursor, spec.count, upper, fill, is_set);
        }
        let cut = if height <= EPS {
            breaks.end
        } else {
            choose_cut(&breaks, cursor, height)
        };
        let column_end = cut.max(cursor + EPS).min(breaks.end);
        let cut = breaks.after_margin(column_end);
        let forced = breaks.is_forced(column_end);
        let column_top = cursor - breaks.lead(cursor);
        let column_bottom = column_end + breaks.trail(column_end);
        let boxes_end = if breaks.ends_content(column_end) {
            column_bottom
        } else {
            column_bottom.max(column_top + height)
        };
        let column_cut = ColumnCut {
            flow: cut,
            end: boxes_end,
            forced,
            lead: breaks.lead(cut),
        };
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
            // A negative margin lets a box that starts a column begin before the break.
            let starts_next = forced && starts_column(boxes, child.box_id) && {
                let margin_start = boxes
                    .get(child.box_id)
                    .map(|node| boxes.style_by_id(node.style_id))
                    .map_or(0.0, |style| {
                        child
                            .margin(tree)
                            .to_logical(style.writing_mode, style.direction)
                            .block_start
                    });
                child_top - margin_start >= cut - EPS
            };
            if child_top >= cut - EPS || starts_next {
                next_remaining.push(child_id);
                continue;
            }
            let deepest = breaks.overflow.bottom_of(child_id, child_bottom);
            let at_break = forced && continues_after(tree, child_id, child_top, cut, axis);
            if (deepest <= cut + EPS && !at_break) || hit_budget {
                if !hit_budget {
                    end_with_column(boxes, tree, child_id, child_top, column_cut, axis);
                }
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
                (&mut breaks.overflow, &mut breaks.made_cuts),
                child_id,
                child_top,
                column_cut,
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
                lead: breaks.lead(column_start),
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
        row_used = row_used.max(column_bottom - column_top);
        cursor = cut;
        column += 1;
        if cut >= breaks.end - EPS {
            ends_in_margin = cut > column_end + EPS;
            break;
        }
    }
    // Content behind a forced break or a cut margin at the very end starts one more, empty column.
    let breaks_at_end = !stopped
        && (!rows.wraps || row_columns < spec.count)
        && cursor >= breaks.end - EPS
        && (ends_in_margin || breaks.is_forced(cursor));
    if !remaining.is_empty() {
        if breaks_at_end {
            columns.push(PlacedColumn {
                start: cursor,
                lead: breaks.lead(cursor),
                row: places.len().saturating_sub(1),
                index: if rows.wraps {
                    row_columns
                } else {
                    columns.len()
                },
                children: remaining,
            });
        } else if let Some(last) = columns.last_mut() {
            last.children.extend(remaining);
        } else {
            columns.push(PlacedColumn {
                start: 0.0,
                lead: 0.0,
                row: 0,
                index: 0,
                children: remaining,
            });
        }
    }
    let mut used_height = 0.0f32;
    let mut column_shifts: Vec<(f32, f32, f32)> = Vec::with_capacity(columns.len());
    for (index, column) in columns.iter().enumerate() {
        let col_start = column.start - column.lead;
        let next_start = columns.get(index + 1).map_or(breaks.end, |next| next.start);
        if let Some(bottom) = breaks.last_bottom(column.start, next_start) {
            used_height = used_height.max(bottom - col_start);
        }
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
            let flow_end = axis.flow(rect) - seg_origin_flow + axis.extent(rect);
            used_height = used_height.max(flow_end - col_start);
            let new_flow = axis.flow(rect) + seg_output + row_offset - col_start;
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
        if let Some(origin) = candidate.origin.filter(|&origin| origin != container) {
            let point = (candidate.static_pos.x, candidate.static_pos.y);
            let (piece, (x, y)) = breaks.made_cuts.find(origin, point, axis);
            candidate.origin = Some(piece);
            (candidate.static_pos.x, candidate.static_pos.y) = (x, y);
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
        let at = &mut candidate.static_pos;
        at.x += inline_shift;
        at.y += block_shift;
        at.x_center = at.x_center.map(|center| center + inline_shift);
        at.y_center = at.y_center.map(|center| center + block_shift);
    }
    sort_keyed(&mut ordered, &mut |&(a, b, _)| (a, b));
    let ordered_ids = ordered.into_iter().map(|(_, _, id)| id).collect();
    let mut last = places.last().copied().unwrap_or_default();
    last.restarted |= restarted;
    if breaks.holds_columns {
        last.around_columns = height;
    }
    last.height = if rows.wraps && set_height.is_none() {
        row_used
    } else if rows.wraps || breaks.forced.is_empty() {
        height - rows.excess
    } else {
        used_height
    };
    let used_columns = columns.iter().map(|column| column.index + 1).max();
    (last, used_columns.unwrap_or(0) as u32, ordered_ids)
}

/// Whether a forced break comes before a box. One before its first child counts for the box.
pub(crate) fn starts_column(boxes: &BoxTree, mut id: BoxId) -> bool {
    loop {
        let (Some(node), Some(style)) = (boxes.get(id), boxes.style(id)) else {
            return false;
        };
        if style.break_before().is_forced_in_columns() {
            return true;
        }
        if !matches!(node.kind, BoxKind::Block | BoxKind::AnonymousBlock) {
            return false;
        }
        let first = boxes.children(id).find(|&child| {
            boxes.style(child).is_some_and(|style| {
                style.float == FloatSide::None
                    && !matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
            })
        });
        let Some(first) = first else { return false };
        id = first;
    }
}

enum Segment {
    Flow(Vec<FragmentId>),
    Spanner(Spanner),
}

/// Where the lines of the first column start, and whether they run towards smaller positions.
fn column_start_edge(
    (x, y): (f32, f32),
    width: f32,
    vertical: bool,
    reversed: bool,
) -> (f32, bool) {
    let origin = if vertical { y } else { x };
    (origin + if reversed { width } else { 0.0 }, reversed)
}

/// The content of a multi-column box, cut at the boxes that span all columns.
fn split_at_spanners(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    container: FragmentId,
    axis: BlockAxis,
    edge: (f32, bool),
) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut flow = Vec::new();
    let mut lifter = Lifter::new(boxes, axis);
    let mut pieces = Vec::new();
    let mut grown = 0.0f32;
    let children: Vec<FragmentId> = tree.children(container).collect();
    for id in children {
        let Some(rect) = tree.get(id).map(|fragment| fragment.border_rect) else {
            continue;
        };
        let start = axis.flow(rect) + grown;
        grown += lifter.cut(tree, id, start, edge, &mut pieces);
        for piece in pieces.drain(..) {
            match piece {
                Piece::Flow(id, start) => {
                    if let Some(fragment) = tree.get_mut(id) {
                        axis.place(&mut fragment.border_rect, start);
                    }
                    flow.push(id);
                }
                Piece::Spanner(spanner) => {
                    if !flow.is_empty() {
                        segments.push(Segment::Flow(std::mem::take(&mut flow)));
                    }
                    segments.push(Segment::Spanner(spanner));
                }
            }
        }
    }
    if !flow.is_empty() {
        segments.push(Segment::Flow(flow));
    }
    segments
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_columns(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    container: FragmentId,
    oof: &mut [OofCandidate],
    content_block_origin: f32,
    style: &BoxStyle,
    fill: ColumnFill,
    spec: ColumnSpec,
    definite_height: Option<f32>,
    // Where the margin after the last box ends, from the start of the content.
    margin_end: f32,
    min_height: f32,
    max_height: f32,
    content_origin_x: f32,
    content_origin_y: f32,
    fragmentainer: Option<(f32, f32)>,
    trial: Option<ColumnTrial>,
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
    let segments = split_at_spanners(
        boxes,
        tree,
        container,
        axis,
        column_start_edge(
            (content_origin_x, content_origin_y),
            spec.width,
            vertical,
            inline_reversed,
        ),
    );
    let mut rows = RowSpec::new(style, inline_size);
    let mut row_start = 0.0f32;
    if let Some((block, offset)) = fragmentainer.filter(|_| !rows.wraps && rows.height.is_none()) {
        rows = RowSpec::of_outer_columns(block);
        rows.may_restart = style.break_before() != BreakValue::Avoid;
        row_start = -offset;
    }
    if let Some((block, offset)) = fragmentainer.filter(|_| rows.wraps && !rows.outer) {
        rows.outer_column = Some((block.max(1.0), offset));
    }
    let mut output_block = 0.0f32;
    let mut tall_cursor = 0.0f32;
    let mut used_columns = 0u32;
    let mut final_children: Vec<FragmentId> = Vec::new();
    let is_single = segments.len() == 1;
    let mut around_columns = 0.0f32;
    let mut starts_next_column = false;
    let mut segments = segments.into_iter().peekable();
    while let Some(segment) = segments.next() {
        match segment {
            Segment::Flow(children) => {
                // Content before a spanning box is balanced whatever `column-fill` says.
                let fill = match segments.peek() {
                    Some(Segment::Spanner(_)) => ColumnFill::Balance,
                    _ => fill,
                };
                let taken = if rows.height.is_none() {
                    output_block
                } else {
                    0.0
                };
                let tall_end = children
                    .iter()
                    .filter_map(|&id| tree.get(id))
                    .map(|f| axis.flow(f.border_rect) + axis.extent(f.border_rect))
                    .fold(tall_cursor, f32::max);
                let margin_end = match segments.peek() {
                    Some(Segment::Spanner(spanner)) => spanner.top,
                    _ => margin_end,
                };
                let row_height = rows.height.filter(|_| rows.wraps);
                if let Some(height) = row_height {
                    let height = height.min(rows.outer_end(row_start) - row_start);
                    if output_block - row_start >= height - EPS {
                        output_block = output_block.max(rows.after_row(row_start, height));
                        row_start = output_block;
                    }
                }
                rows.used = if row_height.is_some() {
                    output_block - row_start
                } else {
                    0.0
                };
                rows.taken = output_block;
                let seg_output = output_block - tall_cursor;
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
                    margin_end,
                    inline_size,
                    inline_reversed,
                    fill,
                    definite_height.map(|height| (height - taken).max(0.0)),
                    (min_height - taken).max(0.0),
                    (max_height - taken).max(0.0),
                    rows,
                    trial.filter(|_| is_single),
                    &mut slice_budget,
                );
                if last_row.restarted && final_children.is_empty() {
                    starts_next_column = true;
                }
                used_columns = used_columns.max(columns);
                if is_single {
                    around_columns = last_row.around_columns;
                }
                if last_row.restarted {
                    row_start = output_block;
                }
                if last_row.offset > 0.0 {
                    row_start = output_block + last_row.offset;
                }
                output_block += last_row.offset + last_row.height;
                final_children.extend(ordered);
                tall_cursor = tall_end;
            }
            Segment::Spanner(spanner) => {
                // A spanning box that does not fit below the columns of a row starts a new one.
                let set_row = rows.height.filter(|_| rows.wraps && !rows.outer);
                if let Some(height) = set_row.filter(|_| output_block > row_start + EPS) {
                    let height = height.min(rows.outer_end(row_start) - row_start);
                    let end = output_block + spanner.bottom - spanner.top;
                    if end > row_start + height + EPS {
                        output_block = output_block.max(rows.after_row(row_start, height));
                        row_start = output_block;
                    }
                }
                if let Some(fragment) = tree.get_mut(spanner.id) {
                    let rect = &mut fragment.border_rect;
                    axis.place(rect, output_block + spanner.margin_start);
                    let (origin, position, size) = if vertical {
                        (content_origin_y, &mut rect.y, rect.height)
                    } else {
                        (content_origin_x, &mut rect.x, rect.width)
                    };
                    *position = if inline_reversed {
                        origin + inline_size - spanner.inline - size
                    } else {
                        origin + spanner.inline
                    };
                }
                output_block += spanner.bottom - spanner.top;
                tall_cursor = spanner.bottom;
                used_columns = used_columns.max(1);
                final_children.push(spanner.id);
            }
        }
    }
    if let Some(height) = rows.height.filter(|_| !rows.outer) {
        let height = height.min(rows.outer_end(row_start) - row_start);
        output_block = output_block.max(row_start + height - rows.excess);
    }
    tree.set_children(container, &final_children);
    let info = ColumnInfo {
        count: spec.count as u32,
        used_columns,
        width: spec.width,
        gap: spec.gap,
        content_height: output_block,
        around_columns,
        starts_next_column,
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
