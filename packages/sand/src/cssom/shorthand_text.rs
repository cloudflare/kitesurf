// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Canonical shorthand text from longhand value texts.

use crate::computed::grid::{parse_grid_line_with, GridLine};
use crate::computed::serialize::fmt_grid_line;
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::Input;
use crate::properties::{longhands_for, parse_css_wide, CssWideKeyword, ShorthandId};
use crate::values::calc::EvalContext;
use ShorthandId::*;

#[derive(Clone, Copy)]
enum Kind {
    Sides,
    Pair,
    Line,
    LinePair,
    Border,
    BorderImage,
    Radius,
    Flex,
    FlexFlow,
    ListStyle,
    Columns,
    TextDecoration,
    Grid,
    GridTemplate,
    GridLine,
    GridArea,
    Background,
    Font,
}

fn kind(shorthand: ShorthandId) -> Option<Kind> {
    Some(match shorthand {
        Margin | Padding | Inset | BorderWidth | BorderStyle | BorderColor | ScrollMargin
        | ScrollPadding => Kind::Sides,
        Overflow | Gap | GridGap | MarginInline | MarginBlock | PaddingInline | PaddingBlock
        | InsetInline | InsetBlock | PlaceContent | PlaceItems | PlaceSelf => Kind::Pair,
        BorderTop | BorderRight | BorderBottom | BorderLeft | Outline | ColumnRule => Kind::Line,
        BorderBlock | BorderInline => Kind::LinePair,
        Border => Kind::Border,
        BorderImage => Kind::BorderImage,
        BorderRadius => Kind::Radius,
        Flex => Kind::Flex,
        FlexFlow => Kind::FlexFlow,
        ListStyle => Kind::ListStyle,
        Columns => Kind::Columns,
        TextDecoration => Kind::TextDecoration,
        Grid => Kind::Grid,
        GridTemplate => Kind::GridTemplate,
        GridColumn | GridRow => Kind::GridLine,
        GridArea => Kind::GridArea,
        Background => Kind::Background,
        Font => Kind::Font,
        _ => return None,
    })
}

/// Supported shorthands, largest longhand group first for `css_text`.
pub(crate) const SUPPORTED_SHORTHANDS: &[ShorthandId] = &[
    Font,
    Border,
    Background,
    BorderBlock,
    BorderInline,
    Grid,
    BorderImage,
    BorderWidth,
    BorderStyle,
    BorderColor,
    BorderRadius,
    Margin,
    Padding,
    Inset,
    ScrollMargin,
    ScrollPadding,
    TextDecoration,
    Columns,
    GridArea,
    BorderTop,
    BorderRight,
    BorderBottom,
    BorderLeft,
    Outline,
    ColumnRule,
    Flex,
    ListStyle,
    GridTemplate,
    Overflow,
    Gap,
    GridColumn,
    GridRow,
    MarginInline,
    MarginBlock,
    PaddingInline,
    PaddingBlock,
    InsetInline,
    InsetBlock,
    PlaceContent,
    PlaceItems,
    PlaceSelf,
    FlexFlow,
];

/// Serialize one shorthand from its longhand texts in `longhands_for` order.
pub fn shorthand_text(shorthand: ShorthandId, values: &[&str]) -> Option<String> {
    if values.len() != longhands_for(shorthand).len() {
        return None;
    }
    let kind = kind(shorthand)?;
    let keyword = common_wide(values)
        .filter(|keyword| !matches!(kind, Kind::BorderImage) || *keyword != "initial");
    if let Some(keyword) = keyword {
        return Some(keyword.to_string());
    }
    let mixed_wide = values.iter().any(|value| {
        parse_css_wide(value).is_some_and(|keyword| keyword != CssWideKeyword::Initial)
    });
    if mixed_wide {
        return None;
    }
    if !uses_initial_placeholder(kind) && values.contains(&"initial") {
        return None;
    }
    serialize(kind, values)
}

fn wide_text(keyword: CssWideKeyword) -> &'static str {
    match keyword {
        CssWideKeyword::Initial => "initial",
        CssWideKeyword::Inherit => "inherit",
        CssWideKeyword::Unset => "unset",
        CssWideKeyword::Revert => "revert",
        CssWideKeyword::RevertLayer => "revert-layer",
        CssWideKeyword::RevertRule => "revert-rule",
    }
}

fn common_wide(values: &[&str]) -> Option<&'static str> {
    let first = *values.first()?;
    if !values.iter().all(|value| *value == first) {
        return None;
    }
    parse_css_wide(first).map(wide_text)
}

fn uses_initial_placeholder(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Line
            | Kind::LinePair
            | Kind::Border
            | Kind::BorderImage
            | Kind::Grid
            | Kind::Background
    ) || matches!(kind, Kind::ListStyle | Kind::TextDecoration)
}

fn serialize(kind: Kind, values: &[&str]) -> Option<String> {
    match kind {
        Kind::Sides => box4(values),
        Kind::Pair => pair(values),
        Kind::Line => line(values),
        Kind::LinePair => line_pair(values),
        Kind::Border => border(values),
        Kind::BorderImage => border_image(values),
        Kind::Radius => radius(values),
        Kind::Flex => flex(values),
        Kind::FlexFlow => flex_flow(values),
        Kind::ListStyle => list_style(values),
        Kind::Columns => columns(values),
        Kind::TextDecoration => text_decoration(values),
        Kind::Grid => grid(values),
        Kind::GridTemplate => grid_template(values),
        Kind::GridLine => grid_line(values),
        Kind::GridArea => grid_area(values),
        Kind::Background => background(values),
        Kind::Font => font(values),
    }
}

fn box4(values: &[&str]) -> Option<String> {
    let [a, b, c, d] = values else {
        return None;
    };
    if b == d {
        if a == c {
            if a == b {
                return Some((*a).to_string());
            }
            return Some(format!("{a} {b}"));
        }
        return Some(format!("{a} {b} {c}"));
    }
    Some(format!("{a} {b} {c} {d}"))
}

fn pair(values: &[&str]) -> Option<String> {
    let [a, b] = values else {
        return None;
    };
    if a == b {
        Some((*a).to_string())
    } else {
        Some(format!("{a} {b}"))
    }
}

fn push_part(parts: &mut Vec<String>, value: &str, omit: &[&str]) {
    if !omit.contains(&value) {
        parts.push(value.to_string());
    }
}

fn joined(parts: Vec<String>) -> Option<String> {
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn line(values: &[&str]) -> Option<String> {
    let [width, style, color] = values else {
        return None;
    };
    line_parts(width, style, color)
}

fn line_pair(values: &[&str]) -> Option<String> {
    let [w1, w2, s1, s2, c1, c2] = values else {
        return None;
    };
    let width = pair(&[*w1, *w2])?;
    let style = pair(&[*s1, *s2])?;
    let color = pair(&[*c1, *c2])?;
    line_parts(&width, &style, &color)
}

fn line_parts(width: &str, style: &str, color: &str) -> Option<String> {
    let mut parts = Vec::with_capacity(3);
    push_part(&mut parts, width, &["initial", "medium"]);
    push_part(&mut parts, style, &["initial"]);
    push_part(&mut parts, color, &["initial", "currentcolor"]);
    joined(parts)
}

fn same<'a>(values: &[&'a str]) -> Option<&'a str> {
    let first = *values.first()?;
    values.iter().all(|value| *value == first).then_some(first)
}

fn in_set(value: &str, allowed: &[&str]) -> bool {
    allowed.contains(&value)
}

fn border_image_initial(values: &[&str]) -> bool {
    let [source, slice, width, outset, repeat] = values else {
        return false;
    };
    in_set(source, &["initial", "none"])
        && in_set(slice, &["initial", "100%"])
        && in_set(width, &["initial", "1"])
        && in_set(outset, &["initial", "0"])
        && in_set(repeat, &["initial", "stretch"])
}

fn border_image(values: &[&str]) -> Option<String> {
    border_image_initial(values).then(|| "none".to_string())
}

fn border(values: &[&str]) -> Option<String> {
    if values.len() != 17 {
        return None;
    }
    let width = same(&values[..4])?;
    let style = same(&values[4..8])?;
    let color = same(&values[8..12])?;
    if style == "initial" || style == "none" || !border_image_initial(&values[12..17]) {
        return None;
    }
    line_parts(width, style, color)
}

fn radius(values: &[&str]) -> Option<String> {
    let [tl, tr, br, bl] = values else {
        return None;
    };
    let mut horizontal = [""; 4];
    let mut vertical = [""; 4];
    for (index, value) in [tl, tr, br, bl].into_iter().enumerate() {
        let mut tokens = value.split_ascii_whitespace();
        let h = tokens.next()?;
        let v = tokens.next().unwrap_or(h);
        if tokens.next().is_some() {
            return None;
        }
        horizontal[index] = h;
        vertical[index] = v;
    }
    let h = box4(&horizontal)?;
    let v = box4(&vertical)?;
    if h == v {
        Some(h)
    } else {
        Some(format!("{h} / {v}"))
    }
}

fn flex(values: &[&str]) -> Option<String> {
    let [grow, shrink, basis] = values else {
        return None;
    };
    Some(format!("{grow} {shrink} {basis}"))
}

fn flex_flow(values: &[&str]) -> Option<String> {
    let [direction, wrap] = values else {
        return None;
    };
    let mut parts = Vec::with_capacity(2);
    if *direction != "row" && *direction != "initial" {
        parts.push(*direction);
    }
    if *wrap != "nowrap" && *wrap != "initial" {
        parts.push(*wrap);
    }
    if parts.is_empty() {
        return Some("row".to_string());
    }
    Some(parts.join(" "))
}

fn list_style(values: &[&str]) -> Option<String> {
    let [position, image, style_type] = values else {
        return None;
    };
    let mut parts = Vec::with_capacity(3);
    if *position != "initial" {
        parts.push(*position);
    }
    if *image != "initial" && *image != "none" {
        parts.push(*image);
    }
    if *style_type != "initial" {
        parts.push(*style_type);
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn columns(values: &[&str]) -> Option<String> {
    let [width, count, height, wrap] = values else {
        return None;
    };
    let parts: Vec<&str> = [width, count, height, wrap]
        .into_iter()
        .copied()
        .filter(|value| *value != "auto" && *value != "initial")
        .collect();
    Some(if parts.is_empty() {
        "auto".to_string()
    } else {
        parts.join(" ")
    })
}

fn text_decoration(values: &[&str]) -> Option<String> {
    let [line, thickness, style, color] = values else {
        return None;
    };
    let parts: Vec<&str> = [line, thickness, style, color]
        .into_iter()
        .copied()
        .filter(|value| *value != "initial")
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn top_tokens(text: &str) -> Vec<String> {
    let limits = StyleLimits::default();
    let Some(mut input) = Input::new(text, &limits) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    while let Some(component) = input.next_component() {
        out.push(component.text().to_owned());
    }
    out
}

fn starts_repeat(token: &str) -> bool {
    token
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("repeat("))
}

fn initial_or<'a>(value: &'a str, default: &'a str) -> &'a str {
    if value == "initial" {
        default
    } else {
        value
    }
}

fn grid_line_parts(value: &str) -> (String, bool) {
    let eval = EvalContext::default();
    let Some(line) = parse_grid_line_with(value, &eval, &StyleLimits::default()) else {
        return (value.to_owned(), false);
    };
    (
        fmt_grid_line(&line),
        matches!(&line, GridLine::Named(_, None)),
    )
}

fn can_omit(start: &(String, bool), end: &(String, bool)) -> bool {
    (start.1 && start.0 == end.0) || (!start.1 && end.0 == "auto")
}

fn grid_line(values: &[&str]) -> Option<String> {
    let (start, end) = (grid_line_parts(values[0]), grid_line_parts(values[1]));
    if can_omit(&start, &end) {
        return Some(start.0);
    }
    Some(format!("{} / {}", start.0, end.0))
}

fn grid_area(values: &[&str]) -> Option<String> {
    let rs = grid_line_parts(values[0]);
    let cs = grid_line_parts(values[1]);
    let re = grid_line_parts(values[2]);
    let ce = grid_line_parts(values[3]);
    let (c, r, i) = (can_omit(&cs, &ce), can_omit(&rs, &re), can_omit(&rs, &cs));
    let trailing = 3 - usize::from(c) - usize::from(c && r) - usize::from(c && r && i);
    let mut out = rs.0;
    for value in [&cs, &re, &ce].into_iter().take(trailing) {
        out.push_str(" / ");
        out.push_str(&value.0);
    }
    Some(out)
}

fn track_groups(rows: &str) -> Option<(Vec<String>, Vec<String>)> {
    let mut names = vec![String::new()];
    let mut tracks = Vec::new();
    for token in top_tokens(rows) {
        if token.starts_with('[') {
            let last = names.last_mut()?;
            if !token.ends_with(']') || !last.is_empty() {
                return None;
            }
            *last = token;
        } else if starts_repeat(&token) {
            return None;
        } else {
            tracks.push(token);
            names.push(String::new());
        }
    }
    (!tracks.is_empty()).then_some((names, tracks))
}

fn grid_template(values: &[&str]) -> Option<String> {
    let [rows, cols, areas] = values else {
        return None;
    };
    let rows = initial_or(rows, "none");
    let cols = initial_or(cols, "none");
    let areas = initial_or(areas, "none");
    if areas == "none" {
        if matches!(rows, "none" | "initial") && matches!(cols, "none" | "initial") {
            return Some("none".to_owned());
        }
        return Some(format!("{rows} / {cols}"));
    }
    let strings = top_tokens(areas);
    let (names, tracks) = track_groups(rows)?;
    if strings.len() != tracks.len() {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for (index, string) in strings.iter().enumerate() {
        if !names[index].is_empty() {
            parts.push(&names[index]);
        }
        parts.push(string);
        if tracks[index] != "auto" {
            parts.push(&tracks[index]);
        }
    }
    if !names[tracks.len()].is_empty() {
        parts.push(&names[tracks.len()]);
    }
    let mut out = parts.join(" ");
    if !matches!(cols, "none" | "initial") {
        if top_tokens(cols).iter().any(|token| starts_repeat(token)) {
            return None;
        }
        out.push_str(" / ");
        out.push_str(cols);
    }
    Some(out)
}

fn flow_has(flow: &str, word: &str) -> bool {
    flow.split_ascii_whitespace()
        .any(|p| p.eq_ignore_ascii_case(word))
}

fn auto_part(value: &str) -> String {
    if value != "auto" {
        return format!(" {value}");
    }
    String::new()
}

fn grid(values: &[&str]) -> Option<String> {
    let [rows, cols, areas, flow, auto_cols, auto_rows] = values else {
        return None;
    };
    let rows = initial_or(rows, "none");
    let cols = initial_or(cols, "none");
    let areas = initial_or(areas, "none");
    let flow = initial_or(flow, "row");
    let auto_cols = initial_or(auto_cols, "auto");
    let auto_rows = initial_or(auto_rows, "auto");
    if flow == "row" && auto_cols == "auto" && auto_rows == "auto" {
        return grid_template(&[rows, cols, areas]);
    }
    if areas != "none" {
        return None;
    }
    let has_dense = flow_has(flow, "dense");
    let dense = if has_dense { " dense" } else { "" };
    if flow_has(flow, "column") {
        if auto_rows != "auto" || cols != "none" {
            return None;
        }
        let auto = auto_part(auto_cols);
        return Some(format!("{rows} / auto-flow{dense}{auto}"));
    }
    if auto_cols != "auto" || rows != "none" {
        return None;
    }
    let auto = auto_part(auto_rows);
    Some(format!("auto-flow{dense}{auto} / {cols}"))
}

fn is_default(value: &str, default: &str) -> bool {
    value == "initial" || value == default
}

fn background(values: &[&str]) -> Option<String> {
    let [image, px, py, size, repeat, attach, origin, clip, color] = values else {
        return None;
    };
    if values.iter().any(|value| value.contains(',')) {
        return None;
    }
    let mut parts = Vec::new();
    if !is_default(image, "none") {
        parts.push((*image).to_string());
    }
    if !(is_default(px, "0%") && is_default(py, "0%")) {
        parts.push((*px).to_string());
        parts.push((*py).to_string());
    }
    if !is_default(size, "auto") {
        parts.push("/".to_string());
        parts.push((*size).to_string());
    }
    if !is_default(repeat, "repeat") {
        parts.push((*repeat).to_string());
    }
    if !is_default(attach, "scroll") {
        parts.push((*attach).to_string());
    }
    if !(is_default(origin, "padding-box") && is_default(clip, "border-box")) {
        parts.push((*origin).to_string());
        if clip != origin {
            parts.push((*clip).to_string());
        }
    }
    if !is_default(color, "transparent") {
        parts.push((*color).to_string());
    }
    if parts.is_empty() {
        return Some("none".to_string());
    }
    Some(parts.join(" "))
}

fn font(values: &[&str]) -> Option<String> {
    let [style, caps, ligatures, numeric, east_asian, alternates, size_adjust, language, kerning, optical, features, variations, position, emoji, weight, width, size, line, family] =
        values
    else {
        return None;
    };
    let fixed = [
        (*ligatures, "normal"),
        (*numeric, "normal"),
        (*east_asian, "normal"),
        (*alternates, "normal"),
        (*size_adjust, "none"),
        (*language, "normal"),
        (*kerning, "auto"),
        (*optical, "auto"),
        (*features, "normal"),
        (*variations, "normal"),
        (*position, "normal"),
        (*emoji, "normal"),
    ];
    if fixed.iter().any(|(value, default)| value != default)
        || *size == "initial"
        || *family == "initial"
    {
        return None;
    }
    let mut parts = Vec::new();
    for (value, default) in [
        (*style, "normal"),
        (*caps, "normal"),
        (*weight, "normal"),
        (*width, "normal"),
    ] {
        if value != default {
            parts.push(value.to_string());
        }
    }
    parts.push((*size).to_string());
    if *line != "normal" {
        parts.push("/".to_string());
        parts.push((*line).to_string());
    }
    parts.push((*family).to_string());
    Some(parts.join(" "))
}

#[cfg(test)]
mod tests;
