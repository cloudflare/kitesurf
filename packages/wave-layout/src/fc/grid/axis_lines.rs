// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid line names, line index resolution, and axis placement clamping.

use rustc_hash::FxHashMap;

use crate::style_extract::{GridLine, GridRareStyle, NamedGridLine};

use super::{Axis, Item, Placement, MAX_GRID_LINE};

/// Line indices per name, in increasing order, built once per grid axis.
#[derive(Default)]
pub(crate) struct LineIndex<'a> {
    lines: usize,
    by_name: FxHashMap<&'a str, Vec<isize>>,
}

impl<'a> LineIndex<'a> {
    pub(super) fn new(names: &'a [Vec<String>]) -> Self {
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

    pub(super) fn get(&self, name: &str) -> &[isize] {
        match self.by_name.get(name) {
            Some(lines) => lines,
            None => &[],
        }
    }
}

pub(super) enum AxisLine {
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
pub(super) fn clamp_to_subgrid(placement: Placement, count: usize) -> Placement {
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

pub(super) fn clamp_placed(items: &mut [Item], axis: Axis, count: usize) {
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

pub(super) fn axis_line(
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

pub(super) fn named_span_forward(
    start: isize,
    count: usize,
    name: &str,
    names: &LineIndex<'_>,
) -> usize {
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

pub(super) fn named_span_backward(
    end: isize,
    count: usize,
    name: &str,
    names: &LineIndex<'_>,
) -> usize {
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
