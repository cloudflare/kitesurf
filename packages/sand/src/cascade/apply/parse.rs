// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Value parsers for cascade application: keywords, lengths, colors, and fonts.

#![forbid(unsafe_code)]

use crate::computed::{
    AlignValue, BlendMode, BorderCollapse, BorderStyle, BoxSizing, CaptionSide, ClearSide,
    Direction, DisplayMode, FlexDirection, FlexWrap, FloatSide, FontStyle, GenericFamily,
    LengthPct, LengthPctAuto, LineBreakMode, LineHeightValue, ListStyleType, OverflowMode,
    OverflowWrap, PositionKind, Rgba8, TableLayoutMode, TextAlign, TextOrientation, TextWrapStyle,
    Visibility, WhiteSpaceMode, WordBreak, WritingMode,
};
use crate::limits::StyleLimits;
use crate::values::calc::eval_number;
use crate::values::{parse_color, parse_length_or_pct, ColorValue, EvalContext, ResolvedLengthPct};

macro_rules! enum_parser {
    ($name:ident, $ty:ty, [$($variant:ident),* $(,)?]) => {
        pub(super) fn $name(v: &str) -> Option<$ty> {
            let lower = v.trim().to_ascii_lowercase();
            let table: &[$ty] = &[$(<$ty>::$variant),*];
            table.iter().copied().find(|value| value.as_str() == lower.as_str())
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
pub(super) fn parse_display(v: &str) -> Option<DisplayMode> {
    let lower = v.trim().to_ascii_lowercase();
    let normalized = lower.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
    let multi = match normalized.as_str() {
        "math" | "inline math" | "inline flow-root" => Some(DisplayMode::InlineBlock),
        "block math" | "block flow" => Some(DisplayMode::Block),
        "inline flow" => Some(DisplayMode::Inline),
        "block flow-root" => Some(DisplayMode::FlowRoot),
        "block flex" | "-webkit-box" | "-webkit-flex" => Some(DisplayMode::Flex),
        "inline flex" | "-webkit-inline-box" | "-webkit-inline-flex" => {
            Some(DisplayMode::InlineFlex)
        }
        "block grid" => Some(DisplayMode::Grid),
        "inline grid" => Some(DisplayMode::InlineGrid),
        "block table" => Some(DisplayMode::Table),
        "inline table" => Some(DisplayMode::InlineTable),
        "list-item block" | "block list-item" => Some(DisplayMode::ListItem),
        _ => None,
    };
    if multi.is_some() {
        return multi;
    }
    parse_display_keyword(&normalized)
}
enum_parser!(
    parse_position,
    PositionKind,
    [Static, Relative, Absolute, Fixed, Sticky,]
);
enum_parser!(parse_float, FloatSide, [None, Left, Right]);
enum_parser!(parse_clear, ClearSide, [None, Left, Right, Both]);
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
pub(super) fn parse_text_align(v: &str) -> Option<TextAlign> {
    let lower = v.trim().to_ascii_lowercase();
    let alias = match lower.as_str() {
        "-webkit-center" | "-moz-center" | "-moz-center-or-inherit" => Some(TextAlign::Center),
        "-webkit-left" | "-moz-left" => Some(TextAlign::Left),
        "-webkit-right" | "-moz-right" => Some(TextAlign::Right),
        "-webkit-auto" | "-webkit-match-parent" | "match-parent" => Some(TextAlign::Start),
        _ => None,
    };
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
    table
        .iter()
        .copied()
        .find(|value| value.as_str() == lower.as_str())
}
enum_parser!(
    parse_white_space,
    WhiteSpaceMode,
    [Normal, Nowrap, Pre, PreWrap, PreLine, BreakSpaces,]
);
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
pub(super) fn parse_align(v: &str) -> Option<AlignValue> {
    let lower = v.trim().to_ascii_lowercase();
    let normalized = lower.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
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
    let found = table
        .iter()
        .copied()
        .find(|value| value.as_str() == normalized.as_str());
    if found.is_some() {
        return found;
    }
    match normalized.as_str() {
        "first baseline" => return Some(AlignValue::Baseline),
        "last baseline" | "last-baseline" => return Some(AlignValue::LastBaseline),
        _ => {}
    }
    let (prefix, rest) = normalized.split_once(' ')?;
    if !matches!(prefix, "safe" | "unsafe") {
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
    positions
        .iter()
        .copied()
        .find(|value| value.as_str() == rest.trim())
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

pub(super) fn parse_font_size(
    v: &str,
    parent_px: f32,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<f32> {
    let lower = v.trim().to_ascii_lowercase();
    let keyword = match lower.as_str() {
        "xx-small" => Some(9.0),
        "x-small" => Some(10.0),
        "small" => Some(13.0),
        "medium" => Some(16.0),
        "large" => Some(18.0),
        "x-large" => Some(24.0),
        "xx-large" => Some(32.0),
        "xxx-large" => Some(48.0),
        "smaller" => Some(parent_px / 1.2),
        "larger" => Some(parent_px * 1.2),
        _ => None,
    };
    if let Some(size) = keyword {
        return Some(size);
    }
    let local = EvalContext {
        font_size: parent_px,
        ..*ctx
    };
    let resolved = parse_length_or_pct(&lower, &local, limits)?;
    Some(match resolved {
        ResolvedLengthPct::Px(px) => px.max(0.0),
        ResolvedLengthPct::Pct(pct) => parent_px * (pct / 100.0),
        ResolvedLengthPct::Calc { px, pct } => (px + parent_px * pct / 100.0).max(0.0),
    })
}

pub(super) fn parse_font_weight(v: &str, parent_weight: f32) -> Option<f32> {
    let lower = v.trim().to_ascii_lowercase();
    let keyword = match lower.as_str() {
        "normal" => Some(400.0),
        "bold" => Some(700.0),
        "bolder" => Some(bolder_weight(parent_weight)),
        "lighter" => Some(lighter_weight(parent_weight)),
        _ => None,
    };
    if let Some(weight) = keyword {
        return Some(weight);
    }
    let weight: f32 = lower.parse().ok()?;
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

pub(super) fn parse_font_family(v: &str) -> (Vec<String>, GenericFamily) {
    let mut families = Vec::new();
    let mut generic: Option<GenericFamily> = None;
    let generics = [
        GenericFamily::Serif,
        GenericFamily::SansSerif,
        GenericFamily::Monospace,
        GenericFamily::Cursive,
        GenericFamily::Fantasy,
        GenericFamily::SystemUi,
    ];
    for part in v.split(',') {
        let name = part.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if name.is_empty() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let found = generics
            .iter()
            .copied()
            .find(|g| g.as_str() == lower.as_str());
        if let Some(family) = found {
            if generic.is_none() {
                generic = Some(family);
            }
        } else {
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
    let lower = v.trim().to_ascii_lowercase();
    if lower == "normal" {
        return Some(LineHeightValue::Normal);
    }
    if let Ok(num) = lower.parse::<f32>() {
        if num.is_finite() && num >= 0.0 {
            return Some(LineHeightValue::Number(num));
        }
    }
    let resolved = parse_length_or_pct(&lower, ctx, limits)?;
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

pub(super) fn parse_length_pct(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<LengthPct> {
    let resolved = parse_length_or_pct(v, ctx, limits)?;
    Some(match resolved {
        ResolvedLengthPct::Px(px) => LengthPct::Px(px),
        ResolvedLengthPct::Pct(pct) => LengthPct::Pct(pct),
        ResolvedLengthPct::Calc { px, pct } => LengthPct::Calc { px, pct },
    })
}

pub(super) fn parse_length_pct_auto(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<LengthPctAuto> {
    let lower = v.trim().to_ascii_lowercase();
    let keyword = match lower.as_str() {
        "auto" | "none" => Some(LengthPctAuto::Auto),
        "min-content" => Some(LengthPctAuto::MinContent),
        "max-content" => Some(LengthPctAuto::MaxContent),
        "fit-content" => Some(LengthPctAuto::FitContent),
        _ => None,
    };
    if let Some(value) = keyword {
        return Some(value);
    }
    let value = parse_length_pct(&lower, ctx, limits)?;
    Some(match value {
        LengthPct::Px(px) => LengthPctAuto::Px(px),
        LengthPct::Pct(pct) => LengthPctAuto::Pct(pct),
        LengthPct::Calc { px, pct } => LengthPctAuto::Calc { px, pct },
    })
}

pub(super) fn parse_px_non_neg(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    match parse_length_or_pct(v, ctx, limits)? {
        ResolvedLengthPct::Px(px) if px >= 0.0 => Some(px),
        _ => None,
    }
}

pub(super) fn parse_number(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let num = eval_number(v, ctx, limits)?;
    let narrowed = num as f32;
    narrowed.is_finite().then_some(narrowed)
}

pub(super) fn parse_integer(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<i32> {
    let trimmed = v.trim();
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
    let lower = v.trim().to_ascii_lowercase();
    let keyword = match lower.as_str() {
        "thin" => Some(1.0),
        "medium" => Some(3.0),
        "thick" => Some(5.0),
        _ => None,
    };
    if let Some(width) = keyword {
        return Some(width);
    }
    parse_px_non_neg(&lower, ctx, limits)
}

pub(super) fn parse_aspect_ratio(v: &str) -> Option<Option<f32>> {
    let lower = v.trim().to_ascii_lowercase();
    if lower == "auto" {
        return Some(None);
    }
    let rest = match lower.strip_prefix("auto") {
        Some(after) if after.starts_with(char::is_whitespace) => after.trim(),
        Some(_) => return None,
        None => lower.as_str(),
    };
    if rest.is_empty() {
        return Some(None);
    }
    let (left_text, right_text) = match rest.split_once('/') {
        Some((left, right)) => (left.trim(), right.trim()),
        None => (rest, "1"),
    };
    let left: f32 = left_text.parse().ok()?;
    let right: f32 = right_text.parse().ok()?;
    if !left.is_finite() || !right.is_finite() || left <= 0.0 || right <= 0.0 {
        return None;
    }
    Some(Some(left / right))
}

pub(super) fn parse_text_decoration_line(v: &str) -> Option<u8> {
    let lower = v.trim().to_ascii_lowercase();
    let mut flags = 0u8;
    let mut any = false;
    for token in lower.split_ascii_whitespace() {
        let bit = match token {
            "none" => 0,
            "underline" => 1,
            "overline" => 2,
            "line-through" => 4,
            _ => return None,
        };
        flags |= bit;
        any = true;
    }
    any.then_some(flags)
}

pub(super) fn resolve_color_value(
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
    ("canvas", [255, 255, 255, 255], [18, 18, 18, 255]),
    ("canvastext", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("linktext", [0, 0, 238, 255], [0, 0, 238, 255]),
    ("visitedtext", [85, 26, 139, 255], [85, 26, 139, 255]),
    ("activetext", [255, 0, 0, 255], [255, 0, 0, 255]),
    ("buttonface", [220, 220, 220, 255], [59, 59, 59, 255]),
    ("buttontext", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("field", [255, 255, 255, 255], [59, 59, 59, 255]),
    ("fieldtext", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("graytext", [109, 109, 109, 255], [160, 160, 160, 255]),
    ("highlight", [0, 120, 215, 255], [38, 79, 120, 255]),
    ("highlighttext", [255, 255, 255, 255], [255, 255, 255, 255]),
    ("mark", [255, 255, 0, 255], [255, 255, 0, 255]),
    ("marktext", [0, 0, 0, 255], [0, 0, 0, 255]),
];

fn system_color(name: &str, dark_mode: bool, fallback: Rgba8) -> Rgba8 {
    for &(key, light, dark) in SYSTEM_COLORS {
        if key == name {
            return Rgba8(if dark_mode { dark } else { light });
        }
    }
    fallback
}
