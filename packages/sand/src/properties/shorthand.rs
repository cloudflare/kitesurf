// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shorthand expansion into longhand declarations.

use super::PropertyId::*;
use super::ShorthandId::*;
use super::{
    all_reset_props, lookup_shorthand, parse_css_wide, CssWideKeyword, ExpandedDecl, PropertyId,
    ShorthandId,
};
use crate::limits::StyleLimits;
use crate::values::parse_color;

/// Expand a shorthand declaration into its longhand declarations.
pub fn expand_shorthand(
    shorthand: ShorthandId,
    raw_value: &str,
    limits: &StyleLimits,
) -> Option<Vec<ExpandedDecl>> {
    let mut out = Vec::with_capacity(4);
    expand_shorthand_into(shorthand, raw_value, limits, &mut out);
    (!out.is_empty()).then_some(out)
}

/// Clear `out` and append the shorthand's longhand declarations into it.
pub fn expand_shorthand_into(
    shorthand: ShorthandId,
    raw_value: &str,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) {
    out.clear();
    match shorthand {
        ShorthandId::GridTemplate => {
            let _ = expand_grid_template_into(raw_value, limits, out);
            return;
        }
        ShorthandId::Grid => {
            let _ = expand_grid(raw_value, limits, out);
            return;
        }
        ShorthandId::All => {
            if let Some(keyword) = parse_css_wide(raw_value) {
                css_wide_decls(All, keyword, out);
            }
            return;
        }
        _ => {}
    }
    let raw = raw_value.trim_ascii();
    if raw.is_empty() {
        return;
    }
    let wide = if css_wide_candidate(raw) {
        parse_css_wide(raw)
    } else {
        None
    };
    if let Some(keyword) = wide {
        css_wide_decls(shorthand, keyword, out);
        return;
    }
    let mut simple = [""; 8];
    if let Some(count) = try_split_simple_ws(raw, &mut simple) {
        if count <= limits.max_tokens {
            let _ = expand_tokens(shorthand, &simple[..count], out);
            return;
        }
    }
    let Some(tokens) = split_components(raw, limits) else {
        return;
    };
    if tokens.is_empty() {
        return;
    }
    let _ = expand_tokens(shorthand, &tokens, out);
}

fn css_wide_decls(shorthand: ShorthandId, keyword: CssWideKeyword, out: &mut Vec<ExpandedDecl>) {
    let text = css_wide_text(keyword);
    out.extend(longhands_for(shorthand).iter().map(|&id| decl(id, text)));
}

fn css_wide_text(keyword: CssWideKeyword) -> &'static str {
    match keyword {
        CssWideKeyword::Initial => "initial",
        CssWideKeyword::Inherit => "inherit",
        CssWideKeyword::Unset => "unset",
        CssWideKeyword::Revert => "revert",
        CssWideKeyword::RevertLayer => "revert-layer",
        CssWideKeyword::RevertRule => "revert-rule",
    }
}

fn decl(property: PropertyId, value: &str) -> ExpandedDecl {
    ExpandedDecl {
        property,
        value: value.to_owned(),
    }
}

/// True when a trimmed value has the length and first byte of a CSS-wide keyword.
fn css_wide_candidate(trimmed: &str) -> bool {
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    matches!(
        (first | 0x20, trimmed.len()),
        (b'i', 7) | (b'u', 5) | (b'r', 6) | (b'r', 12) | (b'r', 11)
    )
}

macro_rules! longhands {
    ($($shorthand:ident $name:literal => [$($longhand:ident),*];)*) => {
        fn longhands_for(shorthand: ShorthandId) -> &'static [PropertyId] {
            match shorthand {
                All => all_reset_props(),
                $(ShorthandId::$shorthand => &[$(PropertyId::$longhand),*],)*
            }
        }

        fn shorthand_name(shorthand: ShorthandId) -> &'static str {
            match shorthand {
                All => "all",
                $(ShorthandId::$shorthand => $name,)*
            }
        }
    };
}

longhands! {
    Margin "margin" => [MarginTop, MarginRight, MarginBottom, MarginLeft];
    Padding "padding" => [PaddingTop, PaddingRight, PaddingBottom, PaddingLeft];
    Inset "inset" => [Top, Right, Bottom, Left];
    Border "border" => [BorderTopWidth, BorderRightWidth, BorderBottomWidth, BorderLeftWidth,
        BorderTopStyle, BorderRightStyle, BorderBottomStyle, BorderLeftStyle,
        BorderTopColor, BorderRightColor, BorderBottomColor, BorderLeftColor];
    BorderWidth "border-width" => [BorderTopWidth, BorderRightWidth, BorderBottomWidth, BorderLeftWidth];
    BorderStyle "border-style" => [BorderTopStyle, BorderRightStyle, BorderBottomStyle, BorderLeftStyle];
    BorderColor "border-color" => [BorderTopColor, BorderRightColor, BorderBottomColor, BorderLeftColor];
    BorderTop "border-top" => [BorderTopWidth, BorderTopStyle, BorderTopColor];
    BorderRight "border-right" => [BorderRightWidth, BorderRightStyle, BorderRightColor];
    BorderBottom "border-bottom" => [BorderBottomWidth, BorderBottomStyle, BorderBottomColor];
    BorderLeft "border-left" => [BorderLeftWidth, BorderLeftStyle, BorderLeftColor];
    BorderRadius "border-radius" => [BorderTopLeftRadius, BorderTopRightRadius, BorderBottomRightRadius, BorderBottomLeftRadius];
    Background "background" => [BackgroundColor, BackgroundImage];
    Font "font" => [FontStyle, FontWeight, FontSize, LineHeight, FontFamily];
    Flex "flex" => [FlexGrow, FlexShrink, FlexBasis];
    FlexFlow "flex-flow" => [FlexDirection, FlexWrap];
    Gap "gap" => [RowGap, ColumnGap];
    GridGap "grid-gap" => [RowGap, ColumnGap];
    Overflow "overflow" => [OverflowX, OverflowY];
    PlaceContent "place-content" => [AlignContent, JustifyContent];
    PlaceItems "place-items" => [AlignItems, JustifyItems];
    PlaceSelf "place-self" => [AlignSelf, JustifySelf];
    Outline "outline" => [OutlineWidth, OutlineStyle, OutlineColor];
    TextDecoration "text-decoration" => [TextDecorationLine, TextDecorationStyle, TextDecorationColor, TextDecorationThickness];
    TextWrap "text-wrap" => [TextWrapMode, TextWrapStyle];
    WhiteSpace "white-space" => [TextWrapMode, WhiteSpaceCollapse];
    ListStyle "list-style" => [ListStyleType, ListStylePosition, ListStyleImage];
    MarginBlock "margin-block" => [MarginBlockStart, MarginBlockEnd];
    MarginInline "margin-inline" => [MarginInlineStart, MarginInlineEnd];
    PaddingBlock "padding-block" => [PaddingBlockStart, PaddingBlockEnd];
    PaddingInline "padding-inline" => [PaddingInlineStart, PaddingInlineEnd];
    InsetBlock "inset-block" => [InsetBlockStart, InsetBlockEnd];
    InsetInline "inset-inline" => [InsetInlineStart, InsetInlineEnd];
    BorderBlock "border-block" => [BorderBlockStartWidth, BorderBlockEndWidth, BorderBlockStartStyle,
        BorderBlockEndStyle, BorderBlockStartColor, BorderBlockEndColor];
    BorderInline "border-inline" => [BorderInlineStartWidth, BorderInlineEndWidth, BorderInlineStartStyle,
        BorderInlineEndStyle, BorderInlineStartColor, BorderInlineEndColor];
    BorderBlockWidth "border-block-width" => [BorderBlockStartWidth, BorderBlockEndWidth];
    BorderInlineWidth "border-inline-width" => [BorderInlineStartWidth, BorderInlineEndWidth];
    BorderBlockStyle "border-block-style" => [BorderBlockStartStyle, BorderBlockEndStyle];
    BorderInlineStyle "border-inline-style" => [BorderInlineStartStyle, BorderInlineEndStyle];
    BorderBlockColor "border-block-color" => [BorderBlockStartColor, BorderBlockEndColor];
    BorderInlineColor "border-inline-color" => [BorderInlineStartColor, BorderInlineEndColor];
    BorderBlockStart "border-block-start" => [BorderBlockStartWidth, BorderBlockStartStyle, BorderBlockStartColor];
    BorderBlockEnd "border-block-end" => [BorderBlockEndWidth, BorderBlockEndStyle, BorderBlockEndColor];
    BorderInlineStart "border-inline-start" => [BorderInlineStartWidth, BorderInlineStartStyle, BorderInlineStartColor];
    BorderInlineEnd "border-inline-end" => [BorderInlineEndWidth, BorderInlineEndStyle, BorderInlineEndColor];
    GridColumn "grid-column" => [GridColumnStart, GridColumnEnd];
    GridRow "grid-row" => [GridRowStart, GridRowEnd];
    GridArea "grid-area" => [GridRowStart, GridColumnStart, GridRowEnd, GridColumnEnd];
    GridTemplate "grid-template" => [GridTemplateAreas, GridTemplateRows, GridTemplateColumns];
    Grid "grid" => [GridTemplateAreas, GridTemplateRows, GridTemplateColumns, GridAutoFlow,
        GridAutoRows, GridAutoColumns];
    Container "container" => [ContainerName, ContainerType];
}

/// Canonical lowercase name and longhands for a shorthand property name.
pub fn shorthand_longhands(name: &str) -> Option<(&'static str, &'static [PropertyId])> {
    let shorthand = lookup_shorthand(name)?;
    Some((shorthand_name(shorthand), longhands_for(shorthand)))
}

fn box_sides_props(shorthand: ShorthandId) -> [PropertyId; 4] {
    match shorthand {
        Margin => [MarginTop, MarginRight, MarginBottom, MarginLeft],
        Padding => [PaddingTop, PaddingRight, PaddingBottom, PaddingLeft],
        Inset => [Top, Right, Bottom, Left],
        BorderWidth => [
            BorderTopWidth,
            BorderRightWidth,
            BorderBottomWidth,
            BorderLeftWidth,
        ],
        BorderStyle => [
            BorderTopStyle,
            BorderRightStyle,
            BorderBottomStyle,
            BorderLeftStyle,
        ],
        _ => [
            BorderTopColor,
            BorderRightColor,
            BorderBottomColor,
            BorderLeftColor,
        ],
    }
}

fn border_side_props(shorthand: ShorthandId) -> [PropertyId; 3] {
    match shorthand {
        BorderTop => [BorderTopWidth, BorderTopStyle, BorderTopColor],
        BorderRight => [BorderRightWidth, BorderRightStyle, BorderRightColor],
        BorderBottom => [BorderBottomWidth, BorderBottomStyle, BorderBottomColor],
        BorderLeft => [BorderLeftWidth, BorderLeftStyle, BorderLeftColor],
        Outline => [OutlineWidth, OutlineStyle, OutlineColor],
        BorderBlockStart => [
            BorderBlockStartWidth,
            BorderBlockStartStyle,
            BorderBlockStartColor,
        ],
        BorderBlockEnd => [
            BorderBlockEndWidth,
            BorderBlockEndStyle,
            BorderBlockEndColor,
        ],
        BorderInlineStart => [
            BorderInlineStartWidth,
            BorderInlineStartStyle,
            BorderInlineStartColor,
        ],
        _ => [
            BorderInlineEndWidth,
            BorderInlineEndStyle,
            BorderInlineEndColor,
        ],
    }
}

fn place_props(shorthand: ShorthandId) -> (PropertyId, PropertyId) {
    match shorthand {
        MarginBlock => (MarginBlockStart, MarginBlockEnd),
        MarginInline => (MarginInlineStart, MarginInlineEnd),
        PaddingBlock => (PaddingBlockStart, PaddingBlockEnd),
        PaddingInline => (PaddingInlineStart, PaddingInlineEnd),
        InsetBlock => (InsetBlockStart, InsetBlockEnd),
        InsetInline => (InsetInlineStart, InsetInlineEnd),
        BorderBlockWidth => (BorderBlockStartWidth, BorderBlockEndWidth),
        BorderInlineWidth => (BorderInlineStartWidth, BorderInlineEndWidth),
        BorderBlockStyle => (BorderBlockStartStyle, BorderBlockEndStyle),
        BorderInlineStyle => (BorderInlineStartStyle, BorderInlineEndStyle),
        BorderBlockColor => (BorderBlockStartColor, BorderBlockEndColor),
        _ => (BorderInlineStartColor, BorderInlineEndColor),
    }
}

fn expand_tokens(
    shorthand: ShorthandId,
    tokens: &[&str],
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    match shorthand {
        Margin | Padding | Inset | BorderWidth | BorderStyle | BorderColor => {
            box_sides(tokens, box_sides_props(shorthand), out)
        }
        BorderTop | BorderRight | BorderBottom | BorderLeft | Outline | BorderBlockStart
        | BorderBlockEnd | BorderInlineStart | BorderInlineEnd => {
            expand_border_side(tokens, border_side_props(shorthand), out)
        }
        PlaceContent | PlaceItems | PlaceSelf => {
            let (align, justify) = match shorthand {
                PlaceContent => (AlignContent, JustifyContent),
                PlaceItems => (AlignItems, JustifyItems),
                _ => (AlignSelf, JustifySelf),
            };
            expand_place_align(tokens, align, justify, out)
        }
        MarginBlock | MarginInline | PaddingBlock | PaddingInline | InsetBlock | InsetInline
        | BorderBlockWidth | BorderInlineWidth | BorderBlockStyle | BorderInlineStyle
        | BorderBlockColor | BorderInlineColor => {
            let (start, end) = place_props(shorthand);
            expand_place(tokens, start, end, out)
        }
        BorderBlock => expand_border_sides(tokens, &BLOCK_BORDER_SIDES, out),
        BorderInline => expand_border_sides(tokens, &INLINE_BORDER_SIDES, out),
        GridColumn => expand_grid_line(tokens, [GridColumnStart, GridColumnEnd], out),
        GridRow => expand_grid_line(tokens, [GridRowStart, GridRowEnd], out),
        BorderRadius => expand_radius(tokens, out),
        Border => expand_border_all(tokens, out),
        Background => expand_background(tokens, out),
        Font => expand_font(tokens, out),
        Flex => expand_flex(tokens, out),
        FlexFlow => expand_flex_flow(tokens, out),
        Gap | GridGap => expand_gap(tokens, out),
        Overflow => expand_overflow(tokens, out),
        TextDecoration => expand_text_decoration(tokens, out),
        TextWrap => expand_text_wrap(tokens, out),
        WhiteSpace => expand_white_space(tokens, out),
        ListStyle => expand_list_style(tokens, out),
        GridArea => expand_grid_area(tokens, out),
        Container => expand_container(tokens, out),
        GridTemplate | Grid | All => None,
    }
}

const BLOCK_BORDER_SIDES: [PropertyId; 6] = [
    BorderBlockStartWidth,
    BorderBlockStartStyle,
    BorderBlockStartColor,
    BorderBlockEndWidth,
    BorderBlockEndStyle,
    BorderBlockEndColor,
];

const INLINE_BORDER_SIDES: [PropertyId; 6] = [
    BorderInlineStartWidth,
    BorderInlineStartStyle,
    BorderInlineStartColor,
    BorderInlineEndWidth,
    BorderInlineEndStyle,
    BorderInlineEndColor,
];

const SIMPLE_WS_EXCLUDED: [u8; 9] = *b"()\"'/\\,[]";

fn try_split_simple_ws<'a>(raw: &'a str, buf: &mut [&'a str; 8]) -> Option<usize> {
    let mut count = 0;
    let mut start = None;
    for (index, &byte) in raw.as_bytes().iter().enumerate() {
        let whitespace = byte.is_ascii_whitespace();
        if !whitespace && SIMPLE_WS_EXCLUDED.contains(&byte) {
            return None;
        }
        if !whitespace {
            start.get_or_insert(index);
            continue;
        }
        let Some(begin) = start.take() else {
            continue;
        };
        *buf.get_mut(count)? = raw.get(begin..index)?;
        count += 1;
    }
    if let Some(begin) = start {
        *buf.get_mut(count)? = raw.get(begin..)?;
        count += 1;
    }
    (count > 0).then_some(count)
}

#[cold]
fn split_components<'a>(input: &'a str, limits: &StyleLimits) -> Option<Vec<&'a str>> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote = 0u8;
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if quote != 0 {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if depth == 0 && (c.is_ascii_whitespace() || c == b'/') {
            if let Some(s) = start.take() {
                push_token(&mut out, input.get(s..i)?, limits)?;
            }
            if c == b'/' {
                push_token(&mut out, "/", limits)?;
            }
            i += 1;
            continue;
        }
        if c == b'"' || c == b'\'' {
            quote = c;
            start.get_or_insert(i);
            i += 1;
            continue;
        }
        if c == b'(' {
            depth += 1;
        }
        if c == b')' {
            depth -= 1;
            if depth < 0 {
                return None;
            }
        }
        start.get_or_insert(i);
        i += 1;
    }
    if quote != 0 || depth != 0 {
        return None;
    }
    if let Some(s) = start {
        push_token(&mut out, input.get(s..)?, limits)?;
    }
    Some(out)
}

fn push_token<'a>(out: &mut Vec<&'a str>, token: &'a str, limits: &StyleLimits) -> Option<()> {
    if out.len() >= limits.max_tokens {
        return None;
    }
    out.push(token);
    Some(())
}

fn box4<'a>(tokens: &[&'a str]) -> Option<[&'a str; 4]> {
    let values = match tokens {
        [a] => [*a, *a, *a, *a],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    };
    Some(values)
}

#[inline(never)]
fn box_sides(tokens: &[&str], props: [PropertyId; 4], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let values = box4(tokens)?;
    out.reserve(4);
    out.push(decl(props[0], values[0]));
    out.push(decl(props[1], values[1]));
    out.push(decl(props[2], values[2]));
    out.push(decl(props[3], values[3]));
    Some(())
}

#[cold]
#[inline(never)]
fn expand_radius(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    const CORNERS: [PropertyId; 4] = [
        BorderTopLeftRadius,
        BorderTopRightRadius,
        BorderBottomRightRadius,
        BorderBottomLeftRadius,
    ];
    let Some(idx) = tokens.iter().position(|t| *t == "/") else {
        return box_sides(tokens, CORNERS, out);
    };
    let horizontal = box4(tokens.get(..idx)?)?;
    let rest = tokens.get(idx + 1..)?;
    if rest.contains(&"/") {
        return None;
    }
    let vertical = box4(rest)?;
    for (corner, (h, v)) in CORNERS
        .into_iter()
        .zip(horizontal.into_iter().zip(vertical))
    {
        let mut value = String::with_capacity(h.len() + v.len() + 1);
        value.push_str(h);
        value.push(' ');
        value.push_str(v);
        out.push(ExpandedDecl {
            property: corner,
            value,
        });
    }
    Some(())
}

fn keyword_in(tok: &str, words: &[&str]) -> bool {
    words.iter().any(|w| tok.eq_ignore_ascii_case(w))
}

fn starts_with_ignore_ascii_case(text: &str, prefix: &[u8]) -> bool {
    text.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn contains_ignore_ascii_case(text: &str, needle: &[u8]) -> bool {
    text.as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn is_length_like(tok: &str) -> bool {
    const FUNCTIONS: &[&[u8]] = &[b"calc(", b"min(", b"max(", b"clamp(", b"var("];
    if FUNCTIONS
        .iter()
        .any(|prefix| starts_with_ignore_ascii_case(tok, prefix))
        || tok == "0"
    {
        return true;
    }
    let Some(&first) = tok.as_bytes().first() else {
        return false;
    };
    if !first.is_ascii_digit() && !matches!(first, b'.' | b'+' | b'-') {
        return false;
    }
    tok.bytes().any(|b| b.is_ascii_alphabetic() || b == b'%')
}

fn is_color_token(tok: &str) -> bool {
    const FUNCTIONS: &[&[u8]] = &[b"var(", b"light-dark(", b"color-mix("];
    parse_color(tok, false).is_some()
        || FUNCTIONS
            .iter()
            .any(|prefix| starts_with_ignore_ascii_case(tok, prefix))
}

fn classify_border<'a>(
    tokens: &[&'a str],
) -> Option<(Option<&'a str>, Option<&'a str>, Option<&'a str>)> {
    const STYLES: &[&str] = &[
        "none", "hidden", "dotted", "dashed", "solid", "double", "groove", "ridge", "inset",
        "outset",
    ];
    const WIDTHS: &[&str] = &["thin", "medium", "thick"];
    let mut width = None;
    let mut style = None;
    let mut color = None;
    for &tok in tokens {
        if style.is_none() && keyword_in(tok, STYLES) {
            style = Some(tok);
        } else if width.is_none() && (keyword_in(tok, WIDTHS) || is_length_like(tok)) {
            width = Some(tok);
        } else if color.is_none() && is_color_token(tok) {
            color = Some(tok);
        } else {
            return None;
        }
    }
    Some((width, style, color))
}

#[cold]
#[inline(never)]
fn expand_border_all(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let (width, style, color) = classify_border(tokens)?;
    let (width, style, color) = (
        width.unwrap_or("initial"),
        style.unwrap_or("initial"),
        color.unwrap_or("initial"),
    );
    let sides: [(PropertyId, PropertyId, PropertyId); 4] = [
        (BorderTopWidth, BorderTopStyle, BorderTopColor),
        (BorderRightWidth, BorderRightStyle, BorderRightColor),
        (BorderBottomWidth, BorderBottomStyle, BorderBottomColor),
        (BorderLeftWidth, BorderLeftStyle, BorderLeftColor),
    ];
    for (w, s, c) in sides {
        out.push(decl(w, width));
        out.push(decl(s, style));
        out.push(decl(c, color));
    }
    Some(())
}

#[cold]
#[inline(never)]
fn expand_border_sides(
    tokens: &[&str],
    sides: &[PropertyId],
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (width, style, color) = classify_border(tokens)?;
    let values = [
        width.unwrap_or("initial"),
        style.unwrap_or("initial"),
        color.unwrap_or("initial"),
    ];
    for chunk in sides.chunks_exact(3) {
        out.push(decl(chunk[0], values[0]));
        out.push(decl(chunk[1], values[1]));
        out.push(decl(chunk[2], values[2]));
    }
    Some(())
}

#[cold]
#[inline(never)]
fn expand_border_side(
    tokens: &[&str],
    props: [PropertyId; 3],
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (width, style, color) = classify_border(tokens)?;
    let values = [
        width.unwrap_or("initial"),
        style.unwrap_or("initial"),
        color.unwrap_or("initial"),
    ];
    out.extend(props.into_iter().zip(values).map(|(p, v)| decl(p, v)));
    Some(())
}

fn is_image_token(tok: &str) -> bool {
    starts_with_ignore_ascii_case(tok, b"url(")
        || starts_with_ignore_ascii_case(tok, b"image")
        || contains_ignore_ascii_case(tok, b"gradient(")
}

#[cold]
#[inline(never)]
fn expand_background(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let color = tokens.iter().find(|t| is_color_token(t)).copied();
    let image = tokens.iter().find(|t| is_image_token(t)).copied();
    out.extend([
        decl(BackgroundColor, color.unwrap_or("initial")),
        decl(BackgroundImage, image.unwrap_or("none")),
    ]);
    Some(())
}

#[cold]
#[inline(never)]
fn split_slash_parts(tokens: &[&str]) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    for group in tokens.split(|tok| *tok == "/") {
        if group.is_empty() {
            return None;
        }
        parts.push(group.join(" "));
    }
    Some(parts)
}

fn expand_container(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let parts = split_slash_parts(tokens)?;
    let (names, kind) = match parts.as_slice() {
        [names] => (names.as_str(), "normal"),
        [names, kind] => (names.as_str(), kind.as_str()),
        _ => return None,
    };
    if !keyword_in(kind, &["normal", "size", "inline-size"]) {
        return None;
    }
    let none = names
        .split_ascii_whitespace()
        .any(|tok| tok.eq_ignore_ascii_case("none"));
    if none && names.contains(' ') {
        return None;
    }
    out.push(decl(ContainerName, names));
    out.push(decl(ContainerType, kind));
    Some(())
}

fn is_custom_ident(tok: &str) -> bool {
    let reserved = tok.eq_ignore_ascii_case("auto")
        || tok.eq_ignore_ascii_case("span")
        || tok.parse::<i32>().is_ok();
    let mut chars = tok.chars();
    let head = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '-');
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let body = tok.chars().any(|c| c.is_ascii_alphanumeric() || c == '_');
    !reserved && head && rest_ok && body
}

fn fill_or_auto(part: Option<&String>, fallback: &str) -> String {
    if let Some(value) = part {
        return value.clone();
    }
    let value = if is_custom_ident(fallback) {
        fallback
    } else {
        "auto"
    };
    value.to_owned()
}

#[cold]
#[inline(never)]
fn expand_grid_line(
    tokens: &[&str],
    props: [PropertyId; 2],
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let parts = split_slash_parts(tokens)?;
    if parts.len() > 2 {
        return None;
    }
    let [start, end] = props;
    let first = parts.first()?;
    let second = fill_or_auto(parts.get(1), first);
    out.extend([decl(start, first), decl(end, &second)]);
    Some(())
}

#[cold]
#[inline(never)]
fn expand_grid_area(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let parts = split_slash_parts(tokens)?;
    if parts.len() > 4 {
        return None;
    }
    let row_start = parts.first()?.clone();
    let col_start = fill_or_auto(parts.get(1), &row_start);
    let row_end = fill_or_auto(parts.get(2), &row_start);
    let col_end = fill_or_auto(parts.get(3), &col_start);
    let values = [row_start, col_start, row_end, col_end];
    let props = [GridRowStart, GridColumnStart, GridRowEnd, GridColumnEnd];
    for (prop, value) in props.into_iter().zip(values) {
        out.push(decl(prop, &value));
    }
    Some(())
}

/// Expand `grid-template` into area, row, and column declarations.
#[cold]
#[inline(never)]
pub fn expand_grid_template(raw_value: &str, limits: &StyleLimits) -> Option<Vec<ExpandedDecl>> {
    let mut out = Vec::with_capacity(3);
    expand_grid_template_into(raw_value, limits, &mut out)?;
    Some(out)
}

#[cold]
#[inline(never)]
fn expand_grid_template_into(
    raw_value: &str,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let raw = raw_value.trim_ascii();
    if raw.is_empty() {
        return None;
    }
    if let Some(keyword) = parse_css_wide(raw) {
        let text = css_wide_text(keyword);
        grid_template_decls(None, text, text, out);
        return Some(());
    }
    let tokens = split_components(raw, limits)?;
    let slash = tokens.iter().position(|t| *t == "/");
    let (row_tokens, col_tokens) = match slash {
        Some(index) => (tokens.get(..index)?, tokens.get(index + 1..)?),
        None => (tokens.as_slice(), &[][..]),
    };
    if row_tokens.is_empty() || (slash.is_some() && col_tokens.is_empty()) {
        return None;
    }
    let (areas, rows) = grid_template_rows(row_tokens)?;
    let columns = if col_tokens.is_empty() {
        "none".to_owned()
    } else {
        col_tokens.join(" ")
    };
    grid_template_decls(areas.as_deref(), &rows, &columns, out);
    Some(())
}

fn contains_auto_flow(tokens: &[&str]) -> bool {
    tokens.iter().any(|t| t.eq_ignore_ascii_case("auto-flow"))
}

/// Expand `grid` into template and auto-flow declarations.
#[cold]
#[inline(never)]
fn expand_grid(raw_value: &str, limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let raw = raw_value.trim_ascii();
    if raw.is_empty() {
        return None;
    }
    if let Some(keyword) = parse_css_wide(raw) {
        css_wide_decls(Grid, keyword, out);
        return Some(());
    }
    let tokens = split_components(raw, limits)?;
    if tokens.is_empty() {
        return None;
    }
    if !contains_auto_flow(&tokens) {
        expand_grid_template_into(raw, limits, out)?;
        out.push(decl(GridAutoFlow, "row"));
        out.push(decl(GridAutoRows, "auto"));
        out.push(decl(GridAutoColumns, "auto"));
        return Some(());
    }
    expand_grid_auto_flow(&tokens, out)
}

#[cold]
#[inline(never)]
fn grid_decls(
    areas: &str,
    rows: &str,
    columns: &str,
    auto_flow: &str,
    auto_rows: &str,
    auto_columns: &str,
    out: &mut Vec<ExpandedDecl>,
) {
    let pairs = [
        (GridTemplateAreas, areas),
        (GridTemplateRows, rows),
        (GridTemplateColumns, columns),
        (GridAutoFlow, auto_flow),
        (GridAutoRows, auto_rows),
        (GridAutoColumns, auto_columns),
    ];
    out.extend(pairs.into_iter().map(|(p, v)| decl(p, v)));
}

#[cold]
#[inline(never)]
fn parse_auto_flow_side(tokens: &[&str], flow: &str) -> Option<(String, String)> {
    let (first, rest) = tokens.split_first()?;
    if !first.eq_ignore_ascii_case("auto-flow") {
        return None;
    }
    let dense = rest
        .first()
        .is_some_and(|head| head.eq_ignore_ascii_case("dense"));
    let tracks = if dense { rest.get(1..)? } else { rest };
    let track_text = tracks.join(" ");
    let track = if track_text.is_empty() {
        "auto".to_owned()
    } else {
        track_text
    };
    let flow_value = if dense {
        format!("{flow} dense")
    } else {
        flow.to_owned()
    };
    Some((flow_value, track))
}

fn expand_grid_auto_flow(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let slash = tokens.iter().position(|t| *t == "/")?;
    let left = tokens.get(..slash)?;
    let right = tokens.get(slash + 1..)?;
    if left.is_empty() || right.is_empty() || right.contains(&"/") {
        return None;
    }
    let left_flow = contains_auto_flow(left);
    let right_flow = contains_auto_flow(right);
    if left_flow == right_flow {
        return None;
    }
    if left_flow {
        let (flow, auto_rows) = parse_auto_flow_side(left, "row")?;
        let columns = right.join(" ");
        grid_decls("none", "none", &columns, &flow, &auto_rows, "auto", out);
        return Some(());
    }
    let (flow, auto_columns) = parse_auto_flow_side(right, "column")?;
    let rows = left.join(" ");
    grid_decls("none", &rows, "none", &flow, "auto", &auto_columns, out);
    Some(())
}

#[cold]
#[inline(never)]
fn grid_template_decls(
    areas: Option<&str>,
    rows: &str,
    columns: &str,
    out: &mut Vec<ExpandedDecl>,
) {
    let (props, values) = match areas {
        Some(areas) => (
            [GridTemplateAreas, GridTemplateRows, GridTemplateColumns],
            [areas, rows, columns],
        ),
        None => (
            [GridTemplateRows, GridTemplateColumns, GridTemplateAreas],
            [rows, columns, "none"],
        ),
    };
    out.extend(props.into_iter().zip(values).map(|(p, v)| decl(p, v)));
}

#[cold]
#[inline(never)]
fn grid_template_rows(tokens: &[&str]) -> Option<(Option<String>, String)> {
    if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("none") {
        return Some((None, "none".to_owned()));
    }
    let (mut areas, mut sizes) = (Vec::new(), Vec::new());
    let mut pending = false;
    for &token in tokens {
        for piece in split_quoted_pieces(token)? {
            if piece.starts_with('"') || piece.starts_with('\'') {
                sizes.extend(pending.then_some("auto"));
                areas.push(piece);
                pending = true;
            } else if pending {
                sizes.push(piece);
                pending = false;
            } else if areas.is_empty() {
                sizes.push(piece);
            } else {
                return None;
            }
        }
    }
    sizes.extend(pending.then_some("auto"));
    let area_text = if areas.is_empty() {
        None
    } else {
        Some(areas.join(" "))
    };
    Some((area_text, sizes.join(" ")))
}

fn split_quoted_pieces(token: &str) -> Option<Vec<&str>> {
    let bytes = token.as_bytes();
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c != b'"' && c != b'\'' {
            i += 1;
            continue;
        }
        if start < i {
            pieces.push(token.get(start..i)?);
        }
        let quote = c;
        let mut end = i + 1;
        while end < bytes.len() && bytes[end] != quote {
            end += if bytes[end] == b'\\' { 2 } else { 1 };
        }
        if end >= bytes.len() {
            return None;
        }
        pieces.push(token.get(i..=end)?);
        i = end + 1;
        start = i;
    }
    if start < bytes.len() {
        pieces.push(token.get(start..)?);
    }
    Some(pieces)
}

fn is_font_style(tok: &str) -> bool {
    keyword_in(tok, &["normal", "italic", "oblique"])
}

fn is_font_weight(tok: &str) -> bool {
    if keyword_in(tok, &["bold", "bolder", "lighter", "normal"]) {
        return true;
    }
    tok.parse::<u32>().is_ok_and(|n| (1..=1000).contains(&n))
}

fn is_font_size(tok: &str) -> bool {
    const SIZES: &[&str] = &[
        "xx-small",
        "x-small",
        "small",
        "medium",
        "large",
        "x-large",
        "xx-large",
        "xxx-large",
        "smaller",
        "larger",
    ];
    keyword_in(tok, SIZES) || is_length_like(tok)
}

#[cold]
#[inline(never)]
fn expand_font(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let mut style = "normal";
    let mut weight = "normal";
    let mut i = 0;
    while i < tokens.len() {
        let tok = *tokens.get(i)?;
        if style == "normal" && is_font_style(tok) {
            style = tok;
            i += 1;
        } else if weight == "normal" && is_font_weight(tok) {
            weight = tok;
            i += 1;
        } else {
            break;
        }
    }
    let size = *tokens.get(i)?;
    if !is_font_size(size) {
        return None;
    }
    i += 1;
    let mut line_height = "normal";
    if tokens.get(i) == Some(&"/") {
        line_height = *tokens.get(i + 1)?;
        i += 2;
    }
    let family = tokens.get(i..)?;
    if family.is_empty() {
        return None;
    }
    let family_text = family.join(" ");
    out.extend([
        decl(FontStyle, style),
        decl(FontWeight, weight),
        decl(FontSize, size),
        decl(LineHeight, line_height),
        decl(FontFamily, &family_text),
    ]);
    Some(())
}

fn flex_decls(grow: &str, shrink: &str, basis: &str, out: &mut Vec<ExpandedDecl>) {
    out.extend([
        decl(FlexGrow, grow),
        decl(FlexShrink, shrink),
        decl(FlexBasis, basis),
    ]);
}

#[cold]
#[inline(never)]
fn expand_flex(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    if let [only] = tokens {
        if only.eq_ignore_ascii_case("none") {
            flex_decls("0", "0", "auto", out);
            return Some(());
        }
        if only.eq_ignore_ascii_case("auto") {
            flex_decls("1", "1", "auto", out);
            return Some(());
        }
    }
    let mut grow = None;
    let mut shrink = None;
    let mut basis = None;
    for &tok in tokens {
        let numeric = tok.parse::<f32>().is_ok();
        if numeric && grow.is_none() {
            grow = Some(tok);
        } else if numeric && shrink.is_none() {
            shrink = Some(tok);
        } else if basis.is_none() {
            basis = Some(tok);
        } else {
            return None;
        }
    }
    flex_decls(
        grow.unwrap_or("1"),
        shrink.unwrap_or("1"),
        basis.unwrap_or("0%"),
        out,
    );
    Some(())
}

#[cold]
#[inline(never)]
fn expand_flex_flow(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    const DIRECTIONS: &[&str] = &["row", "row-reverse", "column", "column-reverse"];
    const WRAPS: &[&str] = &["nowrap", "wrap", "wrap-reverse"];
    let mut direction = None;
    let mut wrap = None;
    for &tok in tokens {
        let is_dir = keyword_in(tok, DIRECTIONS);
        let is_wrap = keyword_in(tok, WRAPS);
        if is_dir && direction.is_none() {
            direction = Some(tok);
        } else if is_wrap && wrap.is_none() {
            wrap = Some(tok);
        } else {
            return None;
        }
    }
    let values = [direction.unwrap_or("initial"), wrap.unwrap_or("initial")];
    out.extend([decl(FlexDirection, values[0]), decl(FlexWrap, values[1])]);
    Some(())
}

#[inline(never)]
fn expand_gap(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let (row, column) = match tokens {
        [a] => (*a, *a),
        [a, b] => (*a, *b),
        _ => return None,
    };
    out.extend([decl(RowGap, row), decl(ColumnGap, column)]);
    Some(())
}

#[inline(never)]
fn expand_overflow(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    const KEYWORDS: &[&str] = &["visible", "hidden", "clip", "scroll", "auto"];
    let (x, y) = match tokens {
        [a] => (*a, *a),
        [a, b] => (*a, *b),
        _ => return None,
    };
    if !keyword_in(x, KEYWORDS) || !keyword_in(y, KEYWORDS) {
        return None;
    }
    out.extend([decl(OverflowX, x), decl(OverflowY, y)]);
    Some(())
}

#[cold]
#[inline(never)]
fn expand_place(
    tokens: &[&str],
    align: PropertyId,
    justify: PropertyId,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (a, j) = match tokens {
        [only] => (*only, *only),
        [first, second] => (*first, *second),
        _ => return None,
    };
    out.extend([decl(align, a), decl(justify, j)]);
    Some(())
}

fn is_alignment_prefix(tok: &str, next: &str) -> bool {
    keyword_in(tok, &["safe", "unsafe"])
        || (keyword_in(tok, &["first", "last"]) && next.eq_ignore_ascii_case("baseline"))
}

#[inline(never)]
fn expand_place_align(
    tokens: &[&str],
    align: PropertyId,
    justify: PropertyId,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (a, j) = match tokens {
        [only] => (*only, *only),
        [first, second] if !is_alignment_prefix(first, second) => (*first, *second),
        _ => return expand_place_align_pairs(tokens, align, justify, out),
    };
    out.extend([decl(align, a), decl(justify, j)]);
    Some(())
}

#[inline(never)]
fn expand_place_align_pairs(
    tokens: &[&str],
    align: PropertyId,
    justify: PropertyId,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let mut groups: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let tok = *tokens.get(i)?;
        match tokens.get(i + 1).copied() {
            Some(next) if is_alignment_prefix(tok, next) => {
                groups.push(format!("{tok} {next}"));
                i += 2;
            }
            _ => {
                groups.push(tok.to_owned());
                i += 1;
            }
        }
    }
    let (a, j) = match groups.as_slice() {
        [only] => (only.as_str(), only.as_str()),
        [first, second] => (first.as_str(), second.as_str()),
        _ => return None,
    };
    out.extend([decl(align, a), decl(justify, j)]);
    Some(())
}

#[cold]
#[inline(never)]
fn expand_text_decoration(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    const LINES: &[&str] = &["none", "underline", "overline", "line-through"];
    const STYLES: &[&str] = &["solid", "double", "dotted", "dashed", "wavy"];
    let mut lines: Vec<&str> = Vec::new();
    let mut style = None;
    let mut color = None;
    let mut thickness = None;
    for &tok in tokens {
        if keyword_in(tok, LINES) {
            lines.push(tok);
        } else if style.is_none() && keyword_in(tok, STYLES) {
            style = Some(tok);
        } else if color.is_none() && is_color_token(tok) {
            color = Some(tok);
        } else if thickness.is_none()
            && (keyword_in(tok, &["auto", "from-font"]) || is_length_like(tok))
        {
            thickness = Some(tok);
        } else {
            return None;
        }
    }
    let line_text = if lines.is_empty() {
        "initial".to_owned()
    } else {
        lines.join(" ")
    };
    out.extend([
        decl(TextDecorationLine, &line_text),
        decl(TextDecorationStyle, style.unwrap_or("initial")),
        decl(TextDecorationColor, color.unwrap_or("initial")),
        decl(TextDecorationThickness, thickness.unwrap_or("initial")),
    ]);
    Some(())
}

fn expand_text_wrap(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let mut mode = None;
    let mut style = None;
    for &tok in tokens {
        if mode.is_none() && keyword_in(tok, &["wrap", "nowrap"]) {
            mode = Some(tok);
        } else if style.is_none() && keyword_in(tok, &["auto", "balance", "pretty"]) {
            style = Some(tok);
        } else {
            return None;
        }
    }
    (mode.is_some() || style.is_some()).then_some(())?;
    out.push(decl(TextWrapMode, mode.unwrap_or("initial")));
    out.push(decl(TextWrapStyle, style.unwrap_or("initial")));
    Some(())
}

fn is_collapse_keyword(tok: &str) -> bool {
    keyword_in(
        tok,
        &[
            "collapse",
            "preserve",
            "preserve-breaks",
            "break-spaces",
            "preserve-spaces",
        ],
    )
}

fn expand_white_space(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let legacy = match tokens {
        [only] if keyword_in(only, &["normal"]) => Some(("collapse", "wrap")),
        [only] if keyword_in(only, &["nowrap"]) => Some(("collapse", "nowrap")),
        [only] if keyword_in(only, &["pre"]) => Some(("preserve", "nowrap")),
        [only] if keyword_in(only, &["pre-wrap"]) => Some(("preserve", "wrap")),
        [only] if keyword_in(only, &["pre-line"]) => Some(("preserve-breaks", "wrap")),
        [only] if keyword_in(only, &["break-spaces"]) => Some(("break-spaces", "wrap")),
        _ => None,
    };
    if let Some((collapse, mode)) = legacy {
        out.push(decl(TextWrapMode, mode));
        out.push(decl(WhiteSpaceCollapse, collapse));
        return Some(());
    }
    let (collapse, mode) = match tokens {
        [only] if is_collapse_keyword(only) => (*only, "wrap"),
        [only] if keyword_in(only, &["wrap", "nowrap"]) => ("collapse", *only),
        [a, b] if is_collapse_keyword(a) && keyword_in(b, &["wrap", "nowrap"]) => (*a, *b),
        [a, b] if keyword_in(a, &["wrap", "nowrap"]) && is_collapse_keyword(b) => (*b, *a),
        _ => return None,
    };
    out.push(decl(TextWrapMode, mode));
    out.push(decl(WhiteSpaceCollapse, collapse));
    Some(())
}

#[cold]
#[inline(never)]
fn expand_list_style(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let mut style_type = None;
    let mut position = None;
    let mut image = None;
    for &tok in tokens {
        if position.is_none() && keyword_in(tok, &["inside", "outside"]) {
            position = Some(tok);
        } else if image.is_none() && starts_with_ignore_ascii_case(tok, b"url(") {
            image = Some(tok);
        } else if style_type.is_none() {
            style_type = Some(tok);
        } else if image.is_none() && tok.eq_ignore_ascii_case("none") {
            image = Some(tok);
        } else {
            return None;
        }
    }
    out.extend([
        decl(ListStyleType, style_type.unwrap_or("initial")),
        decl(ListStylePosition, position.unwrap_or("initial")),
        decl(ListStyleImage, image.unwrap_or("initial")),
    ]);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expanded(shorthand: ShorthandId, value: &str) -> Vec<(PropertyId, String)> {
        expand_shorthand(shorthand, value, &StyleLimits::default())
            .unwrap_or_default()
            .into_iter()
            .map(|d| (d.property, d.value))
            .collect()
    }

    fn values(shorthand: ShorthandId, value: &str) -> Vec<String> {
        expanded(shorthand, value)
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn props(shorthand: ShorthandId, value: &str) -> Vec<PropertyId> {
        expanded(shorthand, value)
            .into_iter()
            .map(|(p, _)| p)
            .collect()
    }

    #[test]
    fn text_wrap_and_white_space_shorthands() {
        assert_eq!(
            props(WhiteSpace, "pre-wrap"),
            [TextWrapMode, WhiteSpaceCollapse]
        );
        assert_eq!(values(WhiteSpace, "pre-wrap"), ["wrap", "preserve"]);
        assert_eq!(values(WhiteSpace, "nowrap"), ["nowrap", "collapse"]);
        assert_eq!(values(WhiteSpace, "inherit"), ["inherit", "inherit"]);
        assert_eq!(props(TextWrap, "nowrap"), [TextWrapMode, TextWrapStyle]);
        assert_eq!(values(TextWrap, "nowrap"), ["nowrap", "initial"]);
        assert_eq!(values(TextWrap, "balance"), ["initial", "balance"]);
        assert!(expanded(WhiteSpace, "pre nowrap").is_empty());
        assert!(expanded(TextWrap, "nowrap balance extra").is_empty());
    }

    #[test]
    fn box_shorthands() {
        assert_eq!(values(Margin, "1px"), ["1px"; 4]);
        assert_eq!(values(Padding, "1px 2px"), ["1px", "2px", "1px", "2px"]);
        assert_eq!(props(Inset, "1px 2px 3px"), [Top, Right, Bottom, Left]);
        assert_eq!(values(Inset, "1px 2px 3px"), ["1px", "2px", "3px", "2px"]);
        assert_eq!(
            values(Margin, "1px 2px 3px 4px"),
            ["1px", "2px", "3px", "4px"]
        );
        assert!(expanded(Margin, "1px 2px 3px 4px 5px").is_empty());
    }

    #[test]
    fn border_radius_and_borders() {
        let radius = ["10px 5px", "20px 5px", "10px 5px", "20px 5px"];
        assert_eq!(values(BorderRadius, "10px 20px / 5px"), radius);
        let border = expanded(Border, "1px solid red");
        assert_eq!(border.len(), 12);
        assert_eq!(border.first().map(|(p, _)| *p), Some(BorderTopWidth));
        assert_eq!(
            values(BorderLeft, "2px dashed"),
            ["2px", "dashed", "initial"]
        );
        assert_eq!(values(Outline, "red 2px"), ["2px", "initial", "red"]);
    }

    #[test]
    fn border_math_width_functions() {
        assert_eq!(
            values(BorderTop, "max(1px, .0625rem) solid"),
            ["max(1px, .0625rem)", "solid", "initial"]
        );
        assert_eq!(
            values(BorderLeft, "calc(8px / 2) dashed red"),
            ["calc(8px / 2)", "dashed", "red"]
        );
        assert_eq!(
            values(Outline, "calc(8px / 2) solid"),
            ["calc(8px / 2)", "solid", "initial"]
        );
        let border = values(Border, "calc(8px / 2) solid");
        assert_eq!(border.len(), 12);
        assert_eq!(border.first().map(String::as_str), Some("calc(8px / 2)"));
        assert_eq!(border.get(1).map(String::as_str), Some("solid"));
        assert!(expanded(Border, "bogus(1px) solid").is_empty());
        assert!(expanded(Outline, "calc(8px / 2) bogus").is_empty());
    }

    #[test]
    fn flex_font_and_misc() {
        assert_eq!(values(Flex, "none"), ["0", "0", "auto"]);
        assert_eq!(values(Flex, "1"), ["1", "1", "0%"]);
        assert_eq!(values(FlexFlow, "wrap column"), ["column", "wrap"]);
        let font_props = [FontStyle, FontWeight, FontSize, LineHeight, FontFamily];
        assert_eq!(props(Font, "italic bold 12px/1.5 Arial"), font_props);
        let font_values = ["italic", "bold", "12px", "1.5", "Arial"];
        assert_eq!(values(Font, "italic bold 12px/1.5 Arial"), font_values);
        assert_eq!(values(Gap, "10px 20px"), ["10px", "20px"]);
        assert_eq!(values(GridGap, "5px"), ["5px", "5px"]);
        assert_eq!(values(Overflow, "hidden auto"), ["hidden", "auto"]);
        assert!(expanded(Overflow, "bogus").is_empty());
        assert_eq!(values(PlaceItems, "center"), ["center", "center"]);
        assert_eq!(values(PlaceSelf, "start end"), ["start", "end"]);
    }

    #[test]
    fn background_decoration_list_and_wide() {
        let bg = values(Background, "url(x.png) no-repeat #fff");
        assert_eq!(bg, ["#fff", "url(x.png)"]);
        let decoration = ["underline", "solid", "red", "2px"];
        assert_eq!(
            values(TextDecoration, "underline solid red 2px"),
            decoration
        );
        assert_eq!(
            values(ListStyle, "square inside"),
            ["square", "inside", "initial"]
        );
        assert_eq!(values(Margin, "inherit"), ["inherit"; 4]);
        assert_eq!(expanded(Border, "unset").len(), 12);
        assert!(expanded(Margin, "").is_empty());
    }

    #[test]
    fn grid_line_and_area_shorthands() {
        assert_eq!(values(GridColumn, "1 / 3"), ["1", "3"]);
        assert_eq!(values(GridColumn, "3"), ["3", "auto"]);
        assert_eq!(values(GridColumn, "header"), ["header", "header"]);
        assert_eq!(values(GridRow, "span 2 / -1"), ["span 2", "-1"]);
        assert_eq!(props(GridColumn, "1 / 2"), [GridColumnStart, GridColumnEnd]);
        assert!(expanded(GridColumn, "1 / 2 / 3").is_empty());
        let ids = [GridRowStart, GridColumnStart, GridRowEnd, GridColumnEnd];
        assert_eq!(props(GridArea, "a / b / c / d"), ids);
        assert_eq!(values(GridArea, "a / b"), ["a", "b", "a", "b"]);
        assert!(expanded(GridArea, "a / b / c / d / e").is_empty());
    }

    #[test]
    fn grid_template_shorthand_expands() {
        let decls = expand_grid_template("\"a b\"min-content/1fr 2fr", &StyleLimits::default())
            .unwrap_or_default()
            .into_iter()
            .map(|d| (d.property, d.value))
            .collect::<Vec<_>>();
        assert_eq!(
            decls,
            [
                (GridTemplateAreas, "\"a b\"".to_owned()),
                (GridTemplateRows, "min-content".to_owned()),
                (GridTemplateColumns, "1fr 2fr".to_owned()),
            ]
        );
    }

    #[test]
    fn grid_template_adjacent_quoted_rows() {
        let decls = |raw: &str| {
            expand_grid_template(raw, &StyleLimits::default())
                .unwrap_or_default()
                .into_iter()
                .map(|d| (d.property, d.value))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            decls("\"a b\"\"c c\"/auto 1fr"),
            [
                (GridTemplateAreas, "\"a b\" \"c c\"".to_owned()),
                (GridTemplateRows, "auto auto".to_owned()),
                (GridTemplateColumns, "auto 1fr".to_owned()),
            ]
        );
        assert_eq!(
            decls("\"a\"40px\"b\"auto"),
            [
                (GridTemplateAreas, "\"a\" \"b\"".to_owned()),
                (GridTemplateRows, "40px auto".to_owned()),
                (GridTemplateColumns, "none".to_owned()),
            ]
        );
        assert!(expand_grid_template("\"a b\"\"c c", &StyleLimits::default()).is_none());
        assert!(expand_grid_template("\"a\" 40px 20px", &StyleLimits::default()).is_none());
    }

    #[test]
    fn grid_and_all_shorthands() {
        let grid_props = [
            GridTemplateRows,
            GridTemplateColumns,
            GridTemplateAreas,
            GridAutoFlow,
            GridAutoRows,
            GridAutoColumns,
        ];
        assert_eq!(props(Grid, "10px 10px / minmax(auto, 0px)"), grid_props);
        assert_eq!(
            values(Grid, "10px 10px / minmax(auto, 0px)"),
            [
                "10px 10px",
                "minmax(auto, 0px)",
                "none",
                "row",
                "auto",
                "auto"
            ]
        );
        assert_eq!(
            values(Grid, "auto-flow dense 20px / 1fr 1fr"),
            ["none", "none", "1fr 1fr", "row dense", "20px", "auto"]
        );
        assert_eq!(
            values(Grid, "1fr / auto-flow dense 20px"),
            ["none", "1fr", "none", "column dense", "auto", "20px"]
        );
        let all_props = props(All, "initial");
        assert!(!all_props.contains(&Direction));
        assert!(!all_props.contains(&BlockSize));
        assert!(all_props.contains(&Color));
        assert!(expanded(All, "red").is_empty());
        assert_eq!(values(All, "inherit")[0], "inherit");
    }

    #[test]
    fn place_alignment_phrases() {
        assert_eq!(
            values(PlaceContent, "safe center"),
            ["safe center", "safe center"]
        );
        assert_eq!(
            values(PlaceItems, "first baseline end"),
            ["first baseline", "end"]
        );
        assert_eq!(
            values(PlaceSelf, "last baseline"),
            ["last baseline", "last baseline"]
        );
        assert!(expanded(PlaceContent, "safe center end end").is_empty());
    }

    #[test]
    fn logical_shorthands() {
        assert_eq!(values(MarginBlock, "1px 2px"), ["1px", "2px"]);
        assert_eq!(values(PaddingInline, "3px"), ["3px", "3px"]);
        assert_eq!(
            props(InsetBlock, "1px 2px"),
            [InsetBlockStart, InsetBlockEnd]
        );
        let width_props = props(BorderBlockWidth, "1px 2px");
        assert_eq!(width_props, [BorderBlockStartWidth, BorderBlockEndWidth]);
        assert_eq!(values(BorderInlineColor, "red blue"), ["red", "blue"]);
        let border = values(BorderBlock, "1px solid red");
        assert_eq!(border, ["1px", "solid", "red", "1px", "solid", "red"]);
        assert_eq!(props(BorderInline, "red").len(), 6);
    }

    #[test]
    fn shorthand_longhand_table() {
        let flex = shorthand_longhands("FLEX");
        assert_eq!(flex, Some(("flex", &[FlexGrow, FlexShrink, FlexBasis][..])));
        let border = shorthand_longhands(" border ");
        assert_eq!(
            border.map(|(name, ids)| (name, ids.len())),
            Some(("border", 12))
        );
        let template = shorthand_longhands("grid-template");
        assert_eq!(
            template,
            Some((
                "grid-template",
                &[GridTemplateAreas, GridTemplateRows, GridTemplateColumns][..]
            ))
        );
        assert!(shorthand_longhands("margin-top").is_none());
        assert!(shorthand_longhands("bogus").is_none());
        let grid_gap = shorthand_longhands("grid-gap");
        assert_eq!(grid_gap, Some(("grid-gap", &[RowGap, ColumnGap][..])));
    }

    #[test]
    fn simple_ws_fast_path_matches_split_components() {
        let limits = StyleLimits::default();
        let cases = [
            (Margin, "1px 2px"),
            (Border, "1px solid #ccc"),
            (Flex, "1 0 auto"),
            (Background, "#fff"),
            (Padding, "0"),
            (Overflow, "hidden auto"),
            (Gap, "8px"),
        ];
        for (shorthand, raw) in cases {
            let mut buf = [""; 8];
            let count = try_split_simple_ws(raw, &mut buf).expect("simple value");
            let tokens = split_components(raw, &limits).expect("tokens");
            assert_eq!(&buf[..count], tokens.as_slice(), "{raw}");
            let mut fast = Vec::new();
            expand_shorthand_into(shorthand, raw, &limits, &mut fast);
            let mut slow = Vec::new();
            expand_tokens(shorthand, &tokens, &mut slow).expect("slow expand");
            let fast_pairs: Vec<_> = fast
                .iter()
                .map(|d| (d.property, d.value.as_str()))
                .collect();
            let slow_pairs: Vec<_> = slow
                .iter()
                .map(|d| (d.property, d.value.as_str()))
                .collect();
            assert_eq!(fast_pairs, slow_pairs, "{raw}");
        }
    }

    #[test]
    fn logical_edge_shorthands() {
        assert_eq!(
            values(BorderInlineStart, "1px solid red"),
            ["1px", "solid", "red"]
        );
        assert_eq!(
            values(BorderInlineEnd, "2px dashed blue"),
            ["2px", "dashed", "blue"]
        );
        let block_start = [
            BorderBlockStartWidth,
            BorderBlockStartStyle,
            BorderBlockStartColor,
        ];
        assert_eq!(props(BorderBlockStart, "1px solid red"), block_start);
        let block_end = [
            BorderBlockEndWidth,
            BorderBlockEndStyle,
            BorderBlockEndColor,
        ];
        assert_eq!(props(BorderBlockEnd, "1px solid red"), block_end);
    }
}
