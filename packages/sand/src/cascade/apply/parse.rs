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
        .find(|value| as_str(*value).eq_ignore_ascii_case(trimmed))
}

fn eq_words_ci(left: &str, right: &str) -> bool {
    let mut left_words = left.split_ascii_whitespace();
    let mut right_words = right.split_ascii_whitespace();
    loop {
        match (left_words.next(), right_words.next()) {
            (Some(l), Some(r)) if l.eq_ignore_ascii_case(r) => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

macro_rules! enum_parser {
    ($name:ident, $ty:ty, [$($variant:ident),* $(,)?]) => {
        pub(super) fn $name(v: &str) -> Option<$ty> {
            let table: &[$ty] = &[$(<$ty>::$variant),*];
            find_ci(table, <$ty>::as_str, v.trim_ascii())
        }
    };
}

enum_parser!(
    parse_display_keyword,
    DisplayMode,
    [
        None,
        Contents,
        Block,
        Inline,
        InlineBlock,
        Flex,
        InlineFlex,
        Grid,
        InlineGrid,
        Table,
        InlineTable,
        TableRowGroup,
        TableHeaderGroup,
        TableFooterGroup,
        TableRow,
        TableCell,
        TableColumn,
        TableColumnGroup,
        TableCaption,
        ListItem,
        FlowRoot,
        Ruby,
        BlockRuby,
        RubyBase,
        RubyBaseContainer,
        RubyText,
        RubyTextContainer,
    ]
);
fn parse_display_single(trimmed: &str) -> Option<(DisplayMode, bool)> {
    let alias = if trimmed.eq_ignore_ascii_case("math") {
        Some((DisplayMode::InlineBlock, false))
    } else if trimmed.eq_ignore_ascii_case("flow") {
        Some((DisplayMode::Block, false))
    } else if trimmed.eq_ignore_ascii_case("-webkit-box") {
        Some((DisplayMode::Flex, true))
    } else if trimmed.eq_ignore_ascii_case("-webkit-flex") {
        Some((DisplayMode::Flex, false))
    } else if trimmed.eq_ignore_ascii_case("-webkit-inline-box") {
        Some((DisplayMode::InlineFlex, true))
    } else if trimmed.eq_ignore_ascii_case("-webkit-inline-flex") {
        Some((DisplayMode::InlineFlex, false))
    } else {
        None
    };
    alias.or_else(|| parse_display_keyword(trimmed).map(|mode| (mode, false)))
}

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

    let (mut out, mut inside, mut list_item, mut count) = (None, None, false, 0u8);
    for word in trimmed.split_ascii_whitespace() {
        count += 1;
        if count > 3 {
            return None;
        }
        if word.eq_ignore_ascii_case("block") {
            if out.replace(Out::Block).is_some() {
                return None;
            }
        } else if word.eq_ignore_ascii_case("inline") {
            if out.replace(Out::Inline).is_some() {
                return None;
            }
        } else if word.eq_ignore_ascii_case("list-item") {
            if list_item {
                return None;
            }
            list_item = true;
        } else {
            let kind = if word.eq_ignore_ascii_case("flow") {
                In::Flow
            } else if word.eq_ignore_ascii_case("flow-root") {
                In::FlowRoot
            } else if word.eq_ignore_ascii_case("table") {
                In::Table
            } else if word.eq_ignore_ascii_case("flex") {
                In::Flex
            } else if word.eq_ignore_ascii_case("grid") {
                In::Grid
            } else if word.eq_ignore_ascii_case("ruby") {
                In::Ruby
            } else if word.eq_ignore_ascii_case("math") {
                In::Math
            } else {
                return None;
            };
            if inside.replace(kind).is_some() {
                return None;
            }
        }
    }
    let o = out.unwrap_or(Out::Block);
    let i = inside.unwrap_or(In::Flow);
    if list_item {
        return match (o, i) {
            (Out::Block, In::Flow) => Some(DisplayMode::ListItem),
            (Out::Block, In::FlowRoot) => Some(DisplayMode::FlowRootListItem),
            (Out::Inline, In::Flow) => Some(DisplayMode::InlineListItem),
            (Out::Inline, In::FlowRoot) => Some(DisplayMode::InlineFlowRootListItem),
            _ => None,
        };
    }
    Some(match (o, i) {
        (Out::Block, In::Flow | In::Math) => DisplayMode::Block,
        (Out::Block, In::FlowRoot) => DisplayMode::FlowRoot,
        (Out::Block, In::Flex) => DisplayMode::Flex,
        (Out::Block, In::Grid) => DisplayMode::Grid,
        (Out::Block, In::Table) => DisplayMode::Table,
        (Out::Block, In::Ruby) => DisplayMode::BlockRuby,
        (Out::Inline, In::Flow) => DisplayMode::Inline,
        (Out::Inline, In::FlowRoot | In::Math) => DisplayMode::InlineBlock,
        (Out::Inline, In::Flex) => DisplayMode::InlineFlex,
        (Out::Inline, In::Grid) => DisplayMode::InlineGrid,
        (Out::Inline, In::Table) => DisplayMode::InlineTable,
        (Out::Inline, In::Ruby) => DisplayMode::Ruby,
    })
}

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

fn is_valid_counter_ident(s: &str) -> bool {
    let t = s.trim_ascii();
    !t.is_empty()
        && !t.eq_ignore_ascii_case("none")
        && !t.eq_ignore_ascii_case("initial")
        && !t.eq_ignore_ascii_case("inherit")
        && !t.eq_ignore_ascii_case("unset")
        && !t.eq_ignore_ascii_case("revert")
        && !t.eq_ignore_ascii_case("revert-layer")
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
    if let Some(&first) = iter.peek() {
        if !is_quoted_css_string(first) {
            let kind_ok = first.eq_ignore_ascii_case("cyclic")
                || first.eq_ignore_ascii_case("numeric")
                || first.eq_ignore_ascii_case("alphabetic")
                || first.eq_ignore_ascii_case("symbolic")
                || first.eq_ignore_ascii_case("fixed");
            if !kind_ok {
                return false;
            }
            need_two =
                first.eq_ignore_ascii_case("numeric") || first.eq_ignore_ascii_case("alphabetic");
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
    if multi {
        if !(2..=3).contains(&parts.len()) {
            return false;
        }
        is_valid_counter_ident(parts[0])
            && is_quoted_css_string(parts[1].trim_ascii())
            && parts.get(2).is_none_or(|st| is_valid_counter_style(st))
    } else {
        if !(1..=2).contains(&parts.len()) {
            return false;
        }
        is_valid_counter_ident(parts[0]) && parts.get(1).is_none_or(|st| is_valid_counter_style(st))
    }
}

pub(super) fn is_valid_content(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> bool {
    let trimmed = v.trim_ascii();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.eq_ignore_ascii_case("normal") || trimmed.eq_ignore_ascii_case("none") {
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
            || tok.eq_ignore_ascii_case("open-quote")
            || tok.eq_ignore_ascii_case("close-quote")
            || tok.eq_ignore_ascii_case("no-open-quote")
            || tok.eq_ignore_ascii_case("no-close-quote")
            || (tok.len() > 8
                && tok[..8].eq_ignore_ascii_case("counter(")
                && is_valid_counter_fn(tok, false, limits))
            || (tok.len() > 9
                && tok[..9].eq_ignore_ascii_case("counters(")
                && is_valid_counter_fn(tok, true, limits))
            || (!tok.eq_ignore_ascii_case("none")
                && crate::computed::bg_filters::parse_background_images(tok, ctx, false, limits)
                    .is_some_and(|v| v.len() == 1));
        if !ok {
            return false;
        }
        before += 1;
    }
    before > 0 && (!seen_slash || after > 0)
}
enum_parser!(
    parse_position,
    PositionKind,
    [Static, Relative, Absolute, Fixed, Sticky,]
);
enum_parser!(parse_float_physical, FloatSide, [None, Left, Right]);
enum_parser!(parse_clear_physical, ClearSide, [None, Left, Right, Both]);

/// True for `inline-start`, false for `inline-end`, None for other keywords.
fn inline_side(trimmed: &str) -> Option<bool> {
    if trimmed.eq_ignore_ascii_case("inline-start") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("inline-end") {
        Some(false)
    } else {
        None
    }
}

/// Logical start maps to left in LTR and right in RTL; end is the opposite.
fn inline_left(start: bool, direction: Direction) -> bool {
    start != (direction == Direction::Rtl)
}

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
enum_parser!(parse_box_sizing, BoxSizing, [ContentBox, BorderBox]);
enum_parser!(
    parse_writing_mode,
    WritingMode,
    [HorizontalTb, VerticalRl, VerticalLr, SidewaysRl, SidewaysLr,]
);
enum_parser!(
    parse_text_orientation,
    TextOrientation,
    [Mixed, Upright, Sideways]
);
enum_parser!(parse_direction, Direction, [Ltr, Rtl]);
enum_parser!(
    parse_overflow,
    OverflowMode,
    [Visible, Hidden, Clip, Scroll, Auto]
);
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

pub(super) fn is_internal_center(v: &str) -> bool {
    let trimmed = v.trim_ascii();
    trimmed.eq_ignore_ascii_case("-moz-center-or-inherit")
        || trimmed.eq_ignore_ascii_case("-internal-center")
}

pub(super) fn parse_text_align(v: &str) -> Option<TextAlign> {
    let trimmed = v.trim_ascii();
    let alias = TEXT_ALIGN_ALIASES
        .iter()
        .find(|(name, _)| trimmed.eq_ignore_ascii_case(name))
        .map(|(_, value)| *value);
    if alias.is_some() {
        return alias;
    }
    let table: &[TextAlign] = &[
        TextAlign::Start,
        TextAlign::End,
        TextAlign::Left,
        TextAlign::Right,
        TextAlign::Center,
        TextAlign::Justify,
    ];
    find_ci(table, TextAlign::as_str, trimmed)
}
enum_parser!(
    parse_white_space_collapse,
    WhiteSpaceCollapse,
    [
        Collapse,
        Preserve,
        PreserveBreaks,
        BreakSpaces,
        PreserveSpaces,
    ]
);
enum_parser!(parse_text_wrap_mode, TextWrapMode, [Wrap, Nowrap]);
enum_parser!(
    parse_text_wrap,
    TextWrapStyle,
    [Auto, Stable, Balance, Pretty]
);
enum_parser!(
    parse_word_break,
    WordBreak,
    [Normal, BreakAll, KeepAll, BreakWord]
);
enum_parser!(
    parse_overflow_wrap,
    OverflowWrap,
    [Normal, BreakWord, Anywhere]
);
enum_parser!(
    parse_line_break,
    LineBreakMode,
    [Auto, Loose, Normal, Strict, Anywhere]
);
pub(super) fn parse_font_style_ctx(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<FontStyle> {
    let trimmed = v.trim_ascii();
    if trimmed.eq_ignore_ascii_case("normal") {
        return Some(FontStyle::Normal);
    }
    if trimmed.eq_ignore_ascii_case("italic") {
        return Some(FontStyle::Italic);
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

pub(super) fn parse_outline_style(v: &str) -> Option<OutlineStyle> {
    let trimmed = v.trim_ascii();
    if trimmed.eq_ignore_ascii_case("auto") {
        return Some(OutlineStyle::Auto);
    }
    let style = parse_border_style(trimmed)?;
    if style == BorderStyle::Hidden {
        return None;
    }
    Some(OutlineStyle::Style(style))
}
enum_parser!(
    parse_border_style,
    BorderStyle,
    [None, Hidden, Dotted, Dashed, Solid, Double, Groove, Ridge, Inset, Outset,]
);
enum_parser!(parse_visibility, Visibility, [Visible, Hidden, Collapse]);
enum_parser!(
    parse_flex_direction,
    FlexDirection,
    [Row, RowReverse, Column, ColumnReverse,]
);
pub(super) fn parse_flex_wrap(v: &str) -> Option<FlexWrap> {
    let words: Vec<&str> = v.trim_ascii().split_ascii_whitespace().collect();
    let has = |word: &str| words.iter().any(|w| w.eq_ignore_ascii_case(word));
    let wrap = has("wrap");
    let reverse = has("wrap-reverse");
    let balance = has("balance");
    if wrap && reverse {
        return None;
    }
    for word in &words {
        if !word.eq_ignore_ascii_case("wrap")
            && !word.eq_ignore_ascii_case("wrap-reverse")
            && !word.eq_ignore_ascii_case("balance")
            && !word.eq_ignore_ascii_case("nowrap")
        {
            return None;
        }
    }
    if has("nowrap") {
        return (words.len() == 1).then_some(FlexWrap::NoWrap);
    }
    if words.is_empty() || words.len() > 2 {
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
    let trimmed = v.trim_ascii();
    if trimmed.eq_ignore_ascii_case("vertical") || trimmed.eq_ignore_ascii_case("block-axis") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("horizontal")
        || trimmed.eq_ignore_ascii_case("inline-axis")
    {
        Some(false)
    } else {
        None
    }
}

pub(super) fn parse_line_clamp(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<u32> {
    if v.trim_ascii().eq_ignore_ascii_case("none") {
        return Some(0);
    }
    let n = parse_integer(v, ctx, limits)?;
    u32::try_from(n).ok().filter(|lines| *lines >= 1)
}

pub(super) fn parse_color_scheme(v: &str) -> Option<u8> {
    let trimmed = v.trim_ascii();
    if trimmed.eq_ignore_ascii_case("normal") {
        return Some(0);
    }
    let mut bits = 0u8;
    let mut seen_only = false;
    let mut count = 0usize;
    for token in trimmed.split_ascii_whitespace() {
        count += 1;
        if token.eq_ignore_ascii_case("light") {
            bits |= COLOR_SCHEME_LIGHT;
        } else if token.eq_ignore_ascii_case("dark") {
            bits |= COLOR_SCHEME_DARK;
        } else if token.eq_ignore_ascii_case("only") {
            if seen_only {
                return None;
            }
            seen_only = true;
        } else if token.eq_ignore_ascii_case("normal")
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
    let trimmed = v.trim_ascii();
    if trimmed.eq_ignore_ascii_case("inline-size") {
        return Some(CONTAINER_TYPE_INLINE_SIZE);
    }
    if trimmed.eq_ignore_ascii_case("size") {
        return Some(CONTAINER_TYPE_SIZE);
    }
    trimmed
        .eq_ignore_ascii_case("normal")
        .then_some(CONTAINER_TYPE_NORMAL)
}

pub(super) fn parse_container_name(v: &str) -> Option<Vec<String>> {
    let trimmed = v.trim_ascii();
    if trimmed.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let names: Vec<String> = trimmed
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect();
    let valid = names.iter().all(|name| {
        (is_valid_family_ident(name) || is_escaped_ident(name))
            && !name.eq_ignore_ascii_case("none")
            && !name.eq_ignore_ascii_case("and")
            && !name.eq_ignore_ascii_case("not")
            && !name.eq_ignore_ascii_case("or")
            && !name.eq_ignore_ascii_case("default")
    });
    (valid && !names.is_empty()).then_some(names)
}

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
    if trimmed.eq_ignore_ascii_case("baseline") || eq_words_ci("first baseline", trimmed) {
        return Some(AlignValue::Baseline);
    }
    if eq_words_ci("last baseline", trimmed) || trimmed.eq_ignore_ascii_case("last-baseline") {
        return Some(AlignValue::LastBaseline);
    }
    None
}

fn parse_content_position(word: &str, inline: bool) -> Option<AlignValue> {
    let table: &[AlignValue] = &[
        AlignValue::Start,
        AlignValue::End,
        AlignValue::FlexStart,
        AlignValue::FlexEnd,
        AlignValue::Center,
    ];
    if let Some(found) = find_ci(table, AlignValue::as_str, word) {
        return Some(found);
    }
    if !inline {
        return None;
    }
    let inline_table: &[AlignValue] = &[AlignValue::Left, AlignValue::Right];
    find_ci(inline_table, AlignValue::as_str, word)
}

fn parse_self_position(word: &str, inline: bool) -> Option<AlignValue> {
    if let Some(found) = parse_content_position(word, inline) {
        return Some(found);
    }
    let table: &[AlignValue] = &[AlignValue::SelfStart, AlignValue::SelfEnd];
    find_ci(table, AlignValue::as_str, word)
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
    if !first.eq_ignore_ascii_case("safe") && !first.eq_ignore_ascii_case("unsafe") {
        return None;
    }
    position(second, inline)
}

fn parse_content_align(trimmed: &str, inline: bool) -> Option<AlignValue> {
    if trimmed.eq_ignore_ascii_case("normal") {
        return Some(AlignValue::Normal);
    }
    let baseline = if inline {
        None
    } else {
        parse_align_baseline(trimmed)
    };
    if let Some(found) = baseline {
        return Some(found);
    }
    let distribution: &[AlignValue] = &[
        AlignValue::Stretch,
        AlignValue::SpaceBetween,
        AlignValue::SpaceAround,
        AlignValue::SpaceEvenly,
    ];
    if let Some(found) = find_ci(distribution, AlignValue::as_str, trimmed) {
        return Some(found);
    }
    parse_overflow_position(trimmed, inline, parse_content_position)
}

fn parse_legacy_position(trimmed: &str) -> Option<AlignValue> {
    if trimmed.eq_ignore_ascii_case("legacy") {
        return Some(AlignValue::Legacy);
    }
    let mut words = trimmed.split_ascii_whitespace();
    let first = words.next()?;
    let second = words.next()?;
    if words.next().is_some() {
        return None;
    }
    let side = if first.eq_ignore_ascii_case("legacy") {
        second
    } else if second.eq_ignore_ascii_case("legacy") {
        first
    } else {
        return None;
    };
    if side.eq_ignore_ascii_case("left") {
        Some(AlignValue::LegacyLeft)
    } else if side.eq_ignore_ascii_case("right") {
        Some(AlignValue::LegacyRight)
    } else if side.eq_ignore_ascii_case("center") {
        Some(AlignValue::LegacyCenter)
    } else {
        None
    }
}

fn parse_item_placement(trimmed: &str, inline: bool) -> Option<AlignValue> {
    if let Some(found) = parse_align_baseline(trimmed) {
        return Some(found);
    }
    if trimmed.eq_ignore_ascii_case("normal") {
        return Some(AlignValue::Normal);
    }
    if trimmed.eq_ignore_ascii_case("stretch") {
        return Some(AlignValue::Stretch);
    }
    let legacy = if inline {
        parse_legacy_position(trimmed)
    } else {
        None
    };
    if let Some(found) = legacy {
        return Some(found);
    }
    parse_overflow_position(trimmed, inline, parse_self_position)
}

fn parse_self_alignment(trimmed: &str, inline: bool) -> Option<AlignValue> {
    if let Some(found) = parse_align_baseline(trimmed) {
        return Some(found);
    }
    if trimmed.eq_ignore_ascii_case("auto") {
        return Some(AlignValue::Auto);
    }
    if trimmed.eq_ignore_ascii_case("normal") {
        return Some(AlignValue::Normal);
    }
    if trimmed.eq_ignore_ascii_case("stretch") {
        return Some(AlignValue::Stretch);
    }
    parse_overflow_position(trimmed, inline, parse_self_position)
}

pub(super) fn parse_justify_items(v: &str) -> Option<AlignValue> {
    let trimmed = v.trim_ascii();
    let words: Vec<&str> = trimmed.split_ascii_whitespace().collect();
    let legacy = |value: Option<&str>| match value {
        None => Some(AlignValue::Legacy),
        Some(w) if w.eq_ignore_ascii_case("left") => Some(AlignValue::LegacyLeft),
        Some(w) if w.eq_ignore_ascii_case("right") => Some(AlignValue::LegacyRight),
        Some(w) if w.eq_ignore_ascii_case("center") => Some(AlignValue::LegacyCenter),
        _ => None,
    };
    match words.as_slice() {
        [w] if w.eq_ignore_ascii_case("legacy") => return Some(AlignValue::Legacy),
        [a, b] if a.eq_ignore_ascii_case("legacy") => return legacy(Some(b)),
        [a, b] if b.eq_ignore_ascii_case("legacy") => return legacy(Some(a)),
        _ => {}
    }
    let is_safe = |w: &&str| w.eq_ignore_ascii_case("safe") || w.eq_ignore_ascii_case("unsafe");
    if words.first().is_some_and(is_safe) && words.len() != 2 {
        return None;
    }
    if words.len() == 2 && words.first().is_some_and(is_safe) {
        let rest = words[1];
        if rest.eq_ignore_ascii_case("normal") || rest.eq_ignore_ascii_case("stretch") {
            return parse_justify_single(rest);
        }
        return parse_justify_position(rest);
    }
    parse_justify_single(trimmed)
}

fn parse_justify_single(word: &str) -> Option<AlignValue> {
    if word.eq_ignore_ascii_case("normal") {
        return Some(AlignValue::Normal);
    }
    if word.eq_ignore_ascii_case("stretch") {
        return Some(AlignValue::Stretch);
    }
    if word.eq_ignore_ascii_case("baseline") || eq_words_ci("first baseline", word) {
        return Some(AlignValue::Baseline);
    }
    if word.eq_ignore_ascii_case("last baseline") || word.eq_ignore_ascii_case("last-baseline") {
        return Some(AlignValue::LastBaseline);
    }
    parse_justify_position(word)
}

fn parse_justify_position(word: &str) -> Option<AlignValue> {
    let table: &[AlignValue] = &[
        AlignValue::Start,
        AlignValue::End,
        AlignValue::FlexStart,
        AlignValue::FlexEnd,
        AlignValue::SelfStart,
        AlignValue::SelfEnd,
        AlignValue::Left,
        AlignValue::Right,
        AlignValue::Center,
    ];
    find_ci(table, AlignValue::as_str, word)
}
enum_parser!(parse_table_layout, TableLayoutMode, [Auto, Fixed]);
enum_parser!(parse_border_collapse, BorderCollapse, [Separate, Collapse]);
enum_parser!(parse_caption_side, CaptionSide, [Top, Bottom]);
pub(super) fn parse_list_style_type(v: &str) -> Option<ListStyleType> {
    let trimmed = v.trim_ascii();
    let table: &[ListStyleType] = &[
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
    if let Some(found) = find_ci(table, ListStyleType::as_str, trimmed) {
        return Some(found);
    }
    if trimmed.eq_ignore_ascii_case("lower-latin") {
        return Some(ListStyleType::LowerAlpha);
    }
    if trimmed.eq_ignore_ascii_case("upper-latin") {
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
enum_parser!(
    parse_blend_mode,
    BlendMode,
    [
        Normal, Multiply, Screen, Overlay, Darken, Lighten, ColorDodge, ColorBurn, HardLight,
        SoftLight, Difference, Exclusion, Hue, Saturation, Color, Luminosity,
    ]
);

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

pub(super) fn parse_font_size(
    v: &str,
    parent_px: f32,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<f32> {
    let trimmed = v.trim_ascii();
    let keyword = FONT_SIZE_KEYWORDS
        .iter()
        .find(|(name, _)| trimmed.eq_ignore_ascii_case(name))
        .map(|(_, size)| *size);
    if let Some(size) = keyword {
        return Some(size);
    }
    if trimmed.eq_ignore_ascii_case("smaller") {
        return Some(parent_px / 1.2);
    }
    if trimmed.eq_ignore_ascii_case("larger") {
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

pub(super) fn parse_font_weight_ctx(
    v: &str,
    parent_weight: f32,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<f32> {
    let trimmed = v.trim_ascii();
    let keyword = if trimmed.eq_ignore_ascii_case("normal") {
        Some(400.0)
    } else if trimmed.eq_ignore_ascii_case("bold") {
        Some(700.0)
    } else if trimmed.eq_ignore_ascii_case("bolder") {
        Some(bolder_weight(parent_weight))
    } else if trimmed.eq_ignore_ascii_case("lighter") {
        Some(lighter_weight(parent_weight))
    } else {
        None
    };
    if let Some(weight) = keyword {
        return Some(weight);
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

fn generic_family(name: &str) -> Option<GenericFamily> {
    const GENERICS: [GenericFamily; 6] = [
        GenericFamily::Serif,
        GenericFamily::SansSerif,
        GenericFamily::Monospace,
        GenericFamily::Cursive,
        GenericFamily::Fantasy,
        GenericFamily::SystemUi,
    ];
    GENERICS
        .into_iter()
        .find(|g| g.as_str().eq_ignore_ascii_case(name))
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
    tok.eq_ignore_ascii_case("initial")
        || tok.eq_ignore_ascii_case("inherit")
        || tok.eq_ignore_ascii_case("unset")
        || tok.eq_ignore_ascii_case("revert")
        || tok.eq_ignore_ascii_case("revert-layer")
        || tok.eq_ignore_ascii_case("revert-rule")
        || tok.eq_ignore_ascii_case("default")
}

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
            if families.capacity() == 0 {
                families.reserve_exact(1);
            }
            families.push(inner.to_owned());
            continue;
        }
        let words: Vec<&str> = part.split_ascii_whitespace().collect();
        if words.is_empty() {
            return None;
        }
        if words.len() == 1 {
            let w = words[0];
            if is_forbidden_family_keyword(w) || !is_valid_family_ident(w) {
                return None;
            }
            if let Some(family) = generic_family(w) {
                if generic.is_none() {
                    generic = Some(family);
                }
                continue;
            }
            if families.capacity() == 0 {
                families.reserve_exact(1);
            }
            families.push(w.to_owned());
            continue;
        }
        if words
            .iter()
            .any(|w| !is_valid_family_ident(w) || is_forbidden_family_keyword(w))
        {
            return None;
        }
        if words.iter().all(|w| generic_family(w).is_some()) {
            return None;
        }
        if families.capacity() == 0 {
            families.reserve_exact(1);
        }
        families.push(words.join(" "));
    }
    Some((families, generic.unwrap_or(GenericFamily::Serif)))
}

pub(super) fn parse_line_height(
    v: &str,
    font_size: f32,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<LineHeightValue> {
    let trimmed = v.trim_ascii();
    if trimmed.eq_ignore_ascii_case("normal") {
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
    matches!(
        prop,
        PropertyId::MaxWidth
            | PropertyId::MaxHeight
            | PropertyId::MaxInlineSize
            | PropertyId::MaxBlockSize
    )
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
            CalcLength::Px(px) => {
                if !px.is_finite() {
                    return None;
                }
                if px < 0.0 && !negative_ok {
                    if !is_math {
                        return None;
                    }
                    LengthPct::Px(0.0)
                } else {
                    LengthPct::Px(px)
                }
            }
            CalcLength::Pct(pct) => {
                if !pct.is_finite() {
                    return None;
                }
                if pct < 0.0 && !negative_ok {
                    if !is_math {
                        return None;
                    }
                    LengthPct::Pct(0.0)
                } else {
                    LengthPct::Pct(pct)
                }
            }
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
    matches!(
        prop,
        PropertyId::Width
            | PropertyId::Height
            | PropertyId::MinWidth
            | PropertyId::MinHeight
            | PropertyId::MaxWidth
            | PropertyId::MaxHeight
            | PropertyId::InlineSize
            | PropertyId::BlockSize
            | PropertyId::MinInlineSize
            | PropertyId::MinBlockSize
            | PropertyId::MaxInlineSize
            | PropertyId::MaxBlockSize
            | PropertyId::FlexBasis
    )
}

fn strip_ci_func<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let rest = s.strip_suffix(')')?;
    let (head, body) = rest.split_once('(')?;
    head.eq_ignore_ascii_case(name).then_some(body.trim_ascii())
}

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
    let (mut lp, mut flags) = (None, 0u8);
    for tok in toks {
        if tok.eq_ignore_ascii_case("hanging") && flags & 1 == 0 {
            flags |= 1;
        } else if tok.eq_ignore_ascii_case("each-line") && flags & 2 == 0 {
            flags |= 2;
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

pub(super) fn parse_length_pct_auto(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
    prop: PropertyId,
) -> Option<LengthPctAuto> {
    let trimmed = v.trim_ascii();
    let is_none = trimmed.eq_ignore_ascii_case("none");
    let keyword =
        if trimmed.eq_ignore_ascii_case("auto") || (is_none && allows_none_length_auto(prop)) {
            Some(LengthPctAuto::Auto)
        } else if trimmed.eq_ignore_ascii_case("min-content") && is_sizing_prop(prop) {
            Some(LengthPctAuto::MinContent)
        } else if trimmed.eq_ignore_ascii_case("max-content") && is_sizing_prop(prop) {
            Some(LengthPctAuto::MaxContent)
        } else if trimmed.eq_ignore_ascii_case("fit-content") && is_sizing_prop(prop) {
            Some(LengthPctAuto::FitContent)
        } else if trimmed.eq_ignore_ascii_case("stretch") && is_sizing_prop(prop) {
            Some(LengthPctAuto::Stretch)
        } else if trimmed.eq_ignore_ascii_case("content") && prop == PropertyId::FlexBasis {
            Some(LengthPctAuto::Content)
        } else {
            None
        };
    if let Some(value) = keyword {
        return Some(value);
    }
    if is_sizing_prop(prop) {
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

pub(super) fn parse_border_width(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let trimmed = v.trim_ascii();
    let keyword = if trimmed.eq_ignore_ascii_case("thin") {
        Some(1.0)
    } else if trimmed.eq_ignore_ascii_case("medium") {
        Some(3.0)
    } else if trimmed.eq_ignore_ascii_case("thick") {
        Some(5.0)
    } else {
        None
    };
    if let Some(width) = keyword {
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

fn parse_ratio_number(text: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let trimmed = text.trim_ascii();
    let is_math = trimmed.contains('(');
    let num = eval_number(trimmed, ctx, limits)? as f32;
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
    if !trimmed[len - 4..].eq_ignore_ascii_case("auto") {
        return None;
    }
    let before = &trimmed[..len - 4];
    if !before.chars().last().is_some_and(char::is_whitespace) {
        return None;
    }
    let head = before.trim_ascii();
    (!head.is_empty()).then_some((head, true))
}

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
    let left = parse_ratio_number(left_text, ctx, limits)?;
    let right = parse_ratio_number(right_text, ctx, limits)?;
    Some(AspectRatio {
        auto,
        ratio: Some((left, right)),
    })
}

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

pub(super) fn parse_gap(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
    prop: PropertyId,
) -> Option<GapValue> {
    if v.trim_ascii().eq_ignore_ascii_case("normal") {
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

pub(super) fn parse_text_decoration_line(v: &str) -> Option<u8> {
    let trimmed = v.trim_ascii();
    if trimmed.eq_ignore_ascii_case("none") {
        return Some(0);
    }
    let mut flags = 0u8;
    for token in trimmed.split_ascii_whitespace() {
        let bit = TEXT_DECORATION_BITS
            .iter()
            .find(|(name, _)| token.eq_ignore_ascii_case(name))
            .map(|(_, bit)| *bit)?;
        if flags & bit != 0 {
            return None;
        }
        flags |= bit;
    }
    (flags != 0).then_some(flags)
}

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
    for &(key, light, dark) in SYSTEM_COLORS {
        if key == name {
            return Rgba8(if dark_mode { dark } else { light });
        }
    }
    fallback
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
}
