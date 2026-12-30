// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid item placement into rows and columns.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::style_extract::BoxStyle;

use super::{Axis, GridSize, Item, MAX_GRID_LINE};

pub(super) type RowSpans = SmallVec<[(usize, usize); 2]>;

pub(super) struct Occupancy {
    /// Rows grow on demand.
    pub(super) spans: Vec<RowSpans>,
    pub(super) rows: usize,
    pub(super) cols: usize,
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
pub(super) struct SlotSearch {
    pub(super) fixed_row: Option<usize>,
    pub(super) fixed_column: Option<usize>,
    pub(super) row_span: usize,
    pub(super) column_span: usize,
    pub(super) column_flow: bool,
    pub(super) start: (usize, usize),
    pub(super) origin: (usize, usize),
    pub(super) minor: usize,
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
    pub(super) fn mark(&mut self, r: usize, c: usize, rs: usize, cs: usize) {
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
    pub(super) fn blocked(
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
pub(super) fn find_slot(occ: &Occupancy, input: SlotSearch) -> Option<(usize, usize)> {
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
pub(super) fn normalize(v: isize, offset: usize, span: usize) -> usize {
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
