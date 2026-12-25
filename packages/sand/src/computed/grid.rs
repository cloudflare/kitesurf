// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Standalone CSS Grid style types and bounded parsers.

#![forbid(unsafe_code)]

use std::hash::{Hash, Hasher};

use rustc_hash::FxHashMap;

use crate::computed::types::canon_f32;
use crate::computed::LengthPct;
use crate::limits::StyleLimits;
use crate::values::{parse_length_or_pct, EvalContext, ResolvedLengthPct};

/// Maximum repeat() iteration count accepted by the parser.
pub const MAX_REPEAT: u16 = 10_000;

#[derive(Clone, Debug, PartialEq)]
pub enum GridTrackBreadth {
    Auto,
    MinContent,
    MaxContent,
    Px(f32),
    Pct(f32),
    Fr(f32),
}

impl Eq for GridTrackBreadth {}

impl Hash for GridTrackBreadth {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        let value = match self {
            Self::Auto | Self::MinContent | Self::MaxContent => 0.0,
            Self::Px(v) | Self::Pct(v) | Self::Fr(v) => *v,
        };
        canon_f32(value).to_bits().hash(state);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TrackSize {
    Single(GridTrackBreadth),
    MinMax(GridTrackBreadth, GridTrackBreadth),
    FitContent(LengthPct),
}

impl Eq for TrackSize {}

impl Hash for TrackSize {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Single(breadth) => breadth.hash(state),
            Self::MinMax(min, max) => (min, max).hash(state),
            Self::FitContent(value) => hash_length_pct(state, value),
        }
    }
}

fn hash_length_pct<H: Hasher>(state: &mut H, value: &LengthPct) {
    let (tag, first, second) = match value {
        LengthPct::Px(v) => (0u8, *v, 0.0),
        LengthPct::Pct(v) => (1u8, 0.0, *v),
        LengthPct::Calc { px, pct } => (2u8, *px, *pct),
        LengthPct::Expr(id) => {
            state.write_u8(3);
            state.write_u32(id.0);
            return;
        }
    };
    (tag, canon_f32(first).to_bits(), canon_f32(second).to_bits()).hash(state);
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TrackRepeatCount {
    Count(u16),
    AutoFill,
    AutoFit,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum TrackListItem {
    Track(TrackSize),
    Repeat(TrackRepeatCount, Vec<TrackSize>),
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum GridTrackList {
    #[default]
    None,
    Subgrid,
    Tracks(Vec<TrackListItem>),
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum GridLine {
    #[default]
    Auto,
    Number(i32),
    Span(u16),
    Named(String, Option<i32>),
    SpanNamed(u16, String),
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum GridAutoFlow {
    #[default]
    Row,
    Column,
    RowDense,
    ColumnDense,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct GridTemplateArea {
    pub name: String,
    pub row_start: u16,
    pub row_end: u16,
    pub col_start: u16,
    pub col_end: u16,
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct GridStyle {
    pub template_columns: GridTrackList,
    pub template_rows: GridTrackList,
    pub auto_columns: Vec<TrackSize>,
    pub auto_rows: Vec<TrackSize>,
    pub auto_flow: GridAutoFlow,
    pub areas: Vec<GridTemplateArea>,
    pub row_start: GridLine,
    pub row_end: GridLine,
    pub col_start: GridLine,
    pub col_end: GridLine,
}

fn split_top_level(input: &str, max_tokens: usize) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut has_start = false;
    for (i, byte) in input.bytes().enumerate() {
        let boundary = byte.is_ascii_whitespace() && depth == 0;
        if boundary && has_start {
            out.push(input.get(start..i)?);
            (out.len() <= max_tokens).then_some(())?;
            has_start = false;
        } else if !boundary {
            depth = match byte {
                b'(' | b'[' => depth + 1,
                b')' | b']' => depth.checked_sub(1)?,
                _ => depth,
            };
            if !has_start {
                start = i;
                has_start = true;
            }
        }
    }
    (depth == 0).then_some(())?;
    if has_start {
        out.push(input.get(start..)?);
        (out.len() <= max_tokens).then_some(())?;
    }
    Some(out)
}

fn split_pair(input: &str) -> Option<(&str, &str)> {
    let parts = split_commas(input)?;
    match parts.as_slice() {
        [first, second] => Some((*first, *second)),
        _ => None,
    }
}

fn split_commas(input: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, byte) in input.bytes().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.checked_sub(1)?,
            b',' if depth == 0 => {
                parts.push(input.get(start..i)?);
                start = i + 1;
            }
            _ => {}
        }
    }
    (depth == 0).then_some(())?;
    parts.push(input.get(start..)?);
    Some(parts)
}

fn split_function(token: &str) -> Option<(&str, &str)> {
    let open = token.find('(')?;
    let name = token.get(..open)?;
    let inner = token.strip_suffix(')')?.get(open + 1..)?;
    (!name.is_empty() && !name.bytes().any(|b| b.is_ascii_whitespace())).then_some(())?;
    Some((name, inner))
}

fn parse_fr(input: &str) -> Option<f32> {
    let bytes = input.as_bytes();
    let suffix = bytes.get(bytes.len().checked_sub(2)?..)?;
    suffix.eq_ignore_ascii_case(b"fr").then_some(())?;
    let value = input.get(..bytes.len() - 2)?.parse::<f32>().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

fn resolved_to_breadth(value: ResolvedLengthPct) -> Option<GridTrackBreadth> {
    let (px, pct, kind) = match value {
        ResolvedLengthPct::Px(px) => (px, 0.0, 0u8),
        ResolvedLengthPct::Pct(pct) => (0.0, pct, 1u8),
        ResolvedLengthPct::Calc { px, pct } => (px, pct, 2u8),
    };
    (px.is_finite() && pct.is_finite() && px >= 0.0 && pct >= 0.0).then_some(())?;
    match kind {
        0 => Some(GridTrackBreadth::Px(px)),
        1 => Some(GridTrackBreadth::Pct(pct)),
        _ if pct == 0.0 => Some(GridTrackBreadth::Px(px)),
        _ if px == 0.0 => Some(GridTrackBreadth::Pct(pct)),
        _ => None,
    }
}

fn parse_breadth(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<GridTrackBreadth> {
    let token = Some(input.trim()).filter(|token| !token.is_empty())?;
    match token.to_ascii_lowercase().as_str() {
        "auto" => return Some(GridTrackBreadth::Auto),
        "min-content" => return Some(GridTrackBreadth::MinContent),
        "max-content" => return Some(GridTrackBreadth::MaxContent),
        _ => {}
    }
    parse_fr(token)
        .map(GridTrackBreadth::Fr)
        .or_else(|| resolved_to_breadth(parse_length_or_pct(token, ctx, limits)?))
}

fn parse_length_pct(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<LengthPct> {
    match parse_length_or_pct(input.trim(), ctx, limits)? {
        ResolvedLengthPct::Px(px) if px.is_finite() && px >= 0.0 => Some(LengthPct::Px(px)),
        ResolvedLengthPct::Pct(pct) if pct.is_finite() && pct >= 0.0 => Some(LengthPct::Pct(pct)),
        ResolvedLengthPct::Calc { px, pct }
            if px.is_finite() && pct.is_finite() && px >= 0.0 && pct >= 0.0 =>
        {
            Some(LengthPct::Calc { px, pct })
        }
        _ => None,
    }
}

#[cold]
#[inline(never)]
fn parse_minmax(inner: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<TrackSize> {
    let (min_raw, max_raw) = split_pair(inner)?;
    let min = parse_breadth(min_raw, ctx, limits)?;
    (!matches!(min, GridTrackBreadth::Fr(_))).then_some(())?;
    Some(TrackSize::MinMax(min, parse_breadth(max_raw, ctx, limits)?))
}

#[cold]
#[inline(never)]
fn parse_track_size(token: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<TrackSize> {
    match split_function(token) {
        Some((name, inner)) if name.eq_ignore_ascii_case("minmax") => {
            parse_minmax(inner, ctx, limits)
        }
        Some((name, inner)) if name.eq_ignore_ascii_case("fit-content") => {
            parse_length_pct(inner, ctx, limits).map(TrackSize::FitContent)
        }
        Some(_) => None,
        None => parse_breadth(token, ctx, limits).map(TrackSize::Single),
    }
}

fn parse_repeat_count(input: &str) -> Option<TrackRepeatCount> {
    let token = input.trim();
    match token.to_ascii_lowercase().as_str() {
        "auto-fill" => return Some(TrackRepeatCount::AutoFill),
        "auto-fit" => return Some(TrackRepeatCount::AutoFit),
        _ => {}
    }
    let count = token.parse::<u32>().ok()?;
    (1..=u32::from(MAX_REPEAT)).contains(&count).then_some(())?;
    u16::try_from(count).ok().map(TrackRepeatCount::Count)
}

#[cold]
#[inline(never)]
fn parse_repeat(inner: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<TrackListItem> {
    let (count_raw, tracks_raw) = split_pair(inner)?;
    let count = parse_repeat_count(count_raw)?;
    let tokens = split_top_level(tracks_raw, limits.max_tokens)?;
    (!tokens.is_empty()).then_some(())?;
    let mut tracks = Vec::with_capacity(tokens.len());
    for token in tokens {
        if token.starts_with('[') {
            parse_line_name_list(token)?;
            continue;
        }
        tracks.push(parse_track_size(token, ctx, limits)?);
    }
    (!tracks.is_empty()).then_some(TrackListItem::Repeat(count, tracks))
}

fn parse_line_name_list(token: &str) -> Option<()> {
    let inner = token.strip_prefix('[')?.strip_suffix(']')?;
    inner
        .split_ascii_whitespace()
        .all(is_grid_line_name)
        .then_some(())
}

fn parse_subgrid_line_names(token: &str) -> Option<()> {
    if token.starts_with('[') {
        return parse_line_name_list(token);
    }
    let (name, inner) = split_function(token)?;
    if !name.eq_ignore_ascii_case("repeat") {
        return None;
    }
    let (count_raw, names_raw) = split_pair(inner)?;
    let count = parse_repeat_count(count_raw)?;
    (!matches!(count, TrackRepeatCount::AutoFit)).then_some(())?;
    names_raw
        .split_ascii_whitespace()
        .all(|part| parse_line_name_list(part).is_some())
        .then_some(())
}

#[cold]
#[inline(never)]
pub fn parse_track_list(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<GridTrackList> {
    let trimmed = Some(input.trim()).filter(|text| !text.is_empty())?;
    match trimmed.to_ascii_lowercase().as_str() {
        "none" => return Some(GridTrackList::None),
        "subgrid" => return Some(GridTrackList::Subgrid),
        _ => {}
    }
    let tokens = split_top_level(trimmed, limits.max_tokens)?;
    (!tokens.is_empty()).then_some(())?;
    if tokens[0].eq_ignore_ascii_case("subgrid") {
        let names = tokens.get(1..)?;
        names
            .iter()
            .map(|token| parse_subgrid_line_names(token))
            .collect::<Option<Vec<_>>>()?;
        return Some(GridTrackList::Subgrid);
    }
    let mut items = Vec::with_capacity(tokens.len());
    for token in tokens {
        if token.starts_with('[') {
            parse_line_name_list(token)?;
            continue;
        }
        let item = match split_function(token) {
            Some((name, inner)) if name.eq_ignore_ascii_case("repeat") => {
                parse_repeat(inner, ctx, limits)?
            }
            _ => TrackListItem::Track(parse_track_size(token, ctx, limits)?),
        };
        items.push(item);
    }
    (!items.is_empty()).then_some(GridTrackList::Tracks(items))
}

fn valid_ident(token: &str) -> bool {
    let mut chars = token.chars();
    let first = chars.next();
    let first_ok = matches!(first, Some(c) if c.is_alphabetic() || c == '_' || c == '-');
    let second_ok = match first {
        Some('-') => {
            token != "--"
                && matches!(chars.next(), Some(c) if c.is_alphabetic() || c == '_' || c == '-')
        }
        _ => true,
    };
    first_ok && second_ok && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

fn is_grid_line_name(token: &str) -> bool {
    valid_ident(token) && !token.eq_ignore_ascii_case("auto") && !token.eq_ignore_ascii_case("span")
}

fn parse_single_grid_line(token: &str) -> Option<GridLine> {
    if token.eq_ignore_ascii_case("auto") {
        return Some(GridLine::Auto);
    }
    match token.parse::<i32>() {
        Ok(number) => (number != 0).then_some(GridLine::Number(number)),
        Err(_) => is_grid_line_name(token).then(|| GridLine::Named(token.to_owned(), None)),
    }
}

fn finish_grid_line(span: bool, number: Option<i32>, name: Option<&str>) -> Option<GridLine> {
    if !span {
        return match (number, name) {
            (Some(value), Some(name)) => Some(GridLine::Named(name.to_owned(), Some(value))),
            (Some(value), None) => Some(GridLine::Number(value)),
            (None, Some(name)) => Some(GridLine::Named(name.to_owned(), None)),
            (None, None) => None,
        };
    }
    (number.is_some() || name.is_some()).then_some(())?;
    let count = match number {
        Some(value) if (1..=i32::from(u16::MAX)).contains(&value) => u16::try_from(value).ok()?,
        Some(_) => return None,
        None => 1,
    };
    Some(match name {
        Some(name) => GridLine::SpanNamed(count, name.to_owned()),
        None => GridLine::Span(count),
    })
}

fn parse_multi_grid_line(tokens: &[&str]) -> Option<GridLine> {
    let mut span = false;
    let mut number: Option<i32> = None;
    let mut name: Option<&str> = None;
    for token in tokens {
        if token.eq_ignore_ascii_case("span") {
            (!span).then_some(())?;
            span = true;
        } else if let Ok(value) = token.parse::<i32>() {
            (value != 0 && number.is_none()).then_some(())?;
            number = Some(value);
        } else if is_grid_line_name(token) {
            name.is_none().then_some(())?;
            name = Some(token);
        } else {
            return None;
        }
    }
    finish_grid_line(span, number, name)
}

#[cold]
#[inline(never)]
pub fn parse_grid_line(input: &str) -> Option<GridLine> {
    let tokens: Vec<&str> = input.split_ascii_whitespace().take(4).collect();
    match tokens.len() {
        1 => parse_single_grid_line(tokens[0]),
        2 | 3 => parse_multi_grid_line(&tokens),
        _ => None,
    }
}

#[cold]
#[inline(never)]
pub fn parse_grid_auto_flow(input: &str) -> Option<GridAutoFlow> {
    let lower = input.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split_ascii_whitespace().take(3).collect();
    match tokens.as_slice() {
        ["row"] => Some(GridAutoFlow::Row),
        ["column"] => Some(GridAutoFlow::Column),
        ["dense"] | ["row", "dense"] | ["dense", "row"] => Some(GridAutoFlow::RowDense),
        ["column", "dense"] | ["dense", "column"] => Some(GridAutoFlow::ColumnDense),
        _ => None,
    }
}

fn parse_area_rows(input: &str) -> Option<Vec<&str>> {
    let bytes = input.as_bytes();
    let mut rows = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let quote = bytes[i];
        (quote == b'"' || quote == b'\'').then_some(())?;
        let start = i + 1;
        i += 1;
        while i < bytes.len() && bytes[i] != quote {
            (bytes[i] != b'\n' && bytes[i] != b'\r').then_some(())?;
            i += usize::from(bytes[i] == b'\\') + 1;
        }
        (i < bytes.len()).then_some(())?;
        rows.push(input.get(start..i)?);
        i += 1;
    }
    (!rows.is_empty()).then_some(rows)
}

#[cold]
#[inline(never)]
pub fn parse_grid_template_areas(input: &str) -> Option<Vec<GridTemplateArea>> {
    let trimmed = input.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let rows = parse_area_rows(trimmed)?;
    let max_lines = usize::from(u16::MAX) - 1;
    (rows.len() <= max_lines).then_some(())?;
    let mut areas: Vec<GridTemplateArea> = Vec::new();
    let mut counts: Vec<u32> = Vec::new();
    let mut indices: FxHashMap<String, usize> = FxHashMap::default();
    let mut columns = 0usize;
    for (row_index, row) in rows.iter().enumerate() {
        let cells: Vec<&str> = row.split_ascii_whitespace().collect();
        (!cells.is_empty() && (columns == 0 || cells.len() == columns)).then_some(())?;
        columns = columns.max(cells.len());
        (columns <= max_lines).then_some(())?;
        let row_start = u16::try_from(row_index + 1).ok()?;
        let row_end = u16::try_from(row_index + 2).ok()?;
        for (col_index, cell) in cells.iter().enumerate() {
            if cell.bytes().all(|byte| byte == b'.') {
                continue;
            }
            valid_ident(cell).then_some(())?;
            let col_start = u16::try_from(col_index + 1).ok()?;
            let col_end = u16::try_from(col_index + 2).ok()?;
            if let Some(&index) = indices.get(*cell) {
                let area = areas.get_mut(index)?;
                area.row_start = area.row_start.min(row_start);
                area.row_end = area.row_end.max(row_end);
                area.col_start = area.col_start.min(col_start);
                area.col_end = area.col_end.max(col_end);
                *counts.get_mut(index)? += 1;
            } else {
                let owned = (*cell).to_owned();
                indices.insert(owned.clone(), areas.len());
                areas.push(GridTemplateArea {
                    name: owned,
                    row_start,
                    row_end,
                    col_start,
                    col_end,
                });
                counts.push(1);
            }
        }
    }
    for (area, &count) in areas.iter().zip(counts.iter()) {
        let height = u32::from(area.row_end - area.row_start);
        let width = u32::from(area.col_end - area.col_start);
        (count == height * width).then_some(())?;
    }
    Some(areas)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval() -> (EvalContext, StyleLimits) {
        (EvalContext::default(), StyleLimits::default())
    }

    #[test]
    fn parses_track_list_keywords_and_repeats() {
        let (c, l) = eval();
        assert_eq!(parse_track_list("none", &c, &l), Some(GridTrackList::None));
        assert_eq!(
            parse_track_list("subgrid", &c, &l),
            Some(GridTrackList::Subgrid)
        );
        let auto_fill = parse_track_list("repeat(auto-fill, minmax(100px, 1fr))", &c, &l);
        let repeated = vec![TrackSize::MinMax(
            GridTrackBreadth::Px(100.0),
            GridTrackBreadth::Fr(1.0),
        )];
        let expected = GridTrackList::Tracks(vec![TrackListItem::Repeat(
            TrackRepeatCount::AutoFill,
            repeated,
        )]);
        assert_eq!(auto_fill, Some(expected));
        let fixed = parse_track_list("repeat(2, 100px 1fr) 50%", &c, &l);
        let expected = GridTrackList::Tracks(vec![
            TrackListItem::Repeat(
                TrackRepeatCount::Count(2),
                vec![
                    TrackSize::Single(GridTrackBreadth::Px(100.0)),
                    TrackSize::Single(GridTrackBreadth::Fr(1.0)),
                ],
            ),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Pct(50.0))),
        ]);
        assert_eq!(fixed, Some(expected));
    }

    #[test]
    fn parses_subgrid_with_line_names() {
        let (c, l) = eval();
        let named = parse_track_list("subgrid [a] [b]", &c, &l);
        assert_eq!(named, Some(GridTrackList::Subgrid));
        let repeated = parse_track_list("SUBGRID [a] [b] repeat(2, [c])", &c, &l);
        assert_eq!(repeated, Some(GridTrackList::Subgrid));
        assert_eq!(parse_track_list("subgrid 1fr", &c, &l), None);
        assert_eq!(parse_track_list("subgrid repeat(2, 1fr)", &c, &l), None);
    }

    #[test]
    fn parses_fit_content_and_track_sizes() {
        let (c, l) = eval();
        let fit = parse_track_list("fit-content(50%)", &c, &l);
        let expected = GridTrackList::Tracks(vec![TrackListItem::Track(TrackSize::FitContent(
            LengthPct::Pct(50.0),
        ))]);
        assert_eq!(fit, Some(expected));
        let sizes = parse_track_list("auto min-content max-content 2em 3fr", &c, &l);
        let expected = GridTrackList::Tracks(vec![
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Auto)),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::MinContent)),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::MaxContent)),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Px(32.0))),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Fr(3.0))),
        ]);
        assert_eq!(sizes, Some(expected));
        assert_eq!(parse_track_list("minmax(1fr, 10px)", &c, &l), None);
    }

    #[test]
    fn caps_repeat_count_and_rejects_bad_syntax() {
        let (c, l) = eval();
        assert_eq!(parse_track_list("repeat(1000000, 1fr)", &c, &l), None);
        assert_eq!(parse_track_list("repeat(10001, 1fr)", &c, &l), None);
        assert_eq!(parse_track_list("repeat(0, 1fr)", &c, &l), None);
        let max = parse_track_list("repeat(10000, 1fr)", &c, &l);
        let expected = GridTrackList::Tracks(vec![TrackListItem::Repeat(
            TrackRepeatCount::Count(10_000),
            vec![TrackSize::Single(GridTrackBreadth::Fr(1.0))],
        )]);
        assert_eq!(max, Some(expected));
        assert_eq!(parse_track_list("repeat(2, repeat(2, 1fr))", &c, &l), None);
        assert_eq!(parse_track_list("repeat(auto-fill, 1fr", &c, &l), None);
    }

    #[test]
    fn parses_grid_lines_and_auto_flow() {
        assert_eq!(parse_grid_line("auto"), Some(GridLine::Auto));
        assert_eq!(parse_grid_line("3"), Some(GridLine::Number(3)));
        assert_eq!(parse_grid_line("0"), None);
        let named = Some(GridLine::Named("header-start".to_owned(), None));
        assert_eq!(parse_grid_line("header-start"), named);
        let named_two = Some(GridLine::Named("header-start".to_owned(), Some(2)));
        assert_eq!(parse_grid_line("2 header-start"), named_two);
        assert_eq!(parse_grid_line("span 2"), Some(GridLine::Span(2)));
        let spanned = Some(GridLine::SpanNamed(2, "header".to_owned()));
        assert_eq!(parse_grid_line("span 2 header"), spanned);
        assert_eq!(parse_grid_line("header span 2"), spanned);
        assert_eq!(parse_grid_line("span 0 header"), None);
        assert_eq!(
            parse_grid_auto_flow("row dense"),
            Some(GridAutoFlow::RowDense)
        );
        assert_eq!(parse_grid_auto_flow("dense"), Some(GridAutoFlow::RowDense));
        assert_eq!(
            parse_grid_auto_flow("dense column"),
            Some(GridAutoFlow::ColumnDense)
        );
        assert_eq!(parse_grid_auto_flow("row column"), None);
    }

    #[test]
    fn parses_rectangular_template_areas() {
        let areas = parse_grid_template_areas("\"a a\" \"b c\"").unwrap();
        assert_eq!(areas.len(), 3);
        let find = |name: &str| areas.iter().find(|a| a.name == name).unwrap().clone();
        assert_eq!(find("a").row_start, 1);
        assert_eq!(find("a").row_end, 2);
        assert_eq!(find("a").col_start, 1);
        assert_eq!(find("a").col_end, 3);
        assert_eq!(find("b").col_end, 2);
        assert_eq!(parse_grid_template_areas("\"a a\" \"a\""), None);
        assert_eq!(parse_grid_template_areas("\"a b\" \"b a\""), None);
        assert_eq!(parse_grid_template_areas("\"a .\" \"a a\""), None);
        assert_eq!(parse_grid_template_areas("none"), Some(Vec::new()));
        assert_eq!(parse_grid_template_areas("\" . \""), Some(Vec::new()));
        assert_eq!(parse_grid_template_areas(""), None);
    }
}
