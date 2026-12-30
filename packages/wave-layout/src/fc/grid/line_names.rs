// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Expanding and merging grid line names, including subgrid slices.

use crate::style_extract::{BoxStyle, GridLineNameList};

use super::{area_extent, Axis};

pub(super) fn expand_line_names(raw: &GridLineNameList, auto_count: usize) -> Vec<Vec<String>> {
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

pub(super) fn subgrid_line_names(style: &BoxStyle, axis: Axis, span: usize) -> Vec<Vec<String>> {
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

pub(super) fn slice_line_names(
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
pub(super) fn merge_subgrid_names(
    mut inherited: Vec<Vec<String>>,
    own: Vec<Vec<String>>,
) -> Vec<Vec<String>> {
    let Some(last) = inherited.len().checked_sub(1) else {
        return inherited;
    };
    for (idx, list) in own.into_iter().enumerate() {
        inherited[idx.min(last)].extend(list);
    }
    inherited
}
pub(super) fn collapse_auto_fit_names(names: &mut Vec<Vec<String>>, keep: &[bool]) {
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
