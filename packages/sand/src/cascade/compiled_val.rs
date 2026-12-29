// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pre-parsed declaration values compiled once at stylesheet index time.

#![forbid(unsafe_code)]

use crate::computed::grid::{self, GridAutoFlow};
use crate::computed::types::clamp_length_px;
use crate::computed::{
    AlignValue, BlendMode, BorderCollapse, BorderStyle, BoxSizing, CaptionSide, ClearSide,
    Direction, DisplayMode, FlexDirection, FlexWrap, FloatSide, FontStyle, GenericFamily, ColorRef,
    ListStyleType, LineBreakMode, OverflowMode, OverflowWrap, PositionKind, Rgba8, TableLayoutMode,
    TextAlign, TextOrientation, TextWrapStyle, Visibility, WhiteSpaceMode, WordBreak, WritingMode,
};
use crate::cascade::apply::parse::{
    self, allows_negative_length, allows_none_length_auto, is_sizing_prop,
};
use crate::properties::{parse_css_wide, property_meta, CssWideKeyword, PropertyId, ValueGrammar};

/// Compact pre-parsed declaration value. Anything complex stays [`CompiledValue::Raw`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CompiledValue {
    Raw,
    RawNoVar,
    Wide(CssWideKeyword),
    Px(f32),
    Pct(f32),
    Em(f32),
    Rem(f32),
    Vw(f32),
    Vh(f32),
    Num(f32),
    Int(i32),
    Auto,
    None,
    Normal,
    EmptyContent,
    MinContent,
    MaxContent,
    FitContent,
    Color(Rgba8),
    CurrentColor,
    Display(DisplayMode),
    Position(PositionKind),
    Float(FloatSide),
    Clear(ClearSide),
    BoxSizing(BoxSizing),
    WritingMode(WritingMode),
    TextOrientation(TextOrientation),
    Direction(Direction),
    Overflow(OverflowMode),
    TextAlign(TextAlign),
    WhiteSpace(WhiteSpaceMode),
    TextWrap(TextWrapStyle),
    WordBreak(WordBreak),
    OverflowWrap(OverflowWrap),
    LineBreak(LineBreakMode),
    BorderStyle(BorderStyle),
    Visibility(Visibility),
    BlendMode(BlendMode),
    FlexDirection(FlexDirection),
    FlexWrap(FlexWrap),
    Align(AlignValue),
    TableLayout(TableLayoutMode),
    BorderCollapse(BorderCollapse),
    CaptionSide(CaptionSide),
    ListStyle(ListStyleType),
    FontStyle(FontStyle),
    FontFamily(GenericFamily),
    GridAutoFlow(GridAutoFlow),
}

// Keyword lists live in parse.rs; this table maps each property to its parser
// so compiled values and longhand_accepts share one source of truth.
#[cold]
#[inline(never)]
fn compile_keyword_table(prop: PropertyId, text: &str) -> CompiledValue {
    use PropertyId::*;
    let found = match prop {
        Display => parse::parse_display_keyword(text).map(CompiledValue::Display),
        Position => parse::parse_position(text).map(CompiledValue::Position),
        Float => parse::parse_float_physical(text).map(CompiledValue::Float),
        Clear => parse::parse_clear_physical(text).map(CompiledValue::Clear),
        BoxSizing => parse::parse_box_sizing(text).map(CompiledValue::BoxSizing),
        WritingMode => parse::parse_writing_mode(text).map(CompiledValue::WritingMode),
        TextOrientation => parse::parse_text_orientation(text).map(CompiledValue::TextOrientation),
        Direction => parse::parse_direction(text).map(CompiledValue::Direction),
        OverflowX | OverflowY => parse::parse_overflow(text).map(CompiledValue::Overflow),
        TextAlign => parse::parse_text_align_keyword(text).map(CompiledValue::TextAlign),
        TextWrapStyle => parse::parse_text_wrap(text).map(CompiledValue::TextWrap),
        WordBreak => parse::parse_word_break(text).map(CompiledValue::WordBreak),
        OverflowWrap => parse::parse_overflow_wrap(text).map(CompiledValue::OverflowWrap),
        LineBreak => parse::parse_line_break(text).map(CompiledValue::LineBreak),
        FontStyle => parse::parse_font_style_keyword(text).map(CompiledValue::FontStyle),
        BorderBlockEndStyle
        | BorderBlockStartStyle
        | BorderBottomStyle
        | BorderInlineEndStyle
        | BorderInlineStartStyle
        | BorderLeftStyle
        | BorderRightStyle
        | BorderTopStyle
        | OutlineStyle => parse::parse_border_style(text).map(CompiledValue::BorderStyle),
        Visibility => parse::parse_visibility(text).map(CompiledValue::Visibility),
        MixBlendMode => parse::parse_blend_mode(text).map(CompiledValue::BlendMode),
        FlexDirection => parse::parse_flex_direction(text).map(CompiledValue::FlexDirection),
        FlexWrap => parse::parse_flex_wrap_keyword(text).map(CompiledValue::FlexWrap),
        TableLayout => parse::parse_table_layout(text).map(CompiledValue::TableLayout),
        BorderCollapse => parse::parse_border_collapse(text).map(CompiledValue::BorderCollapse),
        CaptionSide => parse::parse_caption_side(text).map(CompiledValue::CaptionSide),
        ListStyleType => parse::parse_list_style_keyword(text).map(CompiledValue::ListStyle),
        FontFamily => parse::generic_family(text).map(CompiledValue::FontFamily),
        _ => None,
    };
    found.unwrap_or(CompiledValue::Raw)
}

/// Case-insensitive substring test for a lowercase needle.
fn contains_ci(haystack: &str, needle: &str) -> bool {
    let hay = haystack.as_bytes();
    let need = needle.as_bytes();
    if need.is_empty() {
        return true;
    }
    if need.len() > hay.len() {
        return false;
    }
    hay.windows(need.len())
        .any(|window| window.eq_ignore_ascii_case(need))
}

fn trim_ascii_fast(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    if !bytes.is_empty() && bytes[0] > b' ' && bytes[bytes.len() - 1] > b' ' {
        return raw;
    }
    raw.trim_ascii()
}

/// Every parser this feeds folds ASCII case itself, so the text is never copied.
#[inline(never)]
fn compile_grammar(
    prop: PropertyId,
    trimmed: &str,
    grammar: ValueGrammar,
    limits: &crate::limits::StyleLimits,
) -> CompiledValue {
    use ValueGrammar::*;
    match grammar {
        Color => compile_color(trimmed, limits),
        LengthPct | LengthPctAuto | BorderWidth | FontSize | LineHeight => {
            compile_length(prop, trimmed, grammar)
        }
        Number | Integer | FontWeight | ZIndex => compile_number(prop, trimmed, limits),
        Keyword | FontFamily => compile_keyword(prop, trimmed),
        Shadow => compile_none(trimmed),
        Raw => compile_raw(prop, trimmed),
        _ => CompiledValue::Raw,
    }
}

/// Compile one longhand declaration value into a compact pre-parsed form.
pub fn compile_value(
    prop: PropertyId,
    raw: &str,
    limits: &crate::limits::StyleLimits,
) -> CompiledValue {
    let trimmed = trim_ascii_fast(raw);
    if crate::cascade::rule_index::contains_substitution(trimmed) {
        return CompiledValue::Raw;
    }
    if trimmed.is_empty() {
        return CompiledValue::RawNoVar;
    }
    if crate::cascade::apply::css_wide_candidate(trimmed) {
        if let Some(wide) = parse_css_wide(trimmed) {
            return CompiledValue::Wide(wide);
        }
    }
    match compile_grammar(prop, trimmed, property_meta(prop).grammar, limits) {
        CompiledValue::Raw => CompiledValue::RawNoVar,
        other => other,
    }
}

fn compile_none(text: &str) -> CompiledValue {
    if crate::ascii::eq_ci(text, "none") {
        CompiledValue::None
    } else {
        CompiledValue::Raw
    }
}

#[cold]
#[inline(never)]
fn compile_raw(prop: PropertyId, trimmed: &str) -> CompiledValue {
    use PropertyId::*;
    match prop {
        Transform | Filter | BackgroundImage | ClipPath => compile_none(trimmed),
        Content => compile_content(trimmed),
        _ => CompiledValue::Raw,
    }
}

fn compile_content(trimmed: &str) -> CompiledValue {
    match trimmed {
        "none" => CompiledValue::None,
        "normal" => CompiledValue::Normal,
        "\"\"" => CompiledValue::EmptyContent,
        _ => CompiledValue::Raw,
    }
}

#[cold]
#[inline(never)]
fn compile_color(text: &str, limits: &crate::limits::StyleLimits) -> CompiledValue {
    // An escape can hide a function name or a unit from the text scans here.
    if !text.starts_with('#') && (text.contains('\\') || contains_ci(text, "light-dark(")) {
        return CompiledValue::Raw;
    }
    // Relative units are only valid inside a math function nested in the color function.
    let has_nested_function = text.bytes().filter(|b| *b == b'(').nth(1).is_some();
    if has_nested_function && crate::values::calc::needs_element_context(text) {
        return CompiledValue::Raw;
    }
    let eval = crate::values::calc::EvalContext::default();
    let Some(spec) = crate::values::color::parse_specified_color(text, false, &eval, limits) else {
        return CompiledValue::Raw;
    };
    match spec {
        crate::values::color::SpecifiedColor::CurrentColor => CompiledValue::CurrentColor,
        crate::values::color::SpecifiedColor::Absolute(color) => {
            match color.exact_rgba8().map(Rgba8) {
                Some(rgba) if ColorRef::can_inline(rgba) => CompiledValue::Color(rgba),
                _ => CompiledValue::Raw,
            }
        }
        _ => CompiledValue::Raw,
    }
}

#[cold]
#[inline(never)]
fn compile_number(
    prop: PropertyId,
    text: &str,
    limits: &crate::limits::StyleLimits,
) -> CompiledValue {
    use PropertyId::*;
    match prop {
        FontWeight => compile_font_weight(text),
        Opacity => parse_finite_f32(text)
            .filter(|value| (0.0..=1.0).contains(value))
            .map_or(CompiledValue::Raw, CompiledValue::Num),
        FlexGrow | FlexShrink => compile_non_negative_number(text, limits),
        TabSize => compile_tab_size(text, limits),
        ZIndex if crate::ascii::eq_ci(text, "auto") => CompiledValue::Auto,
        ZIndex | Order => signed_int_clamped(text).map_or(CompiledValue::Raw, CompiledValue::Int),
        ColumnCount if crate::ascii::eq_ci(text, "auto") => CompiledValue::Auto,
        ColumnCount => compile_positive_int_or_calc(text, i32::MAX as u32, limits),
        Orphans | Widows => compile_positive_int_or_calc(text, i32::MAX as u32, limits),
        _ => CompiledValue::Raw,
    }
}

fn compile_non_negative_number(text: &str, limits: &crate::limits::StyleLimits) -> CompiledValue {
    if let Some(value) = parse_finite_f32(text) {
        return if value >= 0.0 {
            CompiledValue::Num(value)
        } else {
            CompiledValue::Raw
        };
    }
    if !text.contains('(') {
        return CompiledValue::Raw;
    }
    match crate::values::calc::eval_number_constant(text, limits) {
        Some(value) => CompiledValue::Num((value as f32).max(0.0)),
        None => CompiledValue::Raw,
    }
}

fn compile_tab_size(text: &str, limits: &crate::limits::StyleLimits) -> CompiledValue {
    // A bare `0` is a number of spaces here, not a length.
    let number = compile_non_negative_number(text, limits);
    if matches!(number, CompiledValue::Num(_)) {
        return number;
    }
    if let Some(length) = parse_simple_length(text) {
        return match length {
            CompiledValue::Px(n)
            | CompiledValue::Em(n)
            | CompiledValue::Rem(n)
            | CompiledValue::Vw(n)
            | CompiledValue::Vh(n)
                if n >= 0.0 =>
            {
                length
            }
            _ => CompiledValue::Raw,
        };
    }
    number
}

fn compile_positive_int_or_calc(
    text: &str,
    max: u32,
    limits: &crate::limits::StyleLimits,
) -> CompiledValue {
    if text.contains('(') {
        let Some(value) = crate::values::calc::eval_number_constant(text, limits) else {
            return CompiledValue::Raw;
        };
        let hi = f64::from(max);
        let clamped = crate::ascii::clamp_f64(value, 1.0, hi);
        let rounded = crate::ascii::clamp_f64((clamped + 0.5).floor(), 1.0, hi);
        return CompiledValue::Int(rounded as i32);
    }
    compile_positive_int(text, max)
}

fn compile_font_weight(text: &str) -> CompiledValue {
    if let Some(weight) = parse::font_weight_keyword(text) {
        return CompiledValue::Int(weight as i32);
    }
    parse_finite_f32(text)
        .filter(|value| (1.0..=1000.0).contains(value))
        .map_or(CompiledValue::Raw, CompiledValue::Num)
}

/// Parse a signed CSS integer, clamping overflow to the `i32` range.
pub(crate) fn signed_int_clamped(text: &str) -> Option<i32> {
    let bytes = text.as_bytes();
    let (negative, digits) = match bytes.first()? {
        b'-' => (true, &bytes[1..]),
        b'+' => (false, &bytes[1..]),
        _ => (false, bytes),
    };
    if digits.is_empty() || !digits.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut value: i64 = 0;
    for &digit in digits {
        value = (value * 10 + i64::from(digit - b'0')).min(i64::from(i32::MAX) + 1);
    }
    if negative {
        Some(i32::try_from(-value).unwrap_or(i32::MIN))
    } else {
        Some(value.min(i64::from(i32::MAX)) as i32)
    }
}

/// Parse a positive CSS integer, clamping values above `max`.
pub(crate) fn positive_int_clamped(text: &str, max: u32) -> Option<i32> {
    let value = signed_int_clamped(text)?;
    if value <= 0 {
        return None;
    }
    Some(value.min(max.min(i32::MAX as u32) as i32))
}

fn compile_positive_int(text: &str, max: u32) -> CompiledValue {
    positive_int_clamped(text, max).map_or(CompiledValue::Raw, CompiledValue::Int)
}

fn parse_finite_f32(text: &str) -> Option<f32> {
    let value = crate::values::calc::parse_css_number(text)?;
    Some(crate::values::calc::normalize_number(value) as f32)
}

#[cold]
#[inline(never)]
fn compile_length(prop: PropertyId, text: &str, grammar: ValueGrammar) -> CompiledValue {
    let auto_keyword = grammar == ValueGrammar::LengthPctAuto || prop == PropertyId::ColumnWidth;
    if auto_keyword {
        if crate::ascii::eq_ci(text, "auto") && !allows_none_length_auto(prop) {
            return CompiledValue::Auto;
        }
        if is_sizing_prop(prop) {
            for (keyword, value) in [
                ("min-content", CompiledValue::MinContent),
                ("max-content", CompiledValue::MaxContent),
                ("fit-content", CompiledValue::FitContent),
            ] {
                if crate::ascii::eq_ci(text, keyword) {
                    return value;
                }
            }
        }
        if allows_none_length_auto(prop) && crate::ascii::eq_ci(text, "none") {
            return CompiledValue::Auto;
        }
    }
    if grammar == ValueGrammar::BorderWidth {
        if let Some(width) = parse::border_width_keyword(text) {
            return CompiledValue::Px(width);
        }
    }
    if prop == PropertyId::LineHeight {
        if crate::ascii::eq_ci(text, "normal") {
            return CompiledValue::Normal;
        }
        if let Some(num) = parse_finite_f32(text).filter(|value| *value >= 0.0) {
            return CompiledValue::Num(num);
        }
        return checked_length(prop, text).unwrap_or(CompiledValue::Raw);
    }
    let spacing = matches!(prop, PropertyId::LetterSpacing | PropertyId::WordSpacing);
    if spacing && crate::ascii::eq_ci(text, "normal") {
        return CompiledValue::Normal;
    }
    checked_length(prop, text).unwrap_or(CompiledValue::Raw)
}

fn checked_length(prop: PropertyId, text: &str) -> Option<CompiledValue> {
    let value = parse_simple_length(text)?;
    let negative = match value {
        CompiledValue::Px(n)
        | CompiledValue::Pct(n)
        | CompiledValue::Em(n)
        | CompiledValue::Rem(n)
        | CompiledValue::Vw(n)
        | CompiledValue::Vh(n) => n < 0.0,
        _ => false,
    };
    if negative && !allows_negative_length(prop) {
        return None;
    }
    Some(value)
}

fn parse_simple_length(text: &str) -> Option<CompiledValue> {
    if text == "0" {
        return Some(CompiledValue::Px(0.0));
    }
    let bytes = text.as_bytes();
    let len = bytes.len();
    let last = *bytes.last()?;
    let suffix_len = match last {
        b'x' | b'X' if len >= 2 && (bytes[len - 2] | 0x20) == b'p' => 2,
        b'%' => 1,
        b'm' | b'M' => {
            let rem = len > 3 && (bytes[len - 3] | 0x20) == b'r' && (bytes[len - 2] | 0x20) == b'e';
            if rem {
                3
            } else if len >= 2 && (bytes[len - 2] | 0x20) == b'e' {
                2
            } else {
                return None;
            }
        }
        b'w' | b'W' if len >= 2 && (bytes[len - 2] | 0x20) == b'v' => 2,
        b'h' | b'H' if len >= 2 && (bytes[len - 2] | 0x20) == b'v' => 2,
        _ => return None,
    };
    let split = len.checked_sub(suffix_len)?;
    let number = crate::ascii::parse_css_f32(text.get(..split)?)?;
    if !number.is_finite() {
        return None;
    }
    Some(match last {
        b'x' | b'X' => CompiledValue::Px(clamp_length_px(number)),
        b'%' => CompiledValue::Pct(number),
        b'w' | b'W' => CompiledValue::Vw(number),
        b'h' | b'H' => CompiledValue::Vh(number),
        b'm' | b'M' if suffix_len == 3 => CompiledValue::Rem(number),
        _ => CompiledValue::Em(number),
    })
}

#[cold]
#[inline(never)]
fn compile_keyword(prop: PropertyId, text: &str) -> CompiledValue {
    if let Some(align) = parse::parse_align_compile(prop, text) {
        return CompiledValue::Align(align);
    }
    if prop == PropertyId::GridAutoFlow {
        return grid::parse_grid_auto_flow(text)
            .map_or(CompiledValue::Raw, CompiledValue::GridAutoFlow);
    }
    if prop == PropertyId::TextDecorationLine {
        return compile_none(text);
    }
    compile_keyword_table(prop, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile_value(prop: PropertyId, raw: &str) -> CompiledValue {
        super::compile_value(prop, raw, &crate::limits::StyleLimits::default())
    }

    #[test]
    fn compiled_value_stays_compact() {
        assert!(std::mem::size_of::<CompiledValue>() <= 16);
    }

    #[test]
    fn compiles_static_values_and_falls_back_to_raw() {
        use PropertyId as P;
        let red = CompiledValue::Color(Rgba8::rgba(255, 0, 0, 255));
        assert_eq!(compile_value(P::Color, " #ff0000 "), red);
        assert_eq!(
            compile_value(P::Color, "currentColor"),
            CompiledValue::CurrentColor
        );
        assert_eq!(compile_value(P::Color, "var(--c)"), CompiledValue::Raw);
        assert_eq!(compile_value(P::Width, "10px"), CompiledValue::Px(10.0));
        assert_eq!(compile_value(P::Width, "50%"), CompiledValue::Pct(50.0));
        assert_eq!(
            compile_value(P::Width, "calc(100% - 1px)"),
            CompiledValue::RawNoVar
        );
        assert_eq!(
            compile_value(P::Width, "min(10px, 50%)"),
            CompiledValue::RawNoVar
        );
        assert_eq!(
            compile_value(P::Width, "calc-size(auto, size)"),
            CompiledValue::RawNoVar
        );
        assert_eq!(
            compile_value(P::BorderTopWidth, "thick"),
            CompiledValue::Px(5.0)
        );
        assert_eq!(
            compile_value(P::Display, "flex"),
            CompiledValue::Display(DisplayMode::Flex)
        );
        let inherit = CompiledValue::Wide(CssWideKeyword::Inherit);
        assert_eq!(compile_value(P::Display, "inherit"), inherit);
        assert_eq!(
            compile_value(P::FontWeight, "bold"),
            CompiledValue::Int(700)
        );
        assert_eq!(
            compile_value(P::FontWeight, "normal"),
            CompiledValue::Int(400)
        );
        assert_eq!(
            compile_value(P::FontWeight, "550"),
            CompiledValue::Num(550.0)
        );
        assert_eq!(
            compile_value(P::FontWeight, "bolder"),
            CompiledValue::RawNoVar
        );
        assert_eq!(compile_value(P::BoxShadow, "none"), CompiledValue::None);
        assert_eq!(
            compile_value(P::TextDecorationLine, "none"),
            CompiledValue::None
        );
        assert_eq!(compile_value(P::Content, "normal"), CompiledValue::Normal);
        assert_eq!(
            compile_value(P::Content, "\"\""),
            CompiledValue::EmptyContent
        );
        assert_eq!(compile_value(P::ZIndex, "-3"), CompiledValue::Int(-3));
        assert_eq!(
            compile_value(P::ZIndex, "9999999999"),
            CompiledValue::Int(i32::MAX)
        );
        assert_eq!(
            compile_value(P::Order, "-9999999999"),
            CompiledValue::Int(i32::MIN)
        );
        assert_eq!(compile_value(P::ZIndex, "1.5"), CompiledValue::RawNoVar);
        assert_eq!(
            compile_value(P::Transform, "rotate(1deg)"),
            CompiledValue::RawNoVar
        );
        assert_eq!(
            compile_value(P::FontFamily, "sans-serif"),
            CompiledValue::FontFamily(GenericFamily::SansSerif)
        );
        assert_eq!(
            compile_value(P::FontFamily, "Arial, sans-serif"),
            CompiledValue::RawNoVar
        );
        assert_eq!(compile_value(P::Width, "none"), CompiledValue::RawNoVar);
        assert_eq!(compile_value(P::MaxWidth, "none"), CompiledValue::Auto);
        assert_eq!(compile_value(P::MaxWidth, "auto"), CompiledValue::RawNoVar);
        assert_eq!(compile_value(P::MinWidth, "auto"), CompiledValue::Auto);
        assert_eq!(
            compile_value(P::ColumnWidth, "none"),
            CompiledValue::RawNoVar
        );
        assert_eq!(
            compile_value(P::PaddingTop, "-5px"),
            CompiledValue::RawNoVar
        );
        assert_eq!(compile_value(P::FontSize, "-50%"), CompiledValue::RawNoVar);
        assert_eq!(
            compile_value(P::OutlineOffset, "-2px"),
            CompiledValue::Px(-2.0)
        );
    }

    #[test]
    fn math_values_compile_when_context_free() {
        use PropertyId as P;
        // WPT css-flexbox/parsing/flex-grow-invalid.html rejects "1.".
        assert_eq!(compile_value(P::FlexGrow, "1."), CompiledValue::RawNoVar);
        // WPT css-multicol/parsing/column-count-computed.html expects 235.
        assert_eq!(
            compile_value(P::ColumnCount, "calc(1 + 234)"),
            CompiledValue::Int(235)
        );
        assert_eq!(
            compile_value(P::Orphans, "calc(1 + 234)"),
            CompiledValue::Int(235)
        );
        // WPT css-text/parsing/tab-size-valid.html accepts lengths.
        assert_eq!(compile_value(P::TabSize, "10px"), CompiledValue::Px(10.0));
        assert_eq!(compile_value(P::TabSize, "-1px"), CompiledValue::RawNoVar);
        assert_eq!(
            compile_value(P::FlexGrow, "calc(-1)"),
            CompiledValue::Num(0.0)
        );
        assert_eq!(
            compile_value(P::FlexGrow, "1e40"),
            CompiledValue::Num(f32::MAX)
        );
        assert_eq!(
            compile_value(P::LineHeight, "1e40"),
            CompiledValue::Num(f32::MAX)
        );
    }

    #[test]
    fn compiles_uppercase_values_like_lowercase() {
        use PropertyId as P;
        assert_eq!(
            compile_value(P::Color, "#FF0000"),
            CompiledValue::Color(Rgba8::rgba(255, 0, 0, 255))
        );
        assert_eq!(
            compile_value(P::Color, "LIGHT-DARK(red, blue)"),
            CompiledValue::RawNoVar
        );
        assert_eq!(compile_value(P::Width, "10PX"), CompiledValue::Px(10.0));
        assert_eq!(
            compile_value(P::Display, "INHERIT"),
            CompiledValue::Wide(CssWideKeyword::Inherit)
        );
        assert_eq!(
            compile_value(P::BorderTopWidth, "THICK"),
            CompiledValue::Px(5.0)
        );
        assert_eq!(
            compile_value(P::LineHeight, "NORMAL"),
            CompiledValue::Normal
        );
        assert_eq!(compile_value(P::Content, "NONE"), CompiledValue::RawNoVar);
    }

    #[test]
    fn escaped_values_are_not_precompiled() {
        use PropertyId as P;
        let cases = [
            (P::Color, "light-dark(red, blue)", CompiledValue::RawNoVar),
            (P::Color, "light\\-dark(red, blue)", CompiledValue::RawNoVar),
            (
                P::Color,
                "rgb(calc(sign(1em - 20px) * 255) 0 0)",
                CompiledValue::RawNoVar,
            ),
            (
                P::Color,
                "rgb(calc(sign(1e\\6d - 20px) * 255) 0 0)",
                CompiledValue::RawNoVar,
            ),
        ];
        for (prop, text, expected) in cases {
            assert_eq!(compile_value(prop, text), expected, "{text}");
        }
    }

    #[test]
    fn contains_ci_handles_empty_and_ordinary_needles() {
        assert!(contains_ci("anything", ""));
        assert!(contains_ci("xLight-Dark(y", "light-dark("));
        assert!(!contains_ci("abc", "abcd"));
        assert!(!contains_ci("abc", "z"));
    }
}
