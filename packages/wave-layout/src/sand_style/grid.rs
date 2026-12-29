// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid fields of a Wave box style, filled from a Sand computed style.

use sand::computed::grid::{
    GridAutoFlow as SandAutoFlow, GridLine as SandGridLine, GridStyle as SandGridStyle,
    GridTrackBreadth as SandBreadth, GridTrackList as SandTrackList,
    TrackLength as SandTrackLength, TrackListItem as SandTrackItem, TrackRepeatCount as SandRepeat,
    TrackSize as SandTrackSize,
};
use sand::computed::{self as sc, RareLayout, StyleId, StylePool};
use sand::properties::{ext::ExtValue, PropertyId, CONTAINER_TYPE_INLINE_SIZE, CONTAINER_TYPE_SIZE};
use crate::style_extract::{
    layout_length, BoxStyle, GridArea, GridLine, GridLineNameList, GridRareStyle, GridTrackList,
    LengthPct, NamedGridLine, RareBoxStyle, TrackSize, FLAG_GRID_AUTO_FLOW_COLUMN,
    FLAG_GRID_AUTO_FLOW_DENSE,
};

const MAX_REPEAT_TRACKS: usize = 10_000;

fn map_track(size: &SandTrackSize) -> TrackSize {
    let breadth = |b: &SandBreadth| match b {
        SandBreadth::Auto => TrackSize::Auto,
        SandBreadth::MinContent => TrackSize::MinContent,
        SandBreadth::MaxContent => TrackSize::MaxContent,
        SandBreadth::Px(px) => TrackSize::Px(layout_length(*px)),
        SandBreadth::Pct(pct) => TrackSize::Percent(pct / 100.0),
        SandBreadth::Calc(px, pct) => TrackSize::Calc {
            px: layout_length(*px),
            pct: pct / 100.0,
        },
        SandBreadth::Fr(fr) => TrackSize::Fr(*fr),
        // Sand calc expressions have no Wave counterpart yet.
        SandBreadth::Expr(_) => TrackSize::Px(0.0),
    };
    let length = |l: &SandTrackLength| match l {
        SandTrackLength::Px(px) => LengthPct::Px(layout_length(*px)),
        SandTrackLength::Pct(pct) => LengthPct::Percent(pct / 100.0),
        SandTrackLength::Expr(_) => LengthPct::Px(0.0),
        SandTrackLength::Calc { px, pct } => LengthPct::Calc {
            px: layout_length(*px),
            pct: pct / 100.0,
        },
    };
    match size {
        SandTrackSize::Single(b) => breadth(b),
        SandTrackSize::MinMax(a, b) => {
            TrackSize::MinMax(Box::new(breadth(a)), Box::new(breadth(b)))
        }
        SandTrackSize::FitContent(l) => TrackSize::FitContent(length(l)),
    }
}

fn clamp_i16(v: i32) -> i16 {
    v.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}
fn clamp_u16(v: u32) -> u16 {
    v.min(u16::MAX as u32) as u16
}
fn named_line(name: &str, n: i16, is_span: bool) -> Option<NamedGridLine> {
    (!name.is_empty()).then(|| NamedGridLine {
        name: name.to_owned(),
        line_num: n,
        is_span,
    })
}
fn map_line(line: &SandGridLine) -> (GridLine, Option<NamedGridLine>) {
    match line {
        SandGridLine::Auto => (GridLine::Auto, None),
        SandGridLine::Number(n) => (GridLine::Line(clamp_i16(*n)), None),
        SandGridLine::Span(n) => (GridLine::Span(clamp_u16(*n)), None),
        SandGridLine::Named(name, None) | SandGridLine::Named(name, Some(0)) => {
            (GridLine::Auto, named_line(name, 0, false))
        }
        SandGridLine::Named(name, Some(n)) => {
            let n = clamp_i16(*n);
            (GridLine::Line(n), named_line(name, n, false))
        }
        SandGridLine::SpanNamed(n, name) => (
            GridLine::Span(clamp_u16(*n)),
            named_line(name, clamp_i16(*n as i32), true),
        ),
    }
}

fn split_group(group: &str) -> Vec<String> {
    group.split_ascii_whitespace().map(str::to_owned).collect()
}
fn merge_group(last: &mut Vec<String>, group: &str) {
    if !group.is_empty() {
        last.extend(split_group(group));
    }
}
fn next_name<'a>(names: &'a [String], index: &mut usize) -> &'a str {
    let Some(group) = names.get(*index) else {
        return "";
    };
    *index += 1;
    group.as_str()
}
fn append_name_groups(target: &mut Vec<Vec<String>>, groups: &[Vec<String>], count: usize) {
    for _ in 0..count {
        target.extend(groups.iter().cloned());
    }
}
fn append_repeat_groups(target: &mut Vec<Vec<String>>, groups: &[Vec<String>], count: usize) {
    for _ in 0..count {
        if let (Some(last), Some(first)) = (target.last_mut(), groups.first()) {
            last.extend(first.iter().cloned());
        }
        target.extend(groups.iter().skip(1).cloned());
    }
}
fn push_tracks(
    before: &mut Vec<TrackSize>,
    auto: &mut Option<(bool, Vec<TrackSize>, Vec<TrackSize>)>,
    tracks: &[TrackSize],
) {
    if let Some((_, _, after)) = auto.as_mut() {
        after.extend(tracks.iter().cloned());
    } else {
        before.extend(tracks.iter().cloned());
    }
}

fn convert_tracks(items: &[SandTrackItem], names: &[String]) -> (GridTrackList, GridLineNameList) {
    let mut line_names = GridLineNameList::default();
    let (mut current, mut after) = (vec![Vec::new()], vec![Vec::new()]);
    let (mut after_mode, mut before, mut index) = (false, Vec::new(), 0usize);
    let mut auto: Option<(bool, Vec<TrackSize>, Vec<TrackSize>)> = None;
    for item in items {
        let target = if after_mode { &mut after } else { &mut current };
        let (kind, sizes) = match item {
            SandTrackItem::Track(size) => {
                if let Some(last) = target.last_mut() {
                    merge_group(last, next_name(names, &mut index));
                }
                push_tracks(&mut before, &mut auto, &[map_track(size)]);
                target.push(Vec::new());
                continue;
            }
            SandTrackItem::Repeat(kind, sizes) => (kind, sizes),
        };
        if let Some(last) = target.last_mut() {
            merge_group(last, next_name(names, &mut index));
        }
        let groups: Vec<Vec<String>> = (0..=sizes.len())
            .map(|_| split_group(next_name(names, &mut index)))
            .collect();
        let converted: Vec<TrackSize> = sizes.iter().map(map_track).collect();
        match kind {
            SandRepeat::Count(count) => {
                let count = (*count).min(MAX_REPEAT_TRACKS as u32) as usize;
                for _ in 0..count {
                    push_tracks(&mut before, &mut auto, &converted);
                }
                let target = if after_mode { &mut after } else { &mut current };
                append_repeat_groups(target, &groups, count);
            }
            SandRepeat::AutoFill | SandRepeat::AutoFit => {
                let is_fit = matches!(kind, SandRepeat::AutoFit);
                if line_names.auto_repeat {
                    let target = if after_mode { &mut after } else { &mut current };
                    append_repeat_groups(target, &groups, 1);
                    push_tracks(&mut before, &mut auto, &converted);
                } else {
                    line_names.auto_repeat = true;
                    line_names.auto_fit = is_fit;
                    line_names.before = std::mem::take(&mut current);
                    line_names.repeated = groups;
                    after_mode = true;
                    after = vec![Vec::new()];
                    if auto.is_none() {
                        auto = Some((is_fit, converted, Vec::new()));
                    } else {
                        push_tracks(&mut before, &mut auto, &converted);
                    }
                }
            }
        }
    }
    let target = if after_mode { &mut after } else { &mut current };
    if let Some(last) = target.last_mut() {
        merge_group(last, next_name(names, &mut index));
    }
    if after_mode {
        line_names.after = after;
    } else {
        line_names.before = current;
    }
    let list = match auto {
        Some((auto_fit, repeated, after)) => GridTrackList::AutoRepeat {
            auto_fit,
            before: before.into(),
            repeated: repeated.into(),
            after: after.into(),
        },
        None => GridTrackList::Tracks(before.into()),
    };
    (list, line_names)
}

fn parse_groups(body: &str) -> Vec<Vec<String>> {
    let (mut groups, mut rest) = (Vec::new(), body.trim());
    while let Some(inner) = rest.strip_prefix('[') {
        let Some(end) = inner.find(']') else {
            break;
        };
        groups.push(split_group(&inner[..end]));
        rest = inner[end + 1..].trim_start();
    }
    groups
}

fn subgrid_names(names: &[String]) -> GridLineNameList {
    let mut out = GridLineNameList {
        subgrid: true,
        ..GridLineNameList::default()
    };
    let (mut after, mut after_mode) = (Vec::new(), false);
    for entry in names {
        let repeat = entry
            .strip_prefix("repeat(")
            .and_then(|rest| rest.strip_suffix(')'));
        let Some(rest) = repeat else {
            let group = split_group(entry);
            if after_mode {
                after.push(group);
            } else {
                out.before.push(group);
            }
            continue;
        };
        let Some((count, body)) = rest.split_once(',') else {
            continue;
        };
        let groups = parse_groups(body);
        match count.trim() {
            "auto-fill" | "auto-fit" => {
                if out.auto_repeat {
                    append_name_groups(&mut after, &groups, 1);
                } else {
                    out.auto_repeat = true;
                    out.repeated = groups;
                    after_mode = true;
                }
            }
            text => {
                let Ok(count) = text.parse::<u32>() else {
                    continue;
                };
                let count = count.min(MAX_REPEAT_TRACKS as u32) as usize;
                let target = if after_mode {
                    &mut after
                } else {
                    &mut out.before
                };
                append_name_groups(target, &groups, count);
            }
        }
    }
    if after_mode {
        out.after = after;
    }
    out
}

fn axis(
    list: &SandTrackList,
    names: &[String],
    allowed: bool,
) -> (GridTrackList, GridLineNameList) {
    match list {
        SandTrackList::None => (GridTrackList::default(), GridLineNameList::default()),
        SandTrackList::Subgrid => {
            let tracks = if allowed {
                GridTrackList::Subgrid
            } else {
                GridTrackList::default()
            };
            (tracks, subgrid_names(names))
        }
        SandTrackList::Tracks(items) => convert_tracks(items, names),
    }
}

fn auto_is_plain(tracks: &[SandTrackSize]) -> bool {
    tracks.len() <= 1
        && tracks.first().map_or(true, |t| {
            matches!(t, SandTrackSize::Single(SandBreadth::Auto))
        })
}
fn is_plain(grid: &SandGridStyle) -> bool {
    grid.template_columns == SandTrackList::None
        && grid.template_rows == SandTrackList::None
        && grid.areas.is_empty()
        && grid.area_rows == 0
        && grid.area_cols == 0
        && auto_is_plain(&grid.auto_columns)
        && auto_is_plain(&grid.auto_rows)
        && [
            &grid.col_start,
            &grid.col_end,
            &grid.row_start,
            &grid.row_end,
        ]
        .iter()
        .all(|line| matches!(line, SandGridLine::Auto))
}
fn line_names_present(list: &GridLineNameList) -> bool {
    let present = |groups: &[Vec<String>]| groups.iter().any(|group| !group.is_empty());
    present(&list.before) || present(&list.repeated) || present(&list.after)
}
fn contain_layout_or_paint(value: Option<&ExtValue>) -> bool {
    let word = |w: &str| matches!(w, "layout" | "paint" | "strict" | "content");
    match value {
        Some(ExtValue::Keyword(w)) => word(w),
        Some(ExtValue::List { items, .. }) => items
            .iter()
            .any(|i| matches!(i, ExtValue::Keyword(w) if word(w))),
        _ => false,
    }
}
fn subgrid_allowed(pool: &StylePool, style: &sc::ComputedBox, rare: &RareLayout) -> bool {
    !matches!(
        style.position,
        sc::PositionKind::Absolute | sc::PositionKind::Fixed
    ) && !contain_layout_or_paint(pool.ext_value(style.ext, PropertyId::Contain))
        && rare.container_type & (CONTAINER_TYPE_SIZE | CONTAINER_TYPE_INLINE_SIZE) == 0
}

/// Fill the grid fields of one Wave style from a Sand style.
pub(crate) fn fill(
    pool: &StylePool,
    style: StyleId,
    _out: &mut BoxStyle,
    rare: &mut RareBoxStyle,
    flags: &mut u32,
) {
    let computed = pool.get(style);
    let rare_layout = pool.rare_layout(computed.rare_layout);
    let grid_style = pool.grid(rare_layout.grid);
    *flags &= !(FLAG_GRID_AUTO_FLOW_COLUMN | FLAG_GRID_AUTO_FLOW_DENSE);
    if matches!(
        grid_style.auto_flow,
        SandAutoFlow::Column | SandAutoFlow::ColumnDense
    ) {
        *flags |= FLAG_GRID_AUTO_FLOW_COLUMN;
    }
    if matches!(
        grid_style.auto_flow,
        SandAutoFlow::RowDense | SandAutoFlow::ColumnDense
    ) {
        *flags |= FLAG_GRID_AUTO_FLOW_DENSE;
    }
    if is_plain(grid_style) {
        rare.grid = None;
        return;
    }
    let allowed = subgrid_allowed(pool, computed, rare_layout);
    let (template_columns, col_names) = axis(
        &grid_style.template_columns,
        &grid_style.template_column_names,
        allowed,
    );
    let (template_rows, row_names) = axis(
        &grid_style.template_rows,
        &grid_style.template_row_names,
        allowed,
    );
    let mut auto_columns: Vec<TrackSize> = grid_style.auto_columns.iter().map(map_track).collect();
    let mut auto_rows: Vec<TrackSize> = grid_style.auto_rows.iter().map(map_track).collect();
    let auto_column = auto_columns.first().cloned().unwrap_or(TrackSize::Auto);
    let auto_row = auto_rows.first().cloned().unwrap_or(TrackSize::Auto);
    for tracks in [&mut auto_columns, &mut auto_rows] {
        if tracks.len() <= 1 {
            tracks.clear();
        }
    }
    let (col_start, col_start_named) = map_line(&grid_style.col_start);
    let (col_end, col_end_named) = map_line(&grid_style.col_end);
    let (row_start, row_start_named) = map_line(&grid_style.row_start);
    let (row_end, row_end_named) = map_line(&grid_style.row_end);
    let areas = grid_style
        .areas
        .iter()
        .map(|area| GridArea {
            name: area.name.clone(),
            col_start: area.col_start,
            col_end: area.col_end,
            row_start: area.row_start,
            row_end: area.row_end,
        })
        .collect();
    let grid = GridRareStyle {
        template_columns,
        template_rows,
        auto_column,
        auto_row,
        column_line: (col_start, col_end),
        row_line: (row_start, row_end),
        col_names,
        row_names,
        areas,
        area_extent: (
            u16::try_from(grid_style.area_cols).unwrap_or(u16::MAX),
            u16::try_from(grid_style.area_rows).unwrap_or(u16::MAX),
        ),
        auto_columns,
        auto_rows,
        col_start: col_start_named,
        col_end: col_end_named,
        row_start: row_start_named,
        row_end: row_end_named,
    };
    let unnamed_default = GridRareStyle {
        col_names: grid.col_names.clone(),
        row_names: grid.row_names.clone(),
        ..GridRareStyle::default()
    };
    let has_names = line_names_present(&grid.col_names) || line_names_present(&grid.row_names);
    rare.grid = if has_names || grid != unnamed_default {
        Some(Box::new(grid))
    } else {
        None
    };
}
