// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Value parsers for cascade application: keywords, lengths, colors, and fonts.

#![forbid(unsafe_code)]

use crate::computed::{
    AlignValue, BlendMode, BorderCollapse, BorderStyle, BoxSizing, CaptionSide, ClearSide,
    Direction, DisplayMode, FlexDirection, FlexWrap, FloatSide, FontStyle, GenericFamily,
    LengthPct, LengthPctAuto, LineBreakMode, LineHeightValue, ListStyleType, OverflowMode,
    OverflowWrap, PositionKind, Rgba8, StylePool, TableLayoutMode, TextAlign, TextOrientation,
    TextWrapMode, TextWrapStyle, Visibility, WhiteSpaceCollapse, WordBreak, WritingMode,
    COLOR_SCHEME_DARK, COLOR_SCHEME_LIGHT,
};
use crate::limits::StyleLimits;
use crate::properties::{
    parse_css_wide, PropertyId, CONTAINER_TYPE_INLINE_SIZE, CONTAINER_TYPE_NORMAL,
    CONTAINER_TYPE_SIZE,
};
use crate::values::calc::{eval_number, parse_length_or_pct_tree, strip_prefix_ci, CalcLength};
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
const DISPLAY_ALIASES: &[(&str, DisplayMode)] = &[
    ("inline math", DisplayMode::InlineBlock),
    ("inline flow-root", DisplayMode::InlineBlock),
    ("block math", DisplayMode::Block),
    ("block flow", DisplayMode::Block),
    ("inline flow", DisplayMode::Inline),
    ("block flow-root", DisplayMode::FlowRoot),
    ("block flex", DisplayMode::Flex),
    ("inline flex", DisplayMode::InlineFlex),
    ("block grid", DisplayMode::Grid),
    ("inline grid", DisplayMode::InlineGrid),
    ("block table", DisplayMode::Table),
    ("inline table", DisplayMode::InlineTable),
    ("list-item block", DisplayMode::ListItem),
    ("block list-item", DisplayMode::ListItem),
];

fn parse_display_single(trimmed: &str) -> Option<(DisplayMode, bool)> {
    let alias = if trimmed.eq_ignore_ascii_case("math") {
        Some((DisplayMode::InlineBlock, false))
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

pub(super) fn parse_display(v: &str) -> Option<(DisplayMode, bool)> {
    let trimmed = v.trim_ascii();
    if !trimmed.bytes().any(|b| b.is_ascii_whitespace()) {
        return parse_display_single(trimmed);
    }
    DISPLAY_ALIASES
        .iter()
        .find(|(name, _)| eq_words_ci(name, trimmed))
        .map(|(_, mode)| (*mode, false))
        .or_else(|| parse_display_keyword(trimmed).map(|mode| (mode, false)))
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
enum_parser!(parse_text_wrap, TextWrapStyle, [Auto, Balance, Pretty]);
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
enum_parser!(parse_font_style, FontStyle, [Normal, Italic, Oblique]);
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
enum_parser!(parse_flex_wrap, FlexWrap, [NoWrap, Wrap, WrapReverse]);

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
    let valid = names
        .iter()
        .all(|name| parse_css_wide(name).is_none() && !name.eq_ignore_ascii_case("none"));
    (valid && !names.is_empty()).then_some(names)
}

pub(super) fn parse_align(v: &str) -> Option<AlignValue> {
    let trimmed = v.trim_ascii();
    let table: &[AlignValue] = &[
        AlignValue::Auto,
        AlignValue::Normal,
        AlignValue::Stretch,
        AlignValue::Start,
        AlignValue::End,
        AlignValue::FlexStart,
        AlignValue::FlexEnd,
        AlignValue::SelfStart,
        AlignValue::SelfEnd,
        AlignValue::Left,
        AlignValue::Right,
        AlignValue::Center,
        AlignValue::Baseline,
        AlignValue::SpaceBetween,
        AlignValue::SpaceAround,
        AlignValue::SpaceEvenly,
    ];
    if let Some(found) = find_ci(table, AlignValue::as_str, trimmed) {
        return Some(found);
    }
    if eq_words_ci("first baseline", trimmed) {
        return Some(AlignValue::Baseline);
    }
    if eq_words_ci("last baseline", trimmed) || trimmed.eq_ignore_ascii_case("last-baseline") {
        return Some(AlignValue::LastBaseline);
    }
    let mut words = trimmed.split_ascii_whitespace();
    let prefix = words.next()?;
    let rest = words.next()?;
    if words.next().is_some() {
        return None;
    }
    if !prefix.eq_ignore_ascii_case("safe") && !prefix.eq_ignore_ascii_case("unsafe") {
        return None;
    }
    let positions: &[AlignValue] = &[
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
    find_ci(positions, AlignValue::as_str, rest)
}
enum_parser!(parse_table_layout, TableLayoutMode, [Auto, Fixed]);
enum_parser!(parse_border_collapse, BorderCollapse, [Separate, Collapse]);
enum_parser!(parse_caption_side, CaptionSide, [Top, Bottom]);
enum_parser!(
    parse_list_style_type,
    ListStyleType,
    [
        None,
        Disc,
        Circle,
        Square,
        Decimal,
        DecimalLeadingZero,
        LowerRoman,
        UpperRoman,
        LowerAlpha,
        UpperAlpha,
        LowerGreek,
        Armenian,
        Georgian,
        DisclosureOpen,
        DisclosureClosed,
        Other,
    ]
);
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
    text.parse::<f32>().ok()
}

pub(super) fn parse_font_weight(v: &str, parent_weight: f32) -> Option<f32> {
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
    let weight = parse_plain_number(trimmed)?;
    if weight.is_finite() {
        return Some(weight.clamp(1.0, 1000.0));
    }
    None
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

pub(super) fn parse_font_family(v: &str) -> (Vec<String>, GenericFamily) {
    let trimmed = v.trim_ascii();
    if let Some(generic) = generic_family(trimmed) {
        return (Vec::new(), generic);
    }
    let mut families = Vec::new();
    let mut generic: Option<GenericFamily> = None;
    for part in trimmed.split(',') {
        let name = trim_ascii_quotes(part.trim_ascii()).trim_ascii();
        if name.is_empty() {
            continue;
        }
        if let Some(family) = generic_family(name) {
            if generic.is_none() {
                generic = Some(family);
            }
        } else {
            if families.capacity() == 0 {
                families.reserve_exact(1);
            }
            families.push(name.to_owned());
        }
    }
    (families, generic.unwrap_or(GenericFamily::Serif))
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
        if num.is_finite() && num >= 0.0 {
            return Some(LineHeightValue::Number(num));
        }
    }
    if let Some(num) = math_number(trimmed, ctx, limits) {
        return Some(LineHeightValue::Number(num));
    }
    let resolved = parse_length_or_pct(trimmed, ctx, limits)?;
    let px = match resolved {
        ResolvedLengthPct::Px(px) => px,
        ResolvedLengthPct::Pct(pct) => font_size * pct / 100.0,
        ResolvedLengthPct::Calc { px, pct } => px + font_size * pct / 100.0,
    };
    if px < 0.0 {
        return None;
    }
    Some(LineHeightValue::Px(px))
}

/// Evaluate a math function to a non-negative unitless number, e.g.
/// `calc(1.25/.875)`. Length-valued math returns None for the length path.
fn math_number(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    if !v.contains('(') {
        return None;
    }
    let num = eval_number(v, ctx, limits)? as f32;
    (num.is_finite() && num >= 0.0).then_some(num)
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
    Some(match parse_length_or_pct_tree(trimmed, ctx, limits)? {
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
            if pct < 0.0 && !negative_ok && !is_math {
                return None;
            }
            LengthPct::Pct(pct)
        }
        CalcLength::Calc { px, pct } => {
            if !px.is_finite() || !pct.is_finite() {
                return None;
            }
            LengthPct::Calc { px, pct }
        }
        CalcLength::Expr(node) if negative_ok => LengthPct::Expr(pool.intern_calc_expr(node)),
        CalcLength::Expr(node) => LengthPct::Expr(pool.intern_calc_expr(node.non_negative())),
    })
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
        } else if trimmed.eq_ignore_ascii_case("min-content") {
            Some(LengthPctAuto::MinContent)
        } else if trimmed.eq_ignore_ascii_case("max-content") {
            Some(LengthPctAuto::MaxContent)
        } else if trimmed.eq_ignore_ascii_case("fit-content") {
            Some(LengthPctAuto::FitContent)
        } else {
            None
        };
    if let Some(value) = keyword {
        return Some(value);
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
    let clamped = num.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX));
    Some(clamped as i32)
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

pub(super) fn parse_aspect_ratio(v: &str) -> Option<Option<f32>> {
    let trimmed = v.trim_ascii();
    if trimmed.eq_ignore_ascii_case("auto") {
        return Some(None);
    }
    let rest = match strip_prefix_ci(trimmed, "auto") {
        Some(after) => match after.as_bytes().first() {
            Some(b) if b.is_ascii_whitespace() => after.trim_ascii(),
            _ => return None,
        },
        None => trimmed,
    };
    if rest.is_empty() {
        return Some(None);
    }
    let (left_text, right_text) = match rest.split_once('/') {
        Some((left, right)) => (left.trim_ascii(), right.trim_ascii()),
        None => (rest, "1"),
    };
    let left: f32 = left_text.parse().ok()?;
    let right: f32 = right_text.parse().ok()?;
    if !left.is_finite() || !right.is_finite() || left <= 0.0 || right <= 0.0 {
        return None;
    }
    Some(Some(left / right))
}

const TEXT_DECORATION_BITS: &[(&str, u8)] = &[
    ("none", 0),
    ("underline", 1),
    ("overline", 2),
    ("line-through", 4),
];

pub(super) fn parse_text_decoration_line(v: &str) -> Option<u8> {
    let trimmed = v.trim_ascii();
    let mut flags = 0u8;
    let mut any = false;
    for token in trimmed.split_ascii_whitespace() {
        let bit = TEXT_DECORATION_BITS
            .iter()
            .find(|(name, _)| token.eq_ignore_ascii_case(name))
            .map(|(_, bit)| *bit)?;
        flags |= bit;
        any = true;
    }
    any.then_some(flags)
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
