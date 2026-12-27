// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Value parsers for cascade application: keywords, lengths, colors, and fonts.

#![forbid(unsafe_code)]

use crate::computed::{
    AlignValue, AspectRatio, BlendMode, BorderCollapse, BorderStyle, BoxSizing, CaptionSide,
    ClearSide, CornerRadius, Direction, DisplayMode, FlexDirection, FlexWrap, FloatSide, FontStyle,
    GapValue, GenericFamily, LengthPct, LengthPctAuto, LineBreakMode, LineHeightValue,
    ListStyleType, OutlineStyle, OverflowMode, OverflowWrap, PositionKind, Rgba8, StylePool,
    TabSize, TableLayoutMode, TextAlign, TextOrientation, TextWrapMode, TextWrapStyle, Visibility,
    WhiteSpaceCollapse, WordBreak, WritingMode, COLOR_SCHEME_DARK, COLOR_SCHEME_LIGHT,
};
use crate::limits::StyleLimits;
use crate::properties::{
    parse_css_wide, PropertyId, CONTAINER_TYPE_INLINE_SIZE, CONTAINER_TYPE_NORMAL,
    CONTAINER_TYPE_SIZE,
};
use crate::values::calc::{
    eval_angle, eval_number, parse_length_or_pct_tree_with, strip_prefix_ci, AnchorFunctions,
    CalcLength,
};
use crate::values::color::{parse_specified_color, Color, SpecifiedColor};
use crate::values::{parse_color, parse_length_or_pct, ColorValue, EvalContext, ResolvedLengthPct};

fn find_ci<T: Copy>(table: &[T], as_str: fn(T) -> &'static str, trimmed: &str) -> Option<T> {
    table
        .iter()
        .copied()
        .find(|value| crate::ascii::eq_ci(as_str(*value), trimmed))
}

fn find_str<T: Copy>(table: &[(&str, T)], trimmed: &str) -> Option<T> {
    find_str_index(table, trimmed).map(|index| table[index].1)
}

fn find_str_index<T>(table: &[(&str, T)], trimmed: &str) -> Option<usize> {
    table
        .iter()
        .position(|(name, _)| crate::ascii::eq_ci(name, trimmed))
}

fn eq_words_ci(left: &str, right: &str) -> bool {
    let mut left_words = left.split_ascii_whitespace();
    let mut right_words = right.split_ascii_whitespace();
    loop {
        match (left_words.next(), right_words.next()) {
            (Some(l), Some(r)) if crate::ascii::eq_ci(l, r) => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

macro_rules! enum_parsers {
    ($(($name:ident, $ty:ty, [$($variant:ident),* $(,)?]);)*) => {
        $(
            pub(crate) fn $name(v: &str) -> Option<$ty> {
                let table: &[$ty] = &[$(<$ty>::$variant),*];
                find_ci(table, <$ty>::as_str, v.trim_ascii())
            }
        )*
    };
}

enum_parsers!(
    (parse_display_keyword, DisplayMode, [None, Contents, Block, Inline, InlineBlock, Flex, InlineFlex, Grid, InlineGrid, Table, InlineTable, TableRowGroup, TableHeaderGroup, TableFooterGroup, TableRow, TableCell, TableColumn, TableColumnGroup, TableCaption, ListItem, FlowRoot, Ruby, BlockRuby, RubyBase, RubyBaseContainer, RubyText, RubyTextContainer]);
    (parse_position, PositionKind, [Static, Relative, Absolute, Fixed, Sticky]);
    (parse_float_physical, FloatSide, [None, Left, Right]);
    (parse_clear_physical, ClearSide, [None, Left, Right, Both]);
    (parse_box_sizing, BoxSizing, [ContentBox, BorderBox]);
    (parse_writing_mode, WritingMode, [HorizontalTb, VerticalRl, VerticalLr, SidewaysRl, SidewaysLr]);
    (parse_text_orientation, TextOrientation, [Mixed, Upright, Sideways]);
    (parse_direction, Direction, [Ltr, Rtl]);
    (parse_overflow, OverflowMode, [Visible, Hidden, Clip, Scroll, Auto]);
    (parse_white_space_collapse, WhiteSpaceCollapse, [Collapse, Preserve, PreserveBreaks, BreakSpaces, PreserveSpaces]);
    (parse_text_wrap_mode, TextWrapMode, [Wrap, Nowrap]);
    (parse_text_wrap, TextWrapStyle, [Auto, Stable, Balance, Pretty]);
    (parse_word_break, WordBreak, [Normal, BreakAll, KeepAll, BreakWord]);
    (parse_overflow_wrap, OverflowWrap, [Normal, BreakWord, Anywhere]);
    (parse_line_break, LineBreakMode, [Auto, Loose, Normal, Strict, Anywhere]);
    (parse_border_style, BorderStyle, [None, Hidden, Dotted, Dashed, Solid, Double, Groove, Ridge, Inset, Outset]);
    (parse_visibility, Visibility, [Visible, Hidden, Collapse]);
    (parse_flex_direction, FlexDirection, [Row, RowReverse, Column, ColumnReverse]);
    (parse_table_layout, TableLayoutMode, [Auto, Fixed]);
    (parse_border_collapse, BorderCollapse, [Separate, Collapse]);
    (parse_caption_side, CaptionSide, [Top, Bottom]);
    (parse_blend_mode, BlendMode, [Normal, Multiply, Screen, Overlay, Darken, Lighten, ColorDodge, ColorBurn, HardLight, SoftLight, Difference, Exclusion, Hue, Saturation, Color, Luminosity]);
);

fn parse_display_single(trimmed: &str) -> Option<(DisplayMode, bool)> {
    const ALIASES: &[(&str, (DisplayMode, bool))] = &[
        ("math", (DisplayMode::InlineBlock, false)),
        ("flow", (DisplayMode::Block, false)),
        ("-webkit-box", (DisplayMode::Flex, true)),
        ("-webkit-flex", (DisplayMode::Flex, false)),
        ("-webkit-inline-box", (DisplayMode::InlineFlex, true)),
        ("-webkit-inline-flex", (DisplayMode::InlineFlex, false)),
    ];
    find_str(ALIASES, trimmed).or_else(|| parse_display_keyword(trimmed).map(|mode| (mode, false)))
}

#[inline(never)]
fn parse_display_multi(trimmed: &str) -> Option<DisplayMode> {
    #[derive(Clone, Copy, PartialEq)]
    enum Out {
        Block,
        Inline,
    }
    #[derive(Clone, Copy, PartialEq)]
    enum In {
        Flow,
        FlowRoot,
        Table,
        Flex,
        Grid,
        Ruby,
        Math,
    }

    const INSIDE: &[(&str, In)] = &[
        ("flow", In::Flow),
        ("flow-root", In::FlowRoot),
        ("table", In::Table),
        ("flex", In::Flex),
        ("grid", In::Grid),
        ("ruby", In::Ruby),
        ("math", In::Math),
    ];
    const OUTS: &[(&str, Out)] = &[("block", Out::Block), ("inline", Out::Inline)];
    let (mut out, mut inside, mut list_item, mut count) = (None, None, false, 0u8);
    for word in trimmed.split_ascii_whitespace() {
        count += 1;
        if count > 3 {
            return None;
        }
        if let Some(kind) = find_str(OUTS, word) {
            if out.replace(kind).is_some() {
                return None;
            }
        } else if crate::ascii::eq_ci(word, "list-item") {
            if list_item {
                return None;
            }
            list_item = true;
        } else if inside.replace(find_str(INSIDE, word)?).is_some() {
            return None;
        }
    }
    let o = out.unwrap_or(Out::Block);
    let i = inside.unwrap_or(In::Flow);
    match (o, i) {
        (Out::Block, In::Flow) if list_item => Some(DisplayMode::ListItem),
        (Out::Block, In::FlowRoot) if list_item => Some(DisplayMode::FlowRootListItem),
        (Out::Inline, In::Flow) if list_item => Some(DisplayMode::InlineListItem),
        (Out::Inline, In::FlowRoot) if list_item => Some(DisplayMode::InlineFlowRootListItem),
        _ if list_item => None,
        (Out::Block, In::Flow | In::Math) => Some(DisplayMode::Block),
        (Out::Block, In::FlowRoot) => Some(DisplayMode::FlowRoot),
        (Out::Block, In::Flex) => Some(DisplayMode::Flex),
        (Out::Block, In::Grid) => Some(DisplayMode::Grid),
        (Out::Block, In::Table) => Some(DisplayMode::Table),
        (Out::Block, In::Ruby) => Some(DisplayMode::BlockRuby),
        (Out::Inline, In::Flow) => Some(DisplayMode::Inline),
        (Out::Inline, In::FlowRoot | In::Math) => Some(DisplayMode::InlineBlock),
        (Out::Inline, In::Flex) => Some(DisplayMode::InlineFlex),
        (Out::Inline, In::Grid) => Some(DisplayMode::InlineGrid),
        (Out::Inline, In::Table) => Some(DisplayMode::InlineTable),
        (Out::Inline, In::Ruby) => Some(DisplayMode::Ruby),
    }
}

#[inline(never)]
pub(super) fn parse_display(v: &str) -> Option<(DisplayMode, bool)> {
    let trimmed = v.trim_ascii();
    if !trimmed.bytes().any(|b| b.is_ascii_whitespace()) {
        return parse_display_single(trimmed);
    }
    parse_display_multi(trimmed).map(|mode| (mode, false))
}

fn is_quoted_css_string(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 2 || (b[0] != b'"' && b[0] != b'\'') || b[b.len() - 1] != b[0] {
        return false;
    }
    let quote = b[0];
    let mut i = 1;
    while i + 1 < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == quote {
            return false;
        }
        i += 1;
    }
    i + 1 == b.len()
}

fn is_css_wide_word(tok: &str) -> bool {
    const WORDS: &[&str] = &["initial", "inherit", "unset", "revert", "revert-layer"];
    crate::ascii::eq_ci_any(tok, WORDS)
}

fn is_valid_counter_ident(s: &str) -> bool {
    let t = s.trim_ascii();
    !t.is_empty()
        && !crate::ascii::eq_ci(t, "none")
        && !is_css_wide_word(t)
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80)
        && !t.as_bytes()[0].is_ascii_digit()
}

fn split_css_quoted(input: &str, sep: u8) -> Option<Vec<&str>> {
    let bytes = input.as_bytes();
    let (mut out, mut start, mut i, mut depth, mut quote) = (Vec::new(), 0, 0, 0u32, 0u8);
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
            i += 1;
            continue;
        }
        if b == b'(' {
            depth = depth.checked_add(1)?;
        } else if b == b')' {
            depth = depth.checked_sub(1)?;
        } else if depth == 0 && ((sep == b' ' && b.is_ascii_whitespace()) || b == sep) {
            let part = input[start..i].trim_ascii();
            if !part.is_empty() {
                out.push(part);
            } else if sep == b',' {
                return None;
            }
            start = i + 1;
        }
        i += 1;
    }
    if depth != 0 || quote != 0 {
        return None;
    }
    let tail = input[start..].trim_ascii();
    if !tail.is_empty() {
        out.push(tail);
    } else if sep == b',' && !out.is_empty() {
        return None;
    }
    Some(out)
}

#[inline(never)]
fn is_valid_counter_style(s: &str) -> bool {
    let t = s.trim_ascii();
    if is_valid_counter_ident(t) {
        return true;
    }
    let Some(rest) = strip_prefix_ci(t, "symbols(").and_then(|r| r.strip_suffix(')')) else {
        return false;
    };
    let Some(toks) = split_css_quoted(rest.trim_ascii(), b' ') else {
        return false;
    };
    let mut iter = toks.iter().peekable();
    let mut need_two = false;
    const KINDS: &[&str] = &["cyclic", "numeric", "alphabetic", "symbolic", "fixed"];
    if let Some(&first) = iter.peek() {
        if !is_quoted_css_string(first) {
            if !crate::ascii::eq_ci_any(first, KINDS) {
                return false;
            }
            need_two =
                crate::ascii::eq_ci(first, "numeric") || crate::ascii::eq_ci(first, "alphabetic");
            iter.next();
        }
    }
    let mut count = 0usize;
    for &tok in iter {
        if !is_quoted_css_string(tok) {
            return false;
        }
        count += 1;
    }
    count >= if need_two { 2 } else { 1 }
}

fn is_valid_counter_fn(tok: &str, multi: bool, _limits: &StyleLimits) -> bool {
    let open = tok.find('(');
    let (Some(i), true) = (open, tok.ends_with(')')) else {
        return false;
    };
    let inner = tok[i + 1..tok.len() - 1].trim_ascii();
    let Some(parts) = split_css_quoted(inner, b',') else {
        return false;
    };
    let (min, max) = if multi { (2, 3) } else { (1, 2) };
    if !(min..=max).contains(&parts.len()) {
        return false;
    }
    if !is_valid_counter_ident(parts[0]) {
        return false;
    }
    if multi && !is_quoted_css_string(parts[1].trim_ascii()) {
        return false;
    }
    let style = if multi { parts.get(2) } else { parts.get(1) };
    style.is_none_or(|st| is_valid_counter_style(st))
}

#[inline(never)]
pub(super) fn is_valid_content(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> bool {
    let trimmed = v.trim_ascii();
    if trimmed.is_empty() {
        return false;
    }
    if crate::ascii::eq_ci_any(trimmed, &["normal", "none"]) {
        return true;
    }
    let Some(tokens) = split_css_quoted(trimmed, b' ') else {
        return false;
    };
    let (mut before, mut after, mut seen_slash) = (0usize, 0usize, false);
    for tok in tokens {
        if tok == "/" {
            if seen_slash || before == 0 {
                return false;
            }
            seen_slash = true;
            continue;
        }
        if seen_slash {
            if !is_quoted_css_string(tok) {
                return false;
            }
            after += 1;
            continue;
        }
        let ok = is_quoted_css_string(tok)
            || crate::ascii::eq_ci_any(
                tok,
                &[
                    "open-quote",
                    "close-quote",
                    "no-open-quote",
                    "no-close-quote",
                ],
            )
            || (tok.len() > 8
                && tok.as_bytes()[..8].eq_ignore_ascii_case(b"counter(")
                && is_valid_counter_fn(tok, false, limits))
            || (tok.len() > 9
                && tok.as_bytes()[..9].eq_ignore_ascii_case(b"counters(")
                && is_valid_counter_fn(tok, true, limits))
            || (!crate::ascii::eq_ci(tok, "none")
                && crate::computed::bg_filters::parse_background_images(tok, ctx, false, limits)
                    .is_some_and(|v| v.len() == 1));
        if !ok {
            return false;
        }
        before += 1;
    }
    before > 0 && (!seen_slash || after > 0)
}

/// True for `inline-start`, false for `inline-end`, None for other keywords.
fn inline_side(trimmed: &str) -> Option<bool> {
    if crate::ascii::eq_ci(trimmed, "inline-start") {
        Some(true)
    } else if crate::ascii::eq_ci(trimmed, "inline-end") {
        Some(false)
    } else {
        None
    }
}

/// Logical start maps to left in LTR and right in RTL; end is the opposite.
fn inline_left(start: bool, direction: Direction) -> bool {
    start != (direction == Direction::Rtl)
}

#[inline(never)]
pub(super) fn parse_float(v: &str, direction: Direction) -> Option<FloatSide> {
    let trimmed = v.trim_ascii();
    if let Some(start) = inline_side(trimmed) {
        let side = if inline_left(start, direction) {
            FloatSide::Left
        } else {
            FloatSide::Right
        };
        return Some(side);
    }
    parse_float_physical(trimmed)
}

#[inline(never)]
pub(super) fn parse_clear(v: &str, direction: Direction) -> Option<ClearSide> {
    let trimmed = v.trim_ascii();
    if let Some(start) = inline_side(trimmed) {
        let side = if inline_left(start, direction) {
            ClearSide::Left
        } else {
            ClearSide::Right
        };
        return Some(side);
    }
    parse_clear_physical(trimmed)
}
const TEXT_ALIGN_ALIASES: &[(&str, TextAlign)] = &[
    ("-webkit-center", TextAlign::Center),
    ("-moz-center", TextAlign::Center),
    ("-webkit-left", TextAlign::Left),
    ("-moz-left", TextAlign::Left),
    ("-webkit-right", TextAlign::Right),
    ("-moz-right", TextAlign::Right),
    ("-webkit-auto", TextAlign::Start),
    ("-webkit-match-parent", TextAlign::Start),
    ("match-parent", TextAlign::Start),
];
const TEXT_ALIGN_KEYWORDS: &[(&str, TextAlign)] = &[
    ("start", TextAlign::Start),
    ("end", TextAlign::End),
    ("left", TextAlign::Left),
    ("right", TextAlign::Right),
    ("center", TextAlign::Center),
    ("justify", TextAlign::Justify),
];
pub(crate) fn parse_text_align_keyword(v: &str) -> Option<TextAlign> {
    find_str(TEXT_ALIGN_KEYWORDS, v.trim_ascii())
}

pub(super) fn is_internal_center(v: &str) -> bool {
    let trimmed = v.trim_ascii();
    crate::ascii::eq_ci(trimmed, "-moz-center-or-inherit")
        || crate::ascii::eq_ci(trimmed, "-internal-center")
}

#[inline(never)]
pub(super) fn parse_text_align(v: &str) -> Option<TextAlign> {
    let trimmed = v.trim_ascii();
    find_str(TEXT_ALIGN_ALIASES, trimmed).or_else(|| parse_text_align_keyword(trimmed))
}
const FONT_STYLE_KEYWORDS: &[FontStyle] =
    &[FontStyle::Normal, FontStyle::Italic, FontStyle::Oblique];

pub(crate) fn parse_font_style_keyword(v: &str) -> Option<FontStyle> {
    find_ci(FONT_STYLE_KEYWORDS, FontStyle::as_str, v.trim_ascii())
}

#[inline(never)]
pub(super) fn parse_font_style_ctx(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<FontStyle> {
    let trimmed = v.trim_ascii();
    if let Some(style) = parse_font_style_keyword(trimmed) {
        return Some(style);
    }
    let rest = strip_prefix_ci(trimmed, "oblique")?;
    if rest.is_empty() {
        return Some(FontStyle::Oblique);
    }
    if !rest.as_bytes().first()?.is_ascii_whitespace() {
        return None;
    }
    let angle_text = rest.trim_ascii();
    let degrees = eval_angle(angle_text, ctx, limits)? as f32;
    if !angle_text.contains('(') && !(-90.0..=90.0).contains(&degrees) {
        return None;
    }
    Some(FontStyle::oblique(degrees, true))
}

#[inline(never)]
pub(super) fn parse_outline_style(v: &str) -> Option<OutlineStyle> {
    let trimmed = v.trim_ascii();
    if crate::ascii::eq_ci(trimmed, "auto") {
        return Some(OutlineStyle::Auto);
    }
    let style = parse_border_style(trimmed)?;
    if style == BorderStyle::Hidden {
        return None;
    }
    Some(OutlineStyle::Style(style))
}
pub(crate) fn parse_flex_wrap_keyword(v: &str) -> Option<FlexWrap> {
    const KEYWORDS: &[(&str, FlexWrap)] = &[
        ("nowrap", FlexWrap::NoWrap),
        ("wrap", FlexWrap::Wrap),
        ("wrap-reverse", FlexWrap::WrapReverse),
        ("balance", FlexWrap::Balance),
        ("wrap-reverse balance", FlexWrap::WrapReverseBalance),
    ];
    find_str(KEYWORDS, v.trim_ascii())
}

#[inline(never)]
pub(super) fn parse_flex_wrap(v: &str) -> Option<FlexWrap> {
    let (mut wrap, mut reverse, mut balance, mut nowrap, mut count) =
        (false, false, false, false, 0usize);
    for word in v.trim_ascii().split_ascii_whitespace() {
        count += 1;
        if crate::ascii::eq_ci(word, "wrap") {
            wrap = true;
        } else if crate::ascii::eq_ci(word, "wrap-reverse") {
            reverse = true;
        } else if crate::ascii::eq_ci(word, "balance") {
            balance = true;
        } else if crate::ascii::eq_ci(word, "nowrap") {
            nowrap = true;
        } else {
            return None;
        }
    }
    if wrap && reverse {
        return None;
    }
    if nowrap {
        return (count == 1).then_some(FlexWrap::NoWrap);
    }
    if count == 0 || count > 2 {
        return None;
    }
    if balance {
        return Some(if reverse {
            FlexWrap::WrapReverseBalance
        } else {
            FlexWrap::Balance
        });
    }
    if reverse {
        return Some(FlexWrap::WrapReverse);
    }
    wrap.then_some(FlexWrap::Wrap)
}

pub(super) fn parse_box_orient(v: &str) -> Option<bool> {
    const AXES: &[(&str, bool)] = &[
        ("vertical", true),
        ("block-axis", true),
        ("horizontal", false),
        ("inline-axis", false),
    ];
    find_str(AXES, v.trim_ascii())
}

pub(super) fn parse_line_clamp(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<u32> {
    if crate::ascii::eq_ci(v.trim_ascii(), "none") {
        return Some(0);
    }
    let n = parse_integer(v, ctx, limits)?;
    u32::try_from(n).ok().filter(|lines| *lines >= 1)
}

#[inline(never)]
pub(super) fn parse_color_scheme(v: &str) -> Option<u8> {
    let trimmed = v.trim_ascii();
    if crate::ascii::eq_ci(trimmed, "normal") {
        return Some(0);
    }
    let mut bits = 0u8;
    let mut seen_only = false;
    let mut count = 0usize;
    for token in trimmed.split_ascii_whitespace() {
        count += 1;
        if crate::ascii::eq_ci(token, "light") {
            bits |= COLOR_SCHEME_LIGHT;
        } else if crate::ascii::eq_ci(token, "dark") {
            bits |= COLOR_SCHEME_DARK;
        } else if crate::ascii::eq_ci(token, "only") {
            if seen_only {
                return None;
            }
            seen_only = true;
        } else if crate::ascii::eq_ci(token, "normal")
            || parse_css_wide(token).is_some()
            || !token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return None;
        }
    }
    (count > 0).then_some(bits)
}

pub(super) fn parse_container_type(v: &str) -> Option<u8> {
    const TYPES: &[(&str, u8)] = &[
        ("inline-size", CONTAINER_TYPE_INLINE_SIZE),
        ("size", CONTAINER_TYPE_SIZE),
        ("normal", CONTAINER_TYPE_NORMAL),
    ];
    find_str(TYPES, v.trim_ascii())
}

#[inline(never)]
pub(super) fn parse_container_name(v: &str) -> Option<Vec<String>> {
    const RESERVED: [&str; 5] = ["none", "and", "not", "or", "default"];
    let trimmed = v.trim_ascii();
    if crate::ascii::eq_ci(trimmed, "none") {
        return Some(Vec::new());
    }
    let names: Vec<String> = trimmed
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect();
    let valid = names.iter().all(|name| {
        (is_valid_family_ident(name) || is_escaped_ident(name))
            && !crate::ascii::eq_ci_any(name, &RESERVED)
    });
    (valid && !names.is_empty()).then_some(names)
}

const ALIGN_COMPILE_KEYWORDS: &[(&str, AlignValue)] = &[
    ("normal", AlignValue::Normal),
    ("auto", AlignValue::Auto),
    ("baseline", AlignValue::Baseline),
    ("last-baseline", AlignValue::LastBaseline),
    ("stretch", AlignValue::Stretch),
    ("start", AlignValue::Start),
    ("end", AlignValue::End),
    ("flex-start", AlignValue::FlexStart),
    ("flex-end", AlignValue::FlexEnd),
    ("self-start", AlignValue::SelfStart),
    ("self-end", AlignValue::SelfEnd),
    ("center", AlignValue::Center),
    ("left", AlignValue::Left),
    ("right", AlignValue::Right),
    ("space-between", AlignValue::SpaceBetween),
    ("space-around", AlignValue::SpaceAround),
    ("space-evenly", AlignValue::SpaceEvenly),
];
const ALIGN_CONTENT_MASK: u32 = 0x1c9fd;
const JUSTIFY_CONTENT_MASK: u32 = 0x1f9f1;
const ALIGN_ITEMS_MASK: u32 = 0xffd;
const ALIGN_SELF_MASK: u32 = 0xfff;
const JUSTIFY_ITEMS_MASK: u32 = 0x3ffd;
const JUSTIFY_SELF_MASK: u32 = 0x3fff;

pub(crate) fn parse_align_compile(prop: PropertyId, v: &str) -> Option<AlignValue> {
    use PropertyId::*;
    let mask = match prop {
        AlignContent => ALIGN_CONTENT_MASK,
        AlignItems => ALIGN_ITEMS_MASK,
        AlignSelf => ALIGN_SELF_MASK,
        JustifyContent => JUSTIFY_CONTENT_MASK,
        JustifyItems => JUSTIFY_ITEMS_MASK,
        JustifySelf => JUSTIFY_SELF_MASK,
        _ => return None,
    };
    let index = find_str_index(ALIGN_COMPILE_KEYWORDS, v.trim_ascii())?;
    if mask & (1 << index) == 0 {
        return None;
    }
    Some(ALIGN_COMPILE_KEYWORDS[index].1)
}

#[inline(never)]
pub(crate) fn parse_align_for(prop: PropertyId, v: &str) -> Option<AlignValue> {
    let trimmed = v.trim_ascii();
    match prop {
        PropertyId::AlignContent => parse_content_align(trimmed, false),
        PropertyId::JustifyContent => parse_content_align(trimmed, true),
        PropertyId::AlignItems => parse_item_placement(trimmed, false),
        PropertyId::JustifyItems => parse_justify_items(trimmed),
        PropertyId::AlignSelf => parse_self_alignment(trimmed, false),
        PropertyId::JustifySelf => parse_self_alignment(trimmed, true),
        _ => None,
    }
}

fn parse_align_baseline(trimmed: &str) -> Option<AlignValue> {
    if crate::ascii::eq_ci(trimmed, "baseline") || eq_words_ci("first baseline", trimmed) {
        return Some(AlignValue::Baseline);
    }
    if eq_words_ci("last baseline", trimmed) || crate::ascii::eq_ci(trimmed, "last-baseline") {
        return Some(AlignValue::LastBaseline);
    }
    None
}

fn parse_content_position(word: &str, inline: bool) -> Option<AlignValue> {
    const CONTENT: &[AlignValue] = &[
        AlignValue::Start,
        AlignValue::End,
        AlignValue::FlexStart,
        AlignValue::FlexEnd,
        AlignValue::Center,
    ];
    const INLINE: &[AlignValue] = &[AlignValue::Left, AlignValue::Right];
    find_ci(CONTENT, AlignValue::as_str, word).or_else(|| {
        if inline {
            find_ci(INLINE, AlignValue::as_str, word)
        } else {
            None
        }
    })
}

fn parse_self_position(word: &str, inline: bool) -> Option<AlignValue> {
    const SELF: &[AlignValue] = &[AlignValue::SelfStart, AlignValue::SelfEnd];
    parse_content_position(word, inline).or_else(|| find_ci(SELF, AlignValue::as_str, word))
}

fn parse_overflow_position(
    trimmed: &str,
    inline: bool,
    position: fn(&str, bool) -> Option<AlignValue>,
) -> Option<AlignValue> {
    let mut words = trimmed.split_ascii_whitespace();
    let first = words.next()?;
    let Some(second) = words.next() else {
        return position(first, inline);
    };
    if words.next().is_some() {
        return None;
    }
    if !crate::ascii::eq_ci_any(first, &["safe", "unsafe"]) {
        return None;
    }
    position(second, inline)
}

fn parse_content_align(trimmed: &str, inline: bool) -> Option<AlignValue> {
    const DISTRIBUTION: &[AlignValue] = &[
        AlignValue::Stretch,
        AlignValue::SpaceBetween,
        AlignValue::SpaceAround,
        AlignValue::SpaceEvenly,
    ];
    if crate::ascii::eq_ci(trimmed, "normal") {
        return Some(AlignValue::Normal);
    }
    if !inline {
        if let Some(found) = parse_align_baseline(trimmed) {
            return Some(found);
        }
    }
    find_ci(DISTRIBUTION, AlignValue::as_str, trimmed)
        .or_else(|| parse_overflow_position(trimmed, inline, parse_content_position))
}

fn legacy_side(word: &str) -> Option<AlignValue> {
    const SIDES: &[(&str, AlignValue)] = &[
        ("left", AlignValue::LegacyLeft),
        ("right", AlignValue::LegacyRight),
        ("center", AlignValue::LegacyCenter),
    ];
    find_str(SIDES, word)
}

fn parse_legacy_position(trimmed: &str) -> Option<AlignValue> {
    if crate::ascii::eq_ci(trimmed, "legacy") {
        return Some(AlignValue::Legacy);
    }
    let mut words = trimmed.split_ascii_whitespace();
    let first = words.next()?;
    let second = words.next()?;
    if words.next().is_some() {
        return None;
    }
    if crate::ascii::eq_ci(first, "legacy") {
        legacy_side(second)
    } else if crate::ascii::eq_ci(second, "legacy") {
        legacy_side(first)
    } else {
        None
    }
}

fn align_keyword(trimmed: &str) -> Option<AlignValue> {
    if let Some(found) = parse_align_baseline(trimmed) {
        return Some(found);
    }
    const KEYWORDS: &[(&str, AlignValue)] = &[
        ("normal", AlignValue::Normal),
        ("stretch", AlignValue::Stretch),
    ];
    find_str(KEYWORDS, trimmed)
}

fn parse_item_placement(trimmed: &str, inline: bool) -> Option<AlignValue> {
    if let Some(found) = align_keyword(trimmed) {
        return Some(found);
    }
    if inline {
        if let Some(found) = parse_legacy_position(trimmed) {
            return Some(found);
        }
    }
    parse_overflow_position(trimmed, inline, parse_self_position)
}

fn parse_self_alignment(trimmed: &str, inline: bool) -> Option<AlignValue> {
    if let Some(found) = align_keyword(trimmed) {
        return Some(found);
    }
    if crate::ascii::eq_ci(trimmed, "auto") {
        return Some(AlignValue::Auto);
    }
    parse_overflow_position(trimmed, inline, parse_self_position)
}

#[inline(never)]
pub(super) fn parse_justify_items(v: &str) -> Option<AlignValue> {
    let trimmed = v.trim_ascii();
    let mut words = trimmed.split_ascii_whitespace();
    let first = words.next();
    let second = words.next();
    let extra = words.next().is_some();
    if !extra {
        match (first, second) {
            (Some(w), None) if crate::ascii::eq_ci(w, "legacy") => return Some(AlignValue::Legacy),
            (Some(a), Some(b)) if crate::ascii::eq_ci(a, "legacy") => return legacy_side(b),
            (Some(a), Some(b)) if crate::ascii::eq_ci(b, "legacy") => return legacy_side(a),
            _ => {}
        }
    }
    if first.is_some_and(|w| crate::ascii::eq_ci_any(w, &["safe", "unsafe"])) {
        let rest = second?;
        if extra {
            return None;
        }
        if crate::ascii::eq_ci_any(rest, &["normal", "stretch"]) {
            return parse_justify_single(rest);
        }
        return parse_self_position(rest, true);
    }
    parse_justify_single(trimmed)
}

fn parse_justify_single(word: &str) -> Option<AlignValue> {
    align_keyword(word).or_else(|| parse_self_position(word, true))
}
pub(crate) fn parse_list_style_keyword(v: &str) -> Option<ListStyleType> {
    const TABLE: &[ListStyleType] = &[
        ListStyleType::None,
        ListStyleType::Disc,
        ListStyleType::Circle,
        ListStyleType::Square,
        ListStyleType::Decimal,
        ListStyleType::DecimalLeadingZero,
        ListStyleType::LowerRoman,
        ListStyleType::UpperRoman,
        ListStyleType::LowerAlpha,
        ListStyleType::UpperAlpha,
        ListStyleType::LowerGreek,
        ListStyleType::Armenian,
        ListStyleType::Georgian,
        ListStyleType::DisclosureOpen,
        ListStyleType::DisclosureClosed,
        ListStyleType::Other,
    ];
    find_ci(TABLE, ListStyleType::as_str, v.trim_ascii())
}

#[inline(never)]
pub(super) fn parse_list_style_type(v: &str) -> Option<ListStyleType> {
    let trimmed = v.trim_ascii();
    if let Some(found) = parse_list_style_keyword(trimmed) {
        return Some(found);
    }
    if crate::ascii::eq_ci(trimmed, "lower-latin") {
        return Some(ListStyleType::LowerAlpha);
    }
    if crate::ascii::eq_ci(trimmed, "upper-latin") {
        return Some(ListStyleType::UpperAlpha);
    }
    let bytes = trimmed.as_bytes();
    let quoted =
        bytes.len() >= 2 && matches!(bytes[0], b'"' | b'\'') && bytes[bytes.len() - 1] == bytes[0];
    if trimmed.len() > 9
        && trimmed.as_bytes()[..8].eq_ignore_ascii_case(b"symbols(")
        && trimmed.ends_with(')')
    {
        return is_valid_counter_style(trimmed).then_some(ListStyleType::Other);
    }
    let ident = !trimmed.is_empty()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && !bytes[0].is_ascii_digit()
        && parse_css_wide(trimmed).is_none();
    (quoted || ident).then_some(ListStyleType::Other)
}

const FONT_SIZE_KEYWORDS: &[(&str, f32)] = &[
    ("xx-small", 9.0),
    ("x-small", 10.0),
    ("small", 13.0),
    ("medium", 16.0),
    ("large", 18.0),
    ("x-large", 24.0),
    ("xx-large", 32.0),
    ("xxx-large", 48.0),
];

#[inline(never)]
pub(super) fn parse_font_size(
    v: &str,
    parent_px: f32,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<f32> {
    let trimmed = v.trim_ascii();
    if let Some(size) = find_str(FONT_SIZE_KEYWORDS, trimmed) {
        return Some(size);
    }
    if crate::ascii::eq_ci(trimmed, "smaller") {
        return Some(parent_px / 1.2);
    }
    if crate::ascii::eq_ci(trimmed, "larger") {
        return Some(parent_px * 1.2);
    }
    let local = EvalContext {
        font_size: parent_px,
        ..*ctx
    };
    let is_math = trimmed.contains('(');
    let value = match parse_length_or_pct(trimmed, &local, limits)? {
        ResolvedLengthPct::Px(px) => px,
        ResolvedLengthPct::Pct(pct) => parent_px * (pct / 100.0),
        ResolvedLengthPct::Calc { px, pct } => px + parent_px * pct / 100.0,
    };
    if !value.is_finite() || (value < 0.0 && !is_math) {
        return None;
    }
    Some(value.max(0.0))
}

fn parse_plain_number(text: &str) -> Option<f32> {
    let first = text.as_bytes().first()?;
    if !first.is_ascii_digit() && !matches!(first, b'.' | b'+' | b'-') {
        return None;
    }
    let num = crate::values::calc::parse_css_number(text)? as f32;
    num.is_finite().then_some(num)
}

pub(crate) fn font_weight_keyword(v: &str) -> Option<f32> {
    const KEYWORDS: &[(&str, f32)] = &[("normal", 400.0), ("bold", 700.0)];
    find_str(KEYWORDS, v.trim_ascii())
}

#[inline(never)]
pub(super) fn parse_font_weight_ctx(
    v: &str,
    parent_weight: f32,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<f32> {
    let trimmed = v.trim_ascii();
    if let Some(weight) = font_weight_keyword(trimmed) {
        return Some(weight);
    }
    if crate::ascii::eq_ci(trimmed, "bolder") {
        return Some(bolder_weight(parent_weight));
    }
    if crate::ascii::eq_ci(trimmed, "lighter") {
        return Some(lighter_weight(parent_weight));
    }
    if let Some(weight) = parse_plain_number(trimmed) {
        return (1.0..=1000.0).contains(&weight).then_some(weight);
    }
    if !trimmed.contains('(') {
        return None;
    }
    let weight = eval_number(trimmed, ctx, limits)? as f32;
    weight.is_finite().then_some(weight.clamp(1.0, 1000.0))
}

fn bolder_weight(parent: f32) -> f32 {
    if parent < 350.0 {
        400.0
    } else if parent < 550.0 {
        700.0
    } else {
        900.0
    }
}

fn lighter_weight(parent: f32) -> f32 {
    if parent < 550.0 {
        100.0
    } else if parent < 750.0 {
        400.0
    } else {
        700.0
    }
}

pub(crate) fn generic_family(name: &str) -> Option<GenericFamily> {
    const GENERICS: [GenericFamily; 6] = [
        GenericFamily::Serif,
        GenericFamily::SansSerif,
        GenericFamily::Monospace,
        GenericFamily::Cursive,
        GenericFamily::Fantasy,
        GenericFamily::SystemUi,
    ];
    find_ci(&GENERICS, GenericFamily::as_str, name)
}

fn trim_ascii_quotes(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && matches!(bytes[start], b'"' | b'\'') {
        start += 1;
    }
    while end > start && matches!(bytes[end - 1], b'"' | b'\'') {
        end -= 1;
    }
    text.get(start..end).unwrap_or("")
}

fn is_valid_family_ident(tok: &str) -> bool {
    let b = tok.as_bytes();
    if b.is_empty() || b[0].is_ascii_digit() {
        return false;
    }
    if b.len() >= 2 && b[0] == b'-' && b[1].is_ascii_digit() {
        return false;
    }
    if b[0] == b'-' && b.len() == 1 {
        return false;
    }
    b.iter()
        .all(|&c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_' || c >= 0x80)
}

fn is_escaped_ident(tok: &str) -> bool {
    let b = tok.as_bytes();
    if b.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            if i + 1 >= b.len() || b[i + 1] == b'\n' {
                return false;
            }
            i += 2;
        } else if b[i].is_ascii_alphanumeric() || b[i] == b'-' || b[i] == b'_' || b[i] >= 0x80 {
            i += 1;
        } else {
            return false;
        }
    }
    true
}

fn is_forbidden_family_keyword(tok: &str) -> bool {
    is_css_wide_word(tok)
        || crate::ascii::eq_ci(tok, "revert-rule")
        || crate::ascii::eq_ci(tok, "default")
}

fn push_family(families: &mut Vec<String>, name: String) {
    if families.capacity() == 0 {
        families.reserve_exact(1);
    }
    families.push(name);
}

#[inline(never)]
pub(super) fn parse_font_family(v: &str) -> Option<(Vec<String>, GenericFamily)> {
    let trimmed = v.trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(generic) = generic_family(trimmed) {
        return Some((Vec::new(), generic));
    }
    let parts = split_css_quoted(trimmed, b',')?;
    if parts.is_empty() {
        return None;
    }
    let mut families = Vec::new();
    let mut generic: Option<GenericFamily> = None;
    for raw_part in parts {
        let part = raw_part.trim_ascii();
        if part.is_empty() {
            return None;
        }
        if is_quoted_css_string(part) {
            let inner = trim_ascii_quotes(part);
            push_family(&mut families, inner.to_owned());
            continue;
        }
        let words: Vec<&str> = part.split_ascii_whitespace().collect();
        if words
            .iter()
            .any(|w| !is_valid_family_ident(w) || is_forbidden_family_keyword(w))
        {
            return None;
        }
        if words.len() == 1 {
            let w = words[0];
            if let Some(family) = generic_family(w) {
                generic = generic.or(Some(family));
                continue;
            }
            push_family(&mut families, w.to_owned());
            continue;
        }
        if words.iter().all(|w| generic_family(w).is_some()) {
            return None;
        }
        push_family(&mut families, words.join(" "));
    }
    Some((families, generic.unwrap_or(GenericFamily::Serif)))
}

#[inline(never)]
pub(super) fn parse_line_height(
    v: &str,
    font_size: f32,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<LineHeightValue> {
    let trimmed = v.trim_ascii();
    if crate::ascii::eq_ci(trimmed, "normal") {
        return Some(LineHeightValue::Normal);
    }
    if let Some(num) = parse_plain_number(trimmed) {
        return (num.is_finite() && num >= 0.0).then_some(LineHeightValue::Number(num));
    }
    let local = EvalContext { font_size, ..*ctx };
    if let Some(num) = math_number(trimmed, &local, limits) {
        return Some(LineHeightValue::Number(num.max(0.0)));
    }
    let is_math = trimmed.contains('(');
    let resolved = parse_length_or_pct(trimmed, &local, limits)?;
    let px = match resolved {
        ResolvedLengthPct::Px(px) => px,
        ResolvedLengthPct::Pct(pct) => font_size * pct / 100.0,
        ResolvedLengthPct::Calc { px, pct } => px + font_size * pct / 100.0,
    };
    if px < 0.0 {
        return is_math.then_some(LineHeightValue::Px(0.0));
    }
    Some(LineHeightValue::Px(px))
}

/// Evaluate a math function to a unitless number, e.g. `calc(1.25/.875)`.
fn math_number(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    if !v.contains('(') {
        return None;
    }
    let num = eval_number(v, ctx, limits)? as f32;
    num.is_finite().then_some(num)
}

pub(crate) fn allows_negative_length(prop: PropertyId) -> bool {
    matches!(
        prop,
        PropertyId::MarginTop
            | PropertyId::MarginRight
            | PropertyId::MarginBottom
            | PropertyId::MarginLeft
            | PropertyId::Top
            | PropertyId::Right
            | PropertyId::Bottom
            | PropertyId::Left
            | PropertyId::TextIndent
            | PropertyId::LetterSpacing
            | PropertyId::WordSpacing
            | PropertyId::OutlineOffset
            | PropertyId::VerticalAlign
    )
}

pub(crate) fn allows_none_length_auto(prop: PropertyId) -> bool {
    use PropertyId::*;
    const PROPS: [PropertyId; 4] = [MaxWidth, MaxHeight, MaxInlineSize, MaxBlockSize];
    PROPS.contains(&prop)
}

fn anchor_functions(prop: PropertyId) -> AnchorFunctions {
    use PropertyId::*;
    let inset = matches!(
        prop,
        Top | Right
            | Bottom
            | Left
            | InsetBlockStart
            | InsetBlockEnd
            | InsetInlineStart
            | InsetInlineEnd
    );
    let sizing_or_margin = matches!(
        prop,
        Width
            | Height
            | MinWidth
            | MaxWidth
            | MinHeight
            | MaxHeight
            | InlineSize
            | BlockSize
            | MinInlineSize
            | MaxInlineSize
            | MinBlockSize
            | MaxBlockSize
            | MarginTop
            | MarginRight
            | MarginBottom
            | MarginLeft
            | MarginBlockStart
            | MarginBlockEnd
            | MarginInlineStart
            | MarginInlineEnd
    );
    AnchorFunctions {
        anchor: inset,
        anchor_size: inset || sizing_or_margin,
    }
}

fn clamp_length_value(v: f32, negative_ok: bool, is_math: bool) -> Option<f32> {
    if !v.is_finite() {
        return None;
    }
    if v < 0.0 && !negative_ok {
        return is_math.then_some(0.0);
    }
    Some(v)
}

#[inline(never)]
pub(super) fn parse_length_pct(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
    prop: PropertyId,
) -> Option<LengthPct> {
    let trimmed = v.trim_ascii();
    let is_math = trimmed.contains('(');
    let negative_ok = allows_negative_length(prop);
    let anchors = anchor_functions(prop);
    Some(
        match parse_length_or_pct_tree_with(trimmed, ctx, limits, anchors)? {
            CalcLength::Px(px) => LengthPct::Px(clamp_length_value(px, negative_ok, is_math)?),
            CalcLength::Pct(pct) => LengthPct::Pct(clamp_length_value(pct, negative_ok, is_math)?),
            CalcLength::Calc { px, pct } => {
                if !px.is_finite() || !pct.is_finite() {
                    return None;
                }
                LengthPct::Calc { px, pct }
            }
            CalcLength::Expr(node) => LengthPct::Expr(pool.intern_calc_expr(node)),
        },
    )
}

fn is_sizing_prop(prop: PropertyId) -> bool {
    use PropertyId::*;
    const PROPS: [PropertyId; 13] = [
        Width,
        Height,
        MinWidth,
        MinHeight,
        MaxWidth,
        MaxHeight,
        InlineSize,
        BlockSize,
        MinInlineSize,
        MinBlockSize,
        MaxInlineSize,
        MaxBlockSize,
        FlexBasis,
    ];
    PROPS.contains(&prop)
}

fn strip_ci_func<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let rest = s.strip_suffix(')')?;
    let (head, body) = rest.split_once('(')?;
    crate::ascii::eq_ci(head, name).then_some(body.trim_ascii())
}

#[inline(never)]
pub(super) fn parse_text_indent(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<(LengthPct, u8)> {
    let toks = split_css_quoted(v.trim_ascii(), b' ')?;
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    const FLAGS: &[(&str, u8)] = &[("hanging", 1), ("each-line", 2)];
    let (mut lp, mut flags) = (None, 0u8);
    for tok in toks {
        if let Some(bit) = find_str(FLAGS, tok) {
            if flags & bit != 0 {
                return None;
            }
            flags |= bit;
        } else if lp.is_none() {
            lp = Some(parse_length_pct(
                tok,
                ctx,
                limits,
                pool,
                PropertyId::TextIndent,
            )?);
        } else {
            return None;
        }
    }
    Some((lp?, flags))
}

#[inline(never)]
pub(super) fn parse_length_pct_auto(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
    prop: PropertyId,
) -> Option<LengthPctAuto> {
    let trimmed = v.trim_ascii();
    let sizing = is_sizing_prop(prop);
    let mut keyword = None;
    if crate::ascii::eq_ci(trimmed, "auto")
        || (crate::ascii::eq_ci(trimmed, "none") && allows_none_length_auto(prop))
    {
        keyword = Some(LengthPctAuto::Auto);
    } else if sizing {
        const SIZING: &[(&str, LengthPctAuto)] = &[
            ("min-content", LengthPctAuto::MinContent),
            ("max-content", LengthPctAuto::MaxContent),
            ("fit-content", LengthPctAuto::FitContent),
            ("stretch", LengthPctAuto::Stretch),
        ];
        keyword = find_str(SIZING, trimmed);
    }
    if keyword.is_none() && prop == PropertyId::FlexBasis && crate::ascii::eq_ci(trimmed, "content")
    {
        keyword = Some(LengthPctAuto::Content);
    }
    if let Some(value) = keyword {
        return Some(value);
    }
    if sizing {
        if let Some(inner) = strip_ci_func(trimmed, "fit-content") {
            let lp = parse_length_pct(inner, ctx, limits, pool, prop)?;
            return Some(LengthPctAuto::FitContentLimit(lp));
        }
    }
    let value = parse_length_pct(trimmed, ctx, limits, pool, prop)?;
    Some(match value {
        LengthPct::Px(px) => LengthPctAuto::Px(px),
        LengthPct::Pct(pct) => LengthPctAuto::Pct(pct),
        LengthPct::Calc { px, pct } => LengthPctAuto::Calc { px, pct },
        LengthPct::Expr(id) => LengthPctAuto::Expr(id),
    })
}

pub(super) fn parse_px(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    match parse_length_or_pct(v, ctx, limits)? {
        ResolvedLengthPct::Px(px) if px.is_finite() => Some(px),
        _ => None,
    }
}

pub(super) fn parse_px_non_neg(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let px = parse_px(v, ctx, limits)?;
    if px >= 0.0 {
        Some(px)
    } else if v.trim_ascii().contains('(') {
        Some(0.0)
    } else {
        None
    }
}

pub(super) fn parse_number(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let num = eval_number(v, ctx, limits)?;
    let narrowed = num as f32;
    narrowed.is_finite().then_some(narrowed)
}

#[inline(never)]
pub(super) fn parse_integer(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<i32> {
    let trimmed = v.trim_ascii();
    if let Ok(value) = trimmed.parse::<i32>() {
        return Some(value);
    }
    if !trimmed.contains('(') {
        return None;
    }
    let num = eval_number(trimmed, ctx, limits)?;
    let clamped = num.clamp(f64::from(f32::MIN), f64::from(f32::MAX));
    let rounded = (clamped + 0.5).floor();
    Some(rounded.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32)
}

pub(crate) fn border_width_keyword(v: &str) -> Option<f32> {
    const KEYWORDS: &[(&str, f32)] = &[("thin", 1.0), ("medium", 3.0), ("thick", 5.0)];
    find_str(KEYWORDS, v.trim_ascii())
}

#[inline(never)]
pub(super) fn parse_border_width(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let trimmed = v.trim_ascii();
    if let Some(width) = border_width_keyword(trimmed) {
        return Some(width);
    }
    parse_px_non_neg(trimmed, ctx, limits)
}

fn split_ratio_slash(rest: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    for (idx, byte) in rest.bytes().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.checked_sub(1)?,
            b'/' if depth == 0 => return Some((rest.get(..idx)?, rest.get(idx + 1..)?)),
            _ => {}
        }
    }
    None
}

fn nonneg_math_number(text: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let is_math = text.contains('(');
    let num = eval_number(text, ctx, limits)? as f32;
    if !num.is_finite() || (!is_math && num < 0.0) {
        return None;
    }
    Some(num.max(0.0))
}

fn strip_trailing_auto(input: &str) -> Option<(&str, bool)> {
    let trimmed = input.trim_ascii();
    let len = trimmed.len();
    if len < 4 || !trimmed.is_char_boundary(len - 4) {
        return None;
    }
    if !crate::ascii::eq_ci(&trimmed[len - 4..], "auto") {
        return None;
    }
    let before = &trimmed[..len - 4];
    if !before
        .chars()
        .last()
        .is_some_and(|ch| ch.is_ascii_whitespace())
    {
        return None;
    }
    let head = before.trim_ascii();
    (!head.is_empty()).then_some((head, true))
}

#[inline(never)]
pub(super) fn parse_aspect_ratio(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<AspectRatio> {
    let trimmed = v.trim_ascii();
    let mut auto = false;
    let mut rest = trimmed;
    if let Some(after) = strip_prefix_ci(rest, "auto") {
        if after.is_empty() {
            return Some(AspectRatio::auto());
        }
        if after
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_whitespace)
        {
            auto = true;
            rest = after.trim_ascii();
        }
    }
    if let Some((head, _)) = strip_trailing_auto(rest) {
        auto = true;
        rest = head;
    }
    if rest.is_empty() {
        return Some(AspectRatio { auto, ratio: None });
    }
    let (left_text, right_text) = match split_ratio_slash(rest) {
        Some((left, right)) => (left.trim_ascii(), right.trim_ascii()),
        None => (rest, "1"),
    };
    let left = nonneg_math_number(left_text, ctx, limits)?;
    let right = nonneg_math_number(right_text, ctx, limits)?;
    Some(AspectRatio {
        auto,
        ratio: Some((left, right)),
    })
}

#[inline(never)]
pub(super) fn parse_tab_size(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<TabSize> {
    let trimmed = v.trim_ascii();
    let is_math = trimmed.contains('(');
    if let Some(num) = eval_number(trimmed, ctx, limits) {
        let num = num as f32;
        if !num.is_finite() || (!is_math && num < 0.0) {
            return None;
        }
        return Some(TabSize::Number(num.max(0.0)));
    }
    let px = parse_px_non_neg(trimmed, ctx, limits)?;
    Some(TabSize::Length(px.max(0.0)))
}

#[inline(never)]
pub(super) fn parse_gap(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
    prop: PropertyId,
) -> Option<GapValue> {
    if crate::ascii::eq_ci(v.trim_ascii(), "normal") {
        return Some(GapValue::Normal);
    }
    Some(GapValue::Length(parse_length_pct(
        v, ctx, limits, pool, prop,
    )?))
}

fn split_top_level_ws<'a>(input: &'a str, out: &mut [&'a str; 2]) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depth = 0usize;
    let mut count = 0usize;
    let mut start: Option<usize> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let rest = input.get(i + 2..)?;
            i = rest.find("*/").map_or(bytes.len(), |end| i + 2 + end + 2);
            continue;
        }
        let c = bytes[i];
        match c {
            b'(' => depth += 1,
            b')' => depth = depth.checked_sub(1)?,
            _ => {}
        }
        if depth == 0 && c.is_ascii_whitespace() {
            if let Some(s) = start.take() {
                *out.get_mut(count)? = input.get(s..i)?;
                count += 1;
            }
        } else {
            start.get_or_insert(i);
        }
        i += 1;
    }
    if let Some(s) = start {
        *out.get_mut(count)? = input.get(s..)?;
        count += 1;
    }
    (depth == 0 && count > 0).then_some(count)
}

#[inline(never)]
pub(super) fn parse_corner_radius(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
    prop: PropertyId,
) -> Option<CornerRadius> {
    let mut parts = [""; 2];
    let count = split_top_level_ws(v, &mut parts)?;
    let x = parse_length_pct(parts[0], ctx, limits, pool, prop)?;
    let y = if count == 2 {
        parse_length_pct(parts[1], ctx, limits, pool, prop)?
    } else {
        x
    };
    Some(CornerRadius { x, y })
}

const TEXT_DECORATION_BITS: &[(&str, u8)] = &[
    ("underline", 1),
    ("overline", 2),
    ("line-through", 4),
    ("blink", 8),
    ("spelling-error", 16),
    ("grammar-error", 32),
];

#[inline(never)]
pub(super) fn parse_text_decoration_line(v: &str) -> Option<u8> {
    let trimmed = v.trim_ascii();
    if crate::ascii::eq_ci(trimmed, "none") {
        return Some(0);
    }
    let mut flags = 0u8;
    for token in trimmed.split_ascii_whitespace() {
        let bit = find_str(TEXT_DECORATION_BITS, token)?;
        if flags & bit != 0 {
            return None;
        }
        flags |= bit;
    }
    (flags != 0).then_some(flags)
}

#[inline(never)]
pub(crate) fn resolve_color_value(
    v: &str,
    dark_mode: bool,
    fallback_current: Rgba8,
) -> Option<Option<Rgba8>> {
    match parse_color(v, dark_mode)? {
        ColorValue::Rgba(rgba) => Some(Some(Rgba8(rgba))),
        ColorValue::CurrentColor => Some(None),
        ColorValue::SystemColor(name) => {
            Some(Some(system_color(name, dark_mode, fallback_current)))
        }
    }
}

#[inline(never)]
pub(crate) fn resolve_full_color(
    v: &str,
    dark_mode: bool,
    current: Color,
    fallback: Rgba8,
    eval: &EvalContext,
    limits: &StyleLimits,
) -> Option<(Rgba8, Option<Color>)> {
    let spec = parse_specified_color(v, dark_mode, eval, limits)?;
    let system = |name: &str| Color::from_rgba8(system_color(name, dark_mode, fallback).0);
    let resolved = spec.resolve(current, &system, eval, limits);
    let rgba = Rgba8(resolved.to_rgba8());
    let full = (!resolved.serializes_as_legacy()).then_some(resolved);
    Some((rgba, full))
}

#[inline(never)]
pub(crate) fn parse_ext_color(
    v: &str,
    dark_mode: bool,
    eval: &EvalContext,
    limits: &StyleLimits,
) -> Option<Option<Color>> {
    match parse_specified_color(v, dark_mode, eval, limits)? {
        SpecifiedColor::CurrentColor => Some(None),
        spec => {
            let system =
                |name: &str| Color::from_rgba8(system_color(name, dark_mode, Rgba8::BLACK).0);
            Some(Some(spec.resolve(Color::BLACK, &system, eval, limits)))
        }
    }
}

const SYSTEM_COLORS: &[(&str, [u8; 4], [u8; 4])] = &[
    ("canvas", [255, 255, 255, 255], [30, 30, 30, 255]),
    ("canvastext", [0, 0, 0, 255], [232, 232, 232, 255]),
    ("linktext", [0, 0, 238, 255], [158, 158, 255, 255]),
    ("visitedtext", [85, 26, 139, 255], [208, 173, 240, 255]),
    ("activetext", [255, 0, 0, 255], [255, 0, 0, 255]),
    ("buttonface", [220, 220, 220, 255], [107, 107, 107, 255]),
    ("buttontext", [0, 0, 0, 255], [245, 245, 245, 255]),
    ("field", [255, 255, 255, 255], [45, 45, 45, 255]),
    ("fieldtext", [0, 0, 0, 255], [240, 240, 240, 255]),
    ("graytext", [109, 109, 109, 255], [155, 155, 155, 255]),
    ("highlight", [0, 120, 215, 255], [38, 79, 120, 255]),
    ("highlighttext", [255, 255, 255, 255], [255, 255, 255, 255]),
    ("mark", [255, 255, 0, 255], [102, 92, 0, 255]),
    ("marktext", [0, 0, 0, 255], [255, 255, 255, 255]),
];

fn system_color(name: &str, dark_mode: bool, fallback: Rgba8) -> Rgba8 {
    SYSTEM_COLORS
        .iter()
        .find(|(key, _, _)| *key == name)
        .map_or(fallback, |&(_, light, dark)| {
            Rgba8(if dark_mode { dark } else { light })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> EvalContext {
        EvalContext::default()
    }

    fn limits() -> StyleLimits {
        StyleLimits::default()
    }

    #[test]
    fn font_weight_math_and_plain_range() {
        // WPT css-fonts/parsing/font-weight-computed.html and -invalid.html.
        let c = ctx();
        let l = limits();
        assert_eq!(
            parse_font_weight_ctx("calc(sign(1rem - 1px) * 10)", 400.0, &c, &l),
            Some(10.0)
        );
        assert_eq!(
            parse_font_weight_ctx("calc(-100)", 400.0, &c, &l),
            Some(1.0)
        );
        assert_eq!(
            parse_font_weight_ctx("calc(600 + 700)", 400.0, &c, &l),
            Some(1000.0)
        );
        assert_eq!(parse_font_weight_ctx("0", 400.0, &c, &l), None);
        assert_eq!(parse_font_weight_ctx("1623", 400.0, &c, &l), None);
    }

    #[test]
    fn line_height_math_clamps_negative_results() {
        // WPT css-inline/parsing/line-height-computed.html.
        let c = EvalContext {
            container_width: 100.0,
            ..ctx()
        };
        let l = limits();
        assert_eq!(
            parse_line_height("calc(10px - 0.5em)", 40.0, &c, &l),
            Some(LineHeightValue::Px(0.0))
        );
        assert_eq!(
            parse_line_height("calc(10 + (sign(2cqw - 10px) * 5))", 40.0, &c, &l),
            Some(LineHeightValue::Number(5.0))
        );
        assert_eq!(
            parse_line_height("calc(10% + (sign(2cqw - 10px) * 5%))", 40.0, &c, &l),
            Some(LineHeightValue::Px(2.0))
        );
    }

    #[test]
    fn integer_math_rounds_like_stylo() {
        // WPT css-multicol/parsing/column-count-computed.html and clamp-integer-computed.html.
        let c = ctx();
        let l = limits();
        assert_eq!(parse_integer("calc(1 + 234)", &c, &l), Some(235));
        assert_eq!(parse_integer("clamp(none, 30, 33)", &c, &l), Some(30));
        assert_eq!(parse_integer("calc(1.5)", &c, &l), Some(2));
        assert_eq!(parse_integer("calc(-1.5)", &c, &l), Some(-1));
        assert_eq!(parse_integer("1.", &c, &l), None);
    }

    #[test]
    fn aspect_ratio_math_and_length_clamp() {
        let c = ctx();
        let l = limits();
        // WPT css-sizing/aspect-ratio/sign-function-aspect-ratio.html expects 1 / 1.
        assert_eq!(
            parse_aspect_ratio("sign(1rem - 1px) / sign(1rem - 1px)", &c, &l),
            Some(AspectRatio {
                auto: false,
                ratio: Some((1.0, 1.0))
            })
        );
        assert_eq!(
            parse_aspect_ratio("0 auto", &c, &l),
            Some(AspectRatio {
                auto: true,
                ratio: Some((0.0, 1.0))
            })
        );
        let mut pool = StylePool::new();
        assert_eq!(
            parse_length_pct("calc(10% - 20%)", &c, &l, &mut pool, PropertyId::Width),
            Some(LengthPct::Pct(0.0))
        );
        assert_eq!(
            parse_length_pct("calc(NaN * 1px)", &c, &l, &mut pool, PropertyId::Width),
            Some(LengthPct::Px(0.0))
        );
    }

    #[test]
    fn font_style_tab_gap_radius_and_align_types() {
        let c = EvalContext {
            font_size: 40.0,
            container_width: 100.0,
            ..ctx()
        };
        let l = limits();
        // WPT css-fonts/parsing/font-style-computed.html expects oblique 9deg and normal.
        let fs = parse_font_style_ctx("oblique 10grad", &c, &l).unwrap();
        assert_eq!((fs.as_str(), fs.degrees()), ("oblique", 9.0));
        assert_eq!(
            parse_font_style_ctx("oblique calc(10deg - 10deg)", &c, &l),
            Some(FontStyle::Normal)
        );
        assert_eq!(parse_font_style_ctx("oblique 100deg", &c, &l), None);
        // WPT css-text/parsing/tab-size-computed.html expects 30px and 5.
        assert_eq!(
            parse_tab_size("calc(10px + 0.5em)", &c, &l),
            Some(TabSize::Length(30.0))
        );
        assert_eq!(
            parse_tab_size("calc(10 + (sign(2cqw - 10px) * 5))", &c, &l),
            Some(TabSize::Number(5.0))
        );
        // WPT css-align/parsing/gap-valid.html expects normal.
        let mut pool = StylePool::new();
        assert_eq!(
            parse_gap("normal", &c, &l, &mut pool, PropertyId::RowGap),
            Some(GapValue::Normal)
        );
        assert_eq!(
            parse_corner_radius(
                "40px 0px",
                &c,
                &l,
                &mut pool,
                PropertyId::BorderTopLeftRadius
            ),
            Some(CornerRadius {
                x: LengthPct::Px(40.0),
                y: LengthPct::Px(0.0)
            })
        );
        assert_eq!(
            parse_justify_items("legacy left"),
            Some(AlignValue::LegacyLeft)
        );
        assert_eq!(parse_justify_items("auto"), None);
        assert_eq!(parse_flex_wrap("wrap balance"), Some(FlexWrap::Balance));
        assert_eq!(
            parse_flex_wrap("balance wrap-reverse"),
            Some(FlexWrap::WrapReverseBalance)
        );
        assert_eq!(parse_outline_style("auto"), Some(OutlineStyle::Auto));
    }

    #[test]
    fn anchor_functions_gate_by_property() {
        let c = ctx();
        let l = limits();
        let mut pool = StylePool::new();
        // WPT css-anchor-position/anchor-parse-invalid.html: inset only.
        assert!(
            parse_length_pct("anchor(--foo top)", &c, &l, &mut pool, PropertyId::Top).is_some()
        );
        assert!(parse_length_pct(
            "anchor(--foo top)",
            &c,
            &l,
            &mut pool,
            PropertyId::MarginTop
        )
        .is_none());
        assert!(
            parse_length_pct("anchor(--foo top)", &c, &l, &mut pool, PropertyId::Width).is_none()
        );
        assert!(
            parse_length_pct("anchor(--foo top)", &c, &l, &mut pool, PropertyId::FontSize)
                .is_none()
        );
        // WPT css-anchor-position/anchor-size-parse-invalid.html: not font-size.
        assert!(parse_length_pct(
            "anchor-size(--foo width)",
            &c,
            &l,
            &mut pool,
            PropertyId::FontSize
        )
        .is_none());
        assert!(parse_length_pct(
            "anchor-size(--foo width)",
            &c,
            &l,
            &mut pool,
            PropertyId::PaddingLeft
        )
        .is_none());
        assert!(parse_length_pct(
            "anchor-size(--foo width)",
            &c,
            &l,
            &mut pool,
            PropertyId::Width
        )
        .is_some());
        assert!(parse_length_pct(
            "anchor-size(--foo width)",
            &c,
            &l,
            &mut pool,
            PropertyId::MarginLeft
        )
        .is_some());
        assert!(parse_length_pct(
            "anchor-size(--foo width)",
            &c,
            &l,
            &mut pool,
            PropertyId::Left
        )
        .is_some());
        assert!(parse_length_pct(
            "calc(anchor-size(--foo width) + 10%)",
            &c,
            &l,
            &mut pool,
            PropertyId::Width
        )
        .is_some());
        assert!(parse_length_pct(
            "calc(anchor(--foo left) + 10px)",
            &c,
            &l,
            &mut pool,
            PropertyId::Left
        )
        .is_some());
        assert!(parse_length_pct(
            "calc(anchor(--foo left) + 10px)",
            &c,
            &l,
            &mut pool,
            PropertyId::Width
        )
        .is_none());
    }

    #[test]
    fn content_counter_prefix_handles_multibyte_tokens() {
        let c = ctx();
        let l = limits();
        assert!(!is_valid_content("你好世界", &c, &l));
        assert!(!is_valid_content("🦀🦀🦀", &c, &l));
        assert!(is_valid_content("counter(x)", &c, &l));
        assert!(is_valid_content("counters(x, '.')", &c, &l));
        assert!(!is_valid_content("counter(x", &c, &l));
    }
}
