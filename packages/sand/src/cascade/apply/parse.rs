// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Value parsers for cascade application: keywords, lengths, colors, and fonts.

#![forbid(unsafe_code)]

use std::borrow::Cow;

use crate::computed::{
    AlignValue, AspectRatio, BlendMode, BorderCollapse, BorderStyle, BoxSizing, CaptionSide,
    ClearSide, Content, ContentItem, CornerRadius, Direction, DisplayMode, FlexDirection, FlexWrap,
    FloatSide, FontStyle, GapValue, GenericFamily, LengthPct, LengthPctAuto, LineBreakMode,
    LineHeightValue, ListStyleType, OutlineStyle, OverflowMode, OverflowWrap, PositionKind,
    ColorRef, StylePool, TabSize, TableLayoutMode, TextAlign, TextOrientation, TextWrapMode,
    TextWrapStyle, Visibility, WhiteSpaceCollapse, WordBreak, WritingMode, COLOR_SCHEME_DARK,
    COLOR_SCHEME_LIGHT, COLOR_SCHEME_NONE, COLOR_SCHEME_ONLY,
};
use crate::conditional::strip_comments;
use crate::computed::shapes::{split_tokens, Sep};
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::{parse_string_text, ComponentKind, Input};
use crate::properties::ext::value::{serialize_identifier, serialize_string};
use crate::syntax::fast_scan::{skip_balanced, skip_opaque};
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::TokenKind;
use crate::properties::{
    parse_css_wide, PropertyId, CONTAINER_TYPE_INLINE_SIZE, CONTAINER_TYPE_NORMAL,
    CONTAINER_TYPE_SIZE,
};
use crate::values::calc::{
    calc_length_to_length_pct, eval_angle, eval_number, parse_calc_size_keyword,
    parse_length_no_pct, parse_length_or_pct_tree, parse_length_or_pct_tree_with, strip_prefix_ci,
    AnchorFunctions, CalcLength, CalcNode, CalcSizeBasis,
};
use crate::values::color::{parse_specified_color, Color, SpecifiedColor};
use crate::values::EvalContext;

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

/// `sideways-right` is a legacy alias that computes to `sideways`.
pub(crate) fn parse_webkit_line_break(v: &str) -> Option<LineBreakMode> {
    let trimmed = v.trim_ascii();
    if crate::ascii::eq_ci(trimmed, "after-white-space") {
        return Some(LineBreakMode::AfterWhiteSpace);
    }
    let table: &[LineBreakMode] = &[
        LineBreakMode::Auto,
        LineBreakMode::Loose,
        LineBreakMode::Normal,
        LineBreakMode::Strict,
    ];
    find_ci(table, LineBreakMode::as_str, trimmed)
}

pub(crate) fn parse_text_orientation(v: &str) -> Option<TextOrientation> {
    let trimmed = v.trim_ascii();
    if crate::ascii::eq_ci(trimmed, "sideways-right") {
        return Some(TextOrientation::Sideways);
    }
    let table: &[TextOrientation] = &[
        TextOrientation::Mixed,
        TextOrientation::Upright,
        TextOrientation::Sideways,
    ];
    find_ci(table, TextOrientation::as_str, trimmed)
}

enum_parsers!(
    (parse_display_keyword, DisplayMode, [None, Contents, Block, Inline, InlineBlock, Flex, InlineFlex, Grid, InlineGrid, Table, InlineTable, TableRowGroup, TableHeaderGroup, TableFooterGroup, TableRow, TableCell, TableColumn, TableColumnGroup, TableCaption, ListItem, FlowRoot, Ruby, BlockRuby, BlockMath, Math, RubyBase, RubyBaseContainer, RubyText, RubyTextContainer]);
    (parse_position, PositionKind, [Static, Relative, Absolute, Fixed, Sticky]);
    (parse_float_physical, FloatSide, [None, Left, Right]);
    (parse_clear_physical, ClearSide, [None, Left, Right, Both]);
    (parse_box_sizing, BoxSizing, [ContentBox, BorderBox]);
    (parse_direction, Direction, [Ltr, Rtl]);
    (parse_white_space_collapse, WhiteSpaceCollapse, [Collapse, Preserve, PreserveBreaks, BreakSpaces]);
    (parse_text_wrap_mode, TextWrapMode, [Wrap, Nowrap]);
    (parse_text_wrap, TextWrapStyle, [Auto, Stable, Balance, Pretty]);
    (parse_word_break, WordBreak, [Normal, BreakAll, KeepAll, BreakWord, AutoPhrase, Manual]);
    (parse_overflow_wrap, OverflowWrap, [Normal, BreakWord, Anywhere]);
    (parse_line_break, LineBreakMode, [Auto, Loose, Normal, Strict, Anywhere]);
    (parse_border_style, BorderStyle, [None, Hidden, Dotted, Dashed, Solid, Double, Groove, Ridge, Inset, Outset]);
    (parse_visibility, Visibility, [Visible, Hidden, Collapse]);
    (parse_flex_direction, FlexDirection, [Row, RowReverse, Column, ColumnReverse]);
    (parse_table_layout, TableLayoutMode, [Auto, Fixed]);
    (parse_border_collapse, BorderCollapse, [Separate, Collapse]);
    (parse_caption_side, CaptionSide, [Top, Bottom]);
    (parse_blend_mode, BlendMode, [Normal, Multiply, Screen, Overlay, Darken, Lighten, ColorDodge, ColorBurn, HardLight, SoftLight, Difference, Exclusion, Hue, Saturation, Color, Luminosity, PlusLighter]);
);

const OVERFLOW_KEYWORDS: &[(&str, OverflowMode)] = &[
    ("visible", OverflowMode::Visible),
    ("hidden", OverflowMode::Hidden),
    ("clip", OverflowMode::Clip),
    ("scroll", OverflowMode::Scroll),
    ("auto", OverflowMode::Auto),
    ("overlay", OverflowMode::Auto),
];

pub(crate) fn parse_overflow(v: &str) -> Option<OverflowMode> {
    find_str(OVERFLOW_KEYWORDS, v.trim_ascii())
}

fn parse_display_single(trimmed: &str) -> Option<(DisplayMode, bool)> {
    const ALIASES: &[(&str, (DisplayMode, bool))] = &[
        ("math", (DisplayMode::Math, false)),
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
        (Out::Block, In::Flow) => Some(DisplayMode::Block),
        (Out::Block, In::Math) => Some(DisplayMode::BlockMath),
        (Out::Block, In::FlowRoot) => Some(DisplayMode::FlowRoot),
        (Out::Block, In::Flex) => Some(DisplayMode::Flex),
        (Out::Block, In::Grid) => Some(DisplayMode::Grid),
        (Out::Block, In::Table) => Some(DisplayMode::Table),
        (Out::Block, In::Ruby) => Some(DisplayMode::BlockRuby),
        (Out::Inline, In::Flow) => Some(DisplayMode::Inline),
        (Out::Inline, In::FlowRoot) => Some(DisplayMode::InlineBlock),
        (Out::Inline, In::Math) => Some(DisplayMode::Math),
        (Out::Inline, In::Flex) => Some(DisplayMode::InlineFlex),
        (Out::Inline, In::Grid) => Some(DisplayMode::InlineGrid),
        (Out::Inline, In::Table) => Some(DisplayMode::InlineTable),
        (Out::Inline, In::Ruby) => Some(DisplayMode::Ruby),
    }
}

#[cfg(test)]
#[inline(never)]
pub(super) fn parse_display(v: &str) -> Option<(DisplayMode, bool)> {
    parse_display_raw(v).map(|(mode, webkit)| {
        let mode = match mode {
            DisplayMode::Math => DisplayMode::Inline,
            DisplayMode::BlockMath => DisplayMode::Block,
            other => other,
        };
        (mode, webkit)
    })
}

#[inline(never)]
pub(super) fn parse_display_raw(v: &str) -> Option<(DisplayMode, bool)> {
    let trimmed = v.trim_ascii();
    if !trimmed.bytes().any(|b| b.is_ascii_whitespace()) {
        if let Some(single) = parse_display_single(trimmed) {
            return Some(single);
        }
    }
    let cleaned = strip_comments(trimmed);
    let trimmed = cleaned.trim_ascii();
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
        if matches!(b[i], b'\n' | b'\r' | 0x0c) || b[i] == quote {
            return false;
        }
        i += 1;
    }
    i + 1 == b.len()
}

fn is_css_wide_word(tok: &str) -> bool {
    const WORDS: &[&str] = &[
        "initial",
        "inherit",
        "unset",
        "revert",
        "revert-layer",
        "revert-rule",
    ];
    crate::ascii::eq_ci_any(tok, WORDS)
}

fn is_valid_counter_ident(s: &str) -> bool {
    let t = s.trim_ascii();
    if t.is_empty() {
        return false;
    }
    let decoded = crate::syntax::unescape_css(t);
    if crate::ascii::eq_ci(&decoded, "none") || is_css_wide_word(&decoded) {
        return false;
    }
    let limits = StyleLimits::default();
    crate::syntax::tokenizer::with_tokens(t, &limits, |tokens| {
        matches!(tokens, [ident, eof]
            if ident.kind == crate::syntax::TokenKind::Ident
                && ident.span.start == 0
                && ident.span.end as usize == t.len()
                && eof.kind == crate::syntax::TokenKind::Eof)
    })
}

#[inline(never)]
fn is_valid_counter_style(s: &str) -> bool {
    let t = s.trim_ascii();
    if is_valid_counter_ident(t) {
        return true;
    }
    let limits = StyleLimits::default();
    let Some(mut outer) = Input::new(t, &limits) else {
        return false;
    };
    let Some(function) = outer.next_component() else {
        return false;
    };
    if function.kind() != ComponentKind::Function
        || !function.is_closed()
        || !crate::ascii::eq_ci(&crate::syntax::unescape_css(function.name()), "symbols")
        || !outer.is_empty()
    {
        return false;
    }
    let Some(mut input) = Input::new(function.inner(), &limits) else {
        return false;
    };
    let mut need_two = false;
    let mut first = true;
    let mut count = 0usize;
    const KINDS: &[&str] = &["cyclic", "numeric", "alphabetic", "symbolic", "fixed"];
    while let Some(token) = input.next_component() {
        let text = token.text();
        if !is_quoted_css_string(text) {
            if !first || !crate::ascii::eq_ci_any(text, KINDS) {
                return false;
            }
            need_two =
                crate::ascii::eq_ci(text, "numeric") || crate::ascii::eq_ci(text, "alphabetic");
            first = false;
            continue;
        }
        first = false;
        count += 1;
    }
    count >= if need_two { 2 } else { 1 }
}

fn is_valid_counter_fn(tok: &str, multi: bool, limits: &StyleLimits) -> bool {
    let prefix_len = if multi { 9 } else { 8 };
    let Some(inner) = tok
        .strip_suffix(')')
        .and_then(|rest| rest.get(prefix_len..))
    else {
        return false;
    };
    let cleaned = strip_comments(inner);
    let Some(parts) = split_tokens(&cleaned, Sep::Comma, limits, true) else {
        return false;
    };
    let parts = parts.as_slice();
    let (min, max) = if multi { (2, 3) } else { (1, 2) };
    if !(min..=max).contains(&parts.len()) {
        return false;
    }
    if parts.iter().any(|part| part.trim_ascii().is_empty()) {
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
pub(super) fn parse_content(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<Content> {
    let trimmed = v.trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    if crate::ascii::eq_ci(trimmed, "normal") {
        return Some(Content::Normal);
    }
    if crate::ascii::eq_ci(trimmed, "none") {
        return Some(Content::None);
    }
    let mut input = Input::new(trimmed, limits)?;
    let (mut items, mut alt) = (Vec::new(), Vec::new());
    let mut seen_slash = false;
    while let Some(component) = input.next_component() {
        if !component.is_closed() {
            return None;
        }
        let tok = component.text();
        if tok == "/" {
            if seen_slash || items.is_empty() {
                return None;
            }
            seen_slash = true;
            continue;
        }
        if seen_slash {
            if !is_quoted_css_string(tok) {
                return None;
            }
            alt.push(crate::syntax::unescape_css(&tok[1..tok.len() - 1]).into_owned());
            continue;
        }
        items.push(parse_content_item(tok, ctx, limits, pool)?);
    }
    if items.is_empty() || (seen_slash && alt.is_empty()) {
        return None;
    }
    Some(Content::Items { items, alt })
}

fn parse_content_item(
    tok: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<ContentItem> {
    if is_quoted_css_string(tok) {
        let text = crate::syntax::unescape_css(&tok[1..tok.len() - 1]).into_owned();
        return Some(ContentItem::Text(text));
    }
    for (keyword, item) in [
        ("open-quote", ContentItem::OpenQuote),
        ("close-quote", ContentItem::CloseQuote),
        ("no-open-quote", ContentItem::NoOpenQuote),
        ("no-close-quote", ContentItem::NoCloseQuote),
    ] {
        if crate::ascii::eq_ci(tok, keyword) {
            return Some(item);
        }
    }
    if tok.len() > 8 && tok.as_bytes()[..8].eq_ignore_ascii_case(b"counter(") {
        return parse_counter_item(tok, false, limits);
    }
    if tok.len() > 9 && tok.as_bytes()[..9].eq_ignore_ascii_case(b"counters(") {
        return parse_counter_item(tok, true, limits);
    }
    if crate::ascii::eq_ci(tok, "none") {
        return None;
    }
    let mut images =
        crate::computed::bg_filters::parse_background_images(tok, ctx, false, limits, pool)?;
    if images.len() != 1 {
        return None;
    }
    Some(match images.remove(0) {
        crate::computed::bg_filters::BgImage::Url(url) => ContentItem::Url(url),
        image => ContentItem::Image(crate::computed::serialize::fmt_bg_image(
            &image,
            ctx.current_color,
            pool,
        )),
    })
}

fn parse_counter_item(tok: &str, multi: bool, limits: &StyleLimits) -> Option<ContentItem> {
    if !is_valid_counter_fn(tok, multi, limits) {
        return None;
    }
    let prefix_len = if multi { 9 } else { 8 };
    let inner = tok
        .strip_suffix(')')
        .and_then(|rest| rest.get(prefix_len..))?;
    let cleaned = strip_comments(inner);
    let parts = split_tokens(&cleaned, Sep::Comma, limits, true)?;
    let name = crate::syntax::unescape_css(parts.first()?.trim_ascii()).into_owned();
    let style_index = if multi { 2 } else { 1 };
    let style = parts
        .get(style_index)
        .map_or_else(|| "decimal".to_owned(), |part| parse_counter_style(part));
    if !multi {
        return Some(ContentItem::Counter { name, style });
    }
    let separator_token = parts.get(1)?.trim_ascii();
    if !is_quoted_css_string(separator_token) {
        return None;
    }
    let separator =
        crate::syntax::unescape_css(&separator_token[1..separator_token.len() - 1]).into_owned();
    Some(ContentItem::Counters {
        name,
        separator,
        style,
    })
}

fn parse_counter_style(part: &str) -> String {
    let trimmed = part.trim_ascii();
    if strip_prefix_ci(trimmed, "symbols(").is_some() && trimmed.ends_with(')') {
        let normalized = without_symbolic(trimmed);
        let mut out = String::with_capacity(normalized.len());
        write_token_strings(&normalized, &mut out);
        return out;
    }
    crate::syntax::unescape_css(trimmed).into_owned()
}

/// Drops the default `symbolic` type from a symbols() counter style.
fn without_symbolic(part: &str) -> String {
    strip_prefix_ci(part, "symbols(")
        .and_then(|inner| strip_prefix_ci(inner.trim_ascii_start(), "symbolic"))
        .map_or_else(
            || part.to_owned(),
            |rest| format!("symbols({}", rest.trim_ascii_start()),
        )
}

/// Copy token text as written, escaping controls only inside its quoted strings.
fn write_token_strings(tok: &str, out: &mut String) {
    let limits = StyleLimits::default();
    with_tokens(tok, &limits, |tokens| {
        let mut pos = 0usize;
        for token in tokens {
            if token.kind != TokenKind::String {
                continue;
            }
            let (start, end) = (token.span.start as usize, token.span.end as usize);
            out.push_str(&tok[pos..start]);
            let raw = &tok[start..end];
            if is_quoted_css_string(raw) {
                let decoded = crate::syntax::unescape_css(trim_ascii_quotes(raw));
                serialize_string(&decoded, out);
            } else {
                out.push_str(raw);
            }
            pos = end;
        }
        out.push_str(&tok[pos..]);
    });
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

#[inline(never)]
pub(super) fn parse_float(v: &str) -> Option<FloatSide> {
    let trimmed = v.trim_ascii();
    if let Some(start) = inline_side(trimmed) {
        return Some(if start {
            FloatSide::InlineStart
        } else {
            FloatSide::InlineEnd
        });
    }
    parse_float_physical(trimmed)
}

#[inline(never)]
pub(super) fn parse_clear(v: &str) -> Option<ClearSide> {
    let trimmed = v.trim_ascii();
    if let Some(start) = inline_side(trimmed) {
        return Some(if start {
            ClearSide::InlineStart
        } else {
            ClearSide::InlineEnd
        });
    }
    parse_clear_physical(trimmed)
}
const TEXT_ALIGN_ALIASES: &[(&str, TextAlign)] = &[("-webkit-auto", TextAlign::Start)];
const TEXT_ALIGN_KEYWORDS: &[(&str, TextAlign)] = &[
    ("start", TextAlign::Start),
    ("end", TextAlign::End),
    ("left", TextAlign::Left),
    ("right", TextAlign::Right),
    ("center", TextAlign::Center),
    ("justify", TextAlign::Justify),
    ("-webkit-center", TextAlign::WebkitCenter),
    ("-webkit-left", TextAlign::WebkitLeft),
    ("-webkit-right", TextAlign::WebkitRight),
];
pub(crate) fn parse_text_align_keyword(v: &str) -> Option<TextAlign> {
    find_str(TEXT_ALIGN_KEYWORDS, v.trim_ascii())
}

pub(super) fn is_internal_center(v: &str) -> bool {
    let trimmed = v.trim_ascii();
    crate::ascii::eq_ci(trimmed, "-moz-center-or-inherit")
        || crate::ascii::eq_ci(trimmed, "-internal-center")
}

pub(super) fn is_match_parent(v: &str) -> bool {
    crate::ascii::eq_ci(v.trim_ascii(), "-webkit-match-parent")
}

#[inline(never)]
pub(super) fn parse_text_align(v: &str) -> Option<TextAlign> {
    let trimmed = v.trim_ascii();
    find_str(TEXT_ALIGN_ALIASES, trimmed).or_else(|| parse_text_align_keyword(trimmed))
}
pub(crate) fn parse_writing_mode(v: &str) -> Option<WritingMode> {
    let trimmed = v.trim_ascii();
    const KEYWORDS: &[WritingMode] = &[
        WritingMode::HorizontalTb,
        WritingMode::VerticalRl,
        WritingMode::VerticalLr,
        WritingMode::SidewaysRl,
        WritingMode::SidewaysLr,
    ];
    find_ci(KEYWORDS, WritingMode::as_str, trimmed).or_else(|| {
        const LEGACY: &[(&str, WritingMode)] = &[
            ("lr-tb", WritingMode::HorizontalTb),
            ("rl-tb", WritingMode::HorizontalTb),
            ("lr", WritingMode::HorizontalTb),
            ("rl", WritingMode::HorizontalTb),
            ("tb-rl", WritingMode::VerticalRl),
            ("tb", WritingMode::VerticalRl),
        ];
        find_str(LEGACY, trimmed)
    })
}

pub(crate) fn parse_webkit_writing_mode(v: &str) -> Option<WritingMode> {
    const KEYWORDS: &[WritingMode] = &[
        WritingMode::HorizontalTb,
        WritingMode::VerticalRl,
        WritingMode::VerticalLr,
    ];
    find_ci(KEYWORDS, WritingMode::as_str, v.trim_ascii())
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
    let cleaned = strip_comments(trimmed);
    let trimmed = cleaned.trim_ascii();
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
    let cleaned = strip_comments(v);
    for word in cleaned.trim_ascii().split_ascii_whitespace() {
        count += 1;
        let flag = if crate::ascii::eq_ci(word, "wrap") {
            &mut wrap
        } else if crate::ascii::eq_ci(word, "wrap-reverse") {
            &mut reverse
        } else if crate::ascii::eq_ci(word, "balance") {
            &mut balance
        } else if crate::ascii::eq_ci(word, "nowrap") {
            &mut nowrap
        } else {
            return None;
        };
        if *flag {
            return None;
        }
        *flag = true;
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
    let n = super::parse_positive_count(v, ctx, limits, i32::MAX as u32)?;
    u32::try_from(n).ok()
}

/// Color-scheme flag bits plus the identifier list Chrome keeps as the computed value.
#[derive(Debug, PartialEq)]
pub(super) struct ColorSchemeValue {
    pub bits: u8,
    pub names: Vec<String>,
}

#[inline(never)]
pub(super) fn parse_color_scheme(v: &str) -> Option<ColorSchemeValue> {
    let cleaned = strip_comments(v);
    let trimmed = cleaned.trim_ascii();
    let limits = StyleLimits::default();
    let mut names: Vec<String> = Vec::new();
    let mut bits = 0u8;
    let (mut only, mut normal, mut trailing_only) = (false, false, false);
    with_tokens(trimmed, &limits, |tokens| {
        for token in tokens {
            match token.kind {
                TokenKind::Whitespace | TokenKind::Eof => {}
                TokenKind::Ident => {
                    if trailing_only {
                        return None;
                    }
                    let raw = token.span.slice(trimmed);
                    let word = crate::syntax::unescape_css(raw);
                    if crate::ascii::eq_ci(&word, "only") {
                        if only {
                            return None;
                        }
                        only = true;
                        trailing_only = !names.is_empty();
                    } else if crate::ascii::eq_ci(&word, "normal") {
                        if normal || only || !names.is_empty() {
                            return None;
                        }
                        normal = true;
                    } else if crate::ascii::eq_ci(&word, "default")
                        || parse_css_wide(&word).is_some()
                    {
                        return None;
                    } else {
                        push_color_scheme_name(&mut names, &mut bits, &word);
                    }
                }
                _ => return None,
            }
        }
        Some(())
    })?;
    if normal {
        return (names.is_empty() && !only).then_some(ColorSchemeValue { bits: 0, names });
    }
    if names.is_empty() {
        return None;
    }
    if only {
        bits |= COLOR_SCHEME_ONLY;
        names.push("only".to_owned());
    }
    Some(ColorSchemeValue { bits, names })
}

fn push_color_scheme_name(names: &mut Vec<String>, bits: &mut u8, word: &str) {
    const KEYWORDS: [(&str, u8); 2] = [("light", COLOR_SCHEME_LIGHT), ("dark", COLOR_SCHEME_DARK)];
    for &(name, bit) in &KEYWORDS {
        if crate::ascii::eq_ci(word, name) {
            *bits |= bit;
            names.push(name.to_owned());
            return;
        }
    }
    if crate::ascii::eq_ci(word, "none") {
        *bits |= COLOR_SCHEME_NONE;
    }
    names.push(word.to_owned());
}

pub(crate) const ALIAS_NONE: u32 = 0;
pub(crate) const ALIAS_WEBKIT_WRITING_MODE: u32 = 1;
pub(crate) const ALIAS_WEBKIT_BACKGROUND_CLIP: u32 = 2;
pub(crate) const ALIAS_WEBKIT_BACKGROUND_ORIGIN: u32 = 3;
pub(crate) const ALIAS_WEBKIT_MASK_COMPOSITE: u32 = 4;

/// The `d` attribute holds bare path data, which the CSS property takes as a string.
pub(crate) const ALIAS_PATH_ATTR: u32 = 5;
pub(crate) const ALIAS_WEBKIT_LINE_BREAK: u32 = 6;
pub(crate) const ALIAS_WEBKIT_MASK_CLIP: u32 = 7;
pub(crate) const ALIAS_WEBKIT_MASK_ORIGIN: u32 = 8;
pub(crate) const ALIAS_WEBKIT_BACKGROUND_SIZE: u32 = 9;

/// The grammar of a presentational hint; like `alias_kind`, for attribute values.
pub(crate) fn hint_alias(prop: PropertyId) -> u32 {
    if prop == PropertyId::D {
        ALIAS_PATH_ATTR
    } else {
        ALIAS_NONE
    }
}

pub(crate) fn alias_kind(name: &str) -> u32 {
    if crate::ascii::eq_ci(name, "-webkit-writing-mode") {
        ALIAS_WEBKIT_WRITING_MODE
    } else if crate::ascii::eq_ci(name, "-webkit-background-clip") {
        ALIAS_WEBKIT_BACKGROUND_CLIP
    } else if crate::ascii::eq_ci(name, "-webkit-background-origin") {
        ALIAS_WEBKIT_BACKGROUND_ORIGIN
    } else if crate::ascii::eq_ci(name, "-webkit-mask-composite") {
        ALIAS_WEBKIT_MASK_COMPOSITE
    } else if crate::ascii::eq_ci(name, "-webkit-background-size") {
        ALIAS_WEBKIT_BACKGROUND_SIZE
    } else if crate::ascii::eq_ci(name, "-webkit-line-break") {
        ALIAS_WEBKIT_LINE_BREAK
    } else if crate::ascii::eq_ci(name, "-webkit-mask-clip") {
        ALIAS_WEBKIT_MASK_CLIP
    } else if crate::ascii::eq_ci(name, "-webkit-mask-origin") {
        ALIAS_WEBKIT_MASK_ORIGIN
    } else {
        ALIAS_NONE
    }
}

pub(crate) fn ext_syntax_for(
    prop: PropertyId,
    alias: u32,
) -> Option<&'static crate::properties::ext::Syntax> {
    match (prop, alias) {
        (PropertyId::BackgroundClip, ALIAS_WEBKIT_BACKGROUND_CLIP) => {
            Some(&crate::properties::ext::backgrounds::WEBKIT_BACKGROUND_CLIP)
        }
        (PropertyId::BackgroundOrigin, ALIAS_WEBKIT_BACKGROUND_ORIGIN) => {
            Some(&crate::properties::ext::backgrounds::WEBKIT_BACKGROUND_ORIGIN)
        }
        (PropertyId::MaskComposite, ALIAS_WEBKIT_MASK_COMPOSITE) => {
            Some(&crate::properties::ext::backgrounds::WEBKIT_MASK_COMPOSITE)
        }
        (PropertyId::BackgroundSize, ALIAS_WEBKIT_BACKGROUND_SIZE) => {
            Some(&crate::properties::ext::backgrounds::WEBKIT_BACKGROUND_SIZE)
        }
        (PropertyId::MaskClip, ALIAS_WEBKIT_MASK_CLIP) => {
            Some(&crate::properties::ext::backgrounds::WEBKIT_MASK_CLIP)
        }
        (PropertyId::MaskOrigin, ALIAS_WEBKIT_MASK_ORIGIN) => {
            Some(&crate::properties::ext::backgrounds::WEBKIT_MASK_ORIGIN)
        }
        _ => None,
    }
}

pub(crate) const CONTAINER_TYPE_SCROLL_STATE: u8 = 4;
pub(crate) const CONTAINER_TYPE_ANCHORED: u8 = 8;

pub(super) fn parse_container_type(v: &str) -> Option<u8> {
    let trimmed = v.trim_ascii();
    if crate::ascii::eq_ci(trimmed, "normal") {
        return Some(CONTAINER_TYPE_NORMAL);
    }
    let mut kind = 0u8;
    for word in trimmed.split_ascii_whitespace() {
        let bit = if crate::ascii::eq_ci(word, "inline-size") {
            if kind & (CONTAINER_TYPE_INLINE_SIZE | CONTAINER_TYPE_SIZE) != 0 {
                return None;
            }
            CONTAINER_TYPE_INLINE_SIZE
        } else if crate::ascii::eq_ci(word, "size") {
            if kind & (CONTAINER_TYPE_INLINE_SIZE | CONTAINER_TYPE_SIZE) != 0 {
                return None;
            }
            CONTAINER_TYPE_SIZE
        } else if crate::ascii::eq_ci(word, "scroll-state") {
            CONTAINER_TYPE_SCROLL_STATE
        } else if crate::ascii::eq_ci(word, "anchored") {
            CONTAINER_TYPE_ANCHORED
        } else {
            return None;
        };
        if kind & bit != 0 {
            return None;
        }
        kind |= bit;
    }
    (kind != CONTAINER_TYPE_NORMAL).then_some(kind)
}

#[inline(never)]
pub(super) fn parse_container_name(v: &str) -> Option<Vec<String>> {
    const RESERVED: [&str; 5] = ["none", "and", "not", "or", "default"];
    let trimmed = v.trim_ascii();
    let limits = StyleLimits::default();
    let names = with_tokens(trimmed, &limits, |tokens| {
        let mut names = Vec::new();
        for token in tokens {
            match token.kind {
                TokenKind::Whitespace | TokenKind::Eof => {}
                TokenKind::Ident => {
                    let raw = token.span.slice(trimmed);
                    names.push(crate::syntax::unescape_css(raw).into_owned());
                }
                _ => return None,
            }
        }
        Some(names)
    })?;
    if names.len() == 1 && crate::ascii::eq_ci(&names[0], "none") {
        return Some(Vec::new());
    }
    if names.is_empty()
        || names
            .iter()
            .any(|name| parse_css_wide(name).is_some() || crate::ascii::eq_ci_any(name, &RESERVED))
    {
        return None;
    }
    Some(names)
}

const ALIGN_COMPILE_KEYWORDS: &[(&str, AlignValue)] = &[
    ("normal", AlignValue::Normal),
    ("auto", AlignValue::Auto),
    ("baseline", AlignValue::Baseline),
    ("stretch", AlignValue::Stretch),
    ("start", AlignValue::Start),
    ("end", AlignValue::End),
    ("flex-start", AlignValue::FlexStart),
    ("flex-end", AlignValue::FlexEnd),
    ("self-start", AlignValue::SelfStart),
    ("self-end", AlignValue::SelfEnd),
    ("center", AlignValue::Center),
    ("right", AlignValue::Right),
    ("space-between", AlignValue::SpaceBetween),
    ("space-around", AlignValue::SpaceAround),
    ("space-evenly", AlignValue::SpaceEvenly),
    ("flow-start", AlignValue::FlexStart),
    ("flow-end", AlignValue::FlexEnd),
];
const ALIGN_CONTENT_MASK: u32 = 0x1e4fd;
const JUSTIFY_CONTENT_MASK: u32 = 0x1fcf9;
const ALIGN_ITEMS_MASK: u32 = 0x187fd;
const ALIGN_SELF_MASK: u32 = 0x187ff;
const JUSTIFY_ITEMS_MASK: u32 = 0x18ffd;
const JUSTIFY_SELF_MASK: u32 = 0x18fff;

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
    let cleaned = strip_comments(v);
    let trimmed = cleaned.trim_ascii();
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
    if eq_words_ci("last baseline", trimmed) {
        return Some(AlignValue::LastBaseline);
    }
    None
}

const ALIGN_KEYWORD_ALIASES: &[(&str, AlignValue)] = &[
    ("flex-start", AlignValue::FlexStart),
    ("flex-end", AlignValue::FlexEnd),
];
fn parse_content_position(word: &str, inline: bool) -> Option<AlignValue> {
    const CONTENT: &[AlignValue] = &[
        AlignValue::Start,
        AlignValue::End,
        AlignValue::FlexStart,
        AlignValue::FlexEnd,
        AlignValue::Center,
    ];
    const INLINE: &[AlignValue] = &[AlignValue::Left, AlignValue::Right];
    if let Some(found) = find_ci(CONTENT, AlignValue::as_str, word) {
        return Some(found);
    }
    if let Some(found) = find_str(ALIGN_KEYWORD_ALIASES, word) {
        return Some(found);
    }
    if inline {
        return find_ci(INLINE, AlignValue::as_str, word);
    }
    None
}

fn parse_self_position(word: &str, inline: bool) -> Option<AlignValue> {
    const SELF: &[AlignValue] = &[AlignValue::SelfStart, AlignValue::SelfEnd];
    parse_content_position(word, inline).or_else(|| find_ci(SELF, AlignValue::as_str, word))
}

fn with_safety(value: AlignValue, safe: bool) -> AlignValue {
    use AlignValue::*;
    let (safe_value, unsafe_value) = match value {
        Start => (SafeStart, UnsafeStart),
        End => (SafeEnd, UnsafeEnd),
        FlexStart => (SafeFlexStart, UnsafeFlexStart),
        FlexEnd => (SafeFlexEnd, UnsafeFlexEnd),
        SelfStart => (SafeSelfStart, UnsafeSelfStart),
        SelfEnd => (SafeSelfEnd, UnsafeSelfEnd),
        Left => (SafeLeft, UnsafeLeft),
        Right => (SafeRight, UnsafeRight),
        Center => (SafeCenter, UnsafeCenter),
        _ => return value,
    };
    if safe {
        safe_value
    } else {
        unsafe_value
    }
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
    let safe = if crate::ascii::eq_ci(first, "safe") {
        true
    } else if crate::ascii::eq_ci(first, "unsafe") {
        false
    } else {
        return None;
    };
    position(second, inline).map(|value| with_safety(value, safe))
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
    parse_overflow_position(trimmed, inline, |word, inline| {
        if crate::ascii::eq_ci(word, "anchor-center") {
            return Some(AlignValue::AnchorCenter);
        }
        parse_self_position(word, inline)
    })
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
        let safe = first.is_some_and(|w| crate::ascii::eq_ci(w, "safe"));
        return parse_self_position(rest, true).map(|value| with_safety(value, safe));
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
pub(super) fn parse_list_style_type(
    v: &str,
    pool: &mut StylePool,
) -> Option<(ListStyleType, crate::atom::AtomId)> {
    let trimmed = v.trim_ascii();
    if let Some(found) = parse_list_style_keyword(trimmed) {
        return Some((found, crate::atom::AtomId::EMPTY));
    }
    if crate::ascii::eq_ci(trimmed, "lower-latin") {
        return Some((ListStyleType::LowerAlpha, pool.intern_atom("lower-latin")));
    }
    if crate::ascii::eq_ci(trimmed, "upper-latin") {
        return Some((ListStyleType::UpperAlpha, pool.intern_atom("upper-latin")));
    }
    let mut name = String::new();
    if let Some(text) = parse_string_text(trimmed) {
        serialize_string(&text, &mut name);
    } else if is_valid_counter_ident(trimmed) {
        serialize_identifier(&crate::syntax::unescape_css(trimmed), &mut name);
    } else if is_valid_counter_style(trimmed) {
        name.push_str(trimmed);
    } else {
        return None;
    }
    Some((ListStyleType::Other, pool.intern_atom(&name)))
}

const FONT_SIZE_KEYWORDS: &[(&str, [f32; 2])] = &[
    ("xx-small", [9.0, 9.0]),
    ("x-small", [10.0, 10.0]),
    ("small", [13.0, 12.0]),
    ("medium", [16.0, 13.0]),
    ("large", [18.0, 16.0]),
    ("x-large", [24.0, 20.0]),
    ("xx-large", [32.0, 26.0]),
    ("xxx-large", [48.0, 39.0]),
];

pub(super) fn font_size_keyword(trimmed: &str) -> Option<u8> {
    if let Some(index) = find_str_index(FONT_SIZE_KEYWORDS, trimmed) {
        return u8::try_from(index).ok();
    }
    if crate::ascii::eq_ci(trimmed, "-webkit-xxx-large") {
        return find_str_index(FONT_SIZE_KEYWORDS, "xxx-large")
            .and_then(|index| u8::try_from(index).ok());
    }
    None
}

pub(super) fn font_size_keyword_px(index: u8, monospace: bool) -> f32 {
    let (_, px) = FONT_SIZE_KEYWORDS[usize::from(index)];
    px[usize::from(monospace)]
}

pub(super) fn font_size_keeps_keyword(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let em = bytes.len() > 2 && bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"em");
    let rem = bytes.len() > 3 && (bytes[bytes.len() - 3] | 0x20) == b'r';
    (em && !rem)
        || trimmed.ends_with('%')
        || crate::ascii::eq_ci_any(trimmed, &["smaller", "larger"])
}

pub(super) fn font_size_uses_keyword_floor(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let suffix = |unit: &[u8]| {
        let start = bytes.len().checked_sub(unit.len());
        let Some(start) = start.filter(|&start| start > 0) else {
            return false;
        };
        bytes[start..].eq_ignore_ascii_case(unit) && matches!(bytes[start - 1], b'0'..=b'9' | b'.')
    };
    suffix(b"ex") || suffix(b"ch") || suffix(b"cap") || suffix(b"ic")
}

#[inline(never)]
pub(super) fn parse_font_size(
    v: &str,
    parent_px: f32,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<f32> {
    let trimmed = v.trim_ascii();
    let is_math = trimmed.contains('(');
    let value = if let Some(index) = font_size_keyword(trimmed) {
        font_size_keyword_px(index, false) * ctx.zoom
    } else if crate::ascii::eq_ci(trimmed, "smaller") {
        parent_px / 1.2
    } else if crate::ascii::eq_ci(trimmed, "larger") {
        parent_px * 1.2
    } else if crate::ascii::eq_ci(trimmed, "math") {
        parent_px
    } else {
        let local = EvalContext {
            font_size: parent_px,
            ..*ctx
        };
        match parse_length_or_pct_tree(trimmed, &local, limits)? {
            CalcLength::Px(px) => px,
            CalcLength::Pct(pct) => parent_px * (pct / 100.0),
            CalcLength::Calc { px, pct } => px + parent_px * pct / 100.0,
            CalcLength::Expr(node) => node.resolve(parent_px, 0.0),
        }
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
    let num = crate::values::calc::parse_css_number(text)?;
    Some(crate::values::calc::normalize_number(num) as f32)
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

pub fn generic_family(name: &str) -> Option<GenericFamily> {
    const GENERICS: [GenericFamily; 7] = [
        GenericFamily::Serif,
        GenericFamily::SansSerif,
        GenericFamily::Monospace,
        GenericFamily::Cursive,
        GenericFamily::Fantasy,
        GenericFamily::SystemUi,
        GenericFamily::Emoji,
    ];
    find_ci(&GENERICS, GenericFamily::as_str, name)
}

fn trim_ascii_quotes(text: &str) -> &str {
    let bytes = text.as_bytes();
    let (Some(&first), Some(&last)) = (bytes.first(), bytes.last()) else {
        return text;
    };
    if bytes.len() >= 2 && first == last && matches!(first, b'"' | b'\'') {
        text.get(1..bytes.len() - 1).unwrap_or(text)
    } else {
        text
    }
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
fn is_forbidden_family_keyword(tok: &str) -> bool {
    is_css_wide_word(tok) || crate::ascii::eq_ci(tok, "default")
}

fn push_family(families: &mut Vec<String>, name: String) {
    if families.capacity() == 0 {
        families.reserve_exact(1);
    }
    families.push(name);
}

/// Generic family keywords that cannot start a multi-word family name.
fn is_generic_family_word(word: &str) -> bool {
    matches!(generic_family(word), Some(family) if family != GenericFamily::Emoji)
        || crate::ascii::eq_ci(word, "math")
}

/// Canonical CSS text of one named family: bare identifiers, or else a quoted string.
fn canonical_family_name(name: &str) -> String {
    let reserved = is_forbidden_family_keyword(name)
        || generic_family(name).is_some()
        || name.starts_with("--")
        || (name.contains(' ') && name.split(' ').all(is_generic_family_word));
    if !reserved && name.split(' ').all(is_valid_family_ident) {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len() + 2);
    serialize_string(name, &mut out);
    out
}

/// Decoded identifiers of an unquoted family name, or `None` for any other token.
fn family_words(part: &str) -> Option<Vec<Cow<'_, str>>> {
    if !part.contains('\\') {
        let words = part.split_ascii_whitespace();
        return words
            .map(|word| is_valid_family_ident(word).then_some(Cow::Borrowed(word)))
            .collect();
    }
    with_tokens(part, &StyleLimits::default(), |tokens| {
        tokens
            .iter()
            .filter(|token| !matches!(token.kind, TokenKind::Whitespace | TokenKind::Eof))
            .map(|token| {
                let text = token.span.slice(part);
                (token.kind == TokenKind::Ident).then(|| crate::syntax::unescape_css(text))
            })
            .collect()
    })
}

/// Raw family name of a stored entry, without quotes or escapes.
pub fn family_name(entry: &str) -> Cow<'_, str> {
    if is_quoted_css_string(entry) {
        return crate::syntax::unescape_css(trim_ascii_quotes(entry));
    }
    crate::syntax::unescape_css(entry)
}

#[inline(never)]
pub(super) fn parse_font_family(v: &str) -> Option<(Vec<String>, GenericFamily, bool)> {
    let cleaned = strip_comments(v);
    let trimmed = cleaned.trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(generic) = generic_family(trimmed) {
        return Some((Vec::new(), generic, true));
    }
    let limits = StyleLimits::default();
    let parts = split_tokens(trimmed, Sep::Comma, &limits, true)?;
    let mut families = Vec::new();
    let mut generic: Option<GenericFamily> = None;
    for raw_part in parts.iter() {
        let part = raw_part.trim_ascii();
        if part.is_empty() {
            return None;
        }
        if is_quoted_css_string(part) {
            let decoded = crate::syntax::unescape_css(trim_ascii_quotes(part));
            push_family(&mut families, canonical_family_name(&decoded));
            continue;
        }
        if part.starts_with("-webkit-") && part.contains('(') && part.ends_with(')') {
            push_family(&mut families, canonical_family_name(part));
            continue;
        }
        let words = family_words(part)?;
        if let [word] = words.as_slice() {
            if is_forbidden_family_keyword(word) {
                return None;
            }
            if let Some(family) = generic_family(word) {
                generic = generic.or(Some(family));
                push_family(&mut families, family.as_str().to_owned());
                continue;
            }
            if crate::ascii::eq_ci(word, "math") {
                push_family(&mut families, "math".to_owned());
                continue;
            }
        }
        if words
            .first()
            .is_some_and(|word| is_generic_family_word(word))
        {
            return None;
        }
        push_family(&mut families, canonical_family_name(&words.join(" ")));
    }
    let lone = families.len() == 1 && generic_family(&families[0]).is_some();
    Some((families, generic.unwrap_or(GenericFamily::Serif), lone))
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
    let resolved = parse_length_or_pct_tree(trimmed, &local, limits)?;
    let px = match resolved {
        CalcLength::Px(px) => px,
        CalcLength::Pct(pct) => (f64::from(font_size) * f64::from(pct) / 100.0) as f32,
        CalcLength::Calc { px, pct } => {
            let pct_px = (f64::from(font_size) * f64::from(pct) / 100.0 * 64.0).floor() / 64.0;
            (f64::from(px) + pct_px) as f32
        }
        CalcLength::Expr(node) => node.resolve(font_size, 0.0),
    };
    let px = crate::computed::types::clamp_length_px(px);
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
    super::has_flag(prop, super::PF_NEG_LENGTH)
}

pub(crate) fn allows_none_length_auto(prop: PropertyId) -> bool {
    super::has_flag(prop, super::PF_NONE_LEN_AUTO)
}

fn anchor_functions(prop: PropertyId) -> AnchorFunctions {
    let flags = super::PROP_FLAGS[prop as usize];
    AnchorFunctions {
        anchor: flags & super::PF_ANCHOR != 0,
        anchor_size: flags & super::PF_ANCHOR_SIZE != 0,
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
    let value = calc_length_to_length_pct(
        parse_length_or_pct_tree_with(trimmed, ctx, limits, anchors)?,
        pool,
        !negative_ok,
    )?;
    Some(match value {
        LengthPct::Px(px) => LengthPct::Px(clamp_length_value(px, negative_ok, is_math)?),
        LengthPct::Pct(pct) => LengthPct::Pct(clamp_length_value(pct, negative_ok, is_math)?),
        other => other,
    })
}

pub(crate) fn is_sizing_prop(prop: PropertyId) -> bool {
    super::has_flag(prop, super::PF_SIZING)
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
    let cleaned = strip_comments(v);
    let toks = split_tokens(cleaned.trim_ascii(), Sep::Whitespace, limits, false)?;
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
    if (crate::ascii::eq_ci(trimmed, "auto") && !allows_none_length_auto(prop))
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
        const PREFIXED: &[(&str, LengthPctAuto)] = &[
            ("-webkit-min-content", LengthPctAuto::MinContent),
            ("-webkit-max-content", LengthPctAuto::MaxContent),
            ("-webkit-fit-content", LengthPctAuto::FitContent),
            ("-webkit-fill-available", LengthPctAuto::Stretch),
        ];
        keyword = find_str(SIZING, trimmed);
        if keyword.is_none() && prop != PropertyId::FlexBasis {
            keyword = find_str(PREFIXED, trimmed);
        }
    }
    if keyword.is_none() && prop == PropertyId::FlexBasis && crate::ascii::eq_ci(trimmed, "content")
    {
        keyword = Some(LengthPctAuto::Content);
    }
    if let Some(value) = keyword {
        return Some(value);
    }
    if sizing && strip_ci_func(trimmed, "calc-size").is_some() {
        if let Some(node) = parse_calc_size_keyword(trimmed, ctx, limits) {
            let CalcNode::CalcSize { basis, .. } = &node else {
                return None;
            };
            let max_basis = matches!(prop, PropertyId::MaxWidth | PropertyId::MaxHeight);
            match basis {
                CalcSizeBasis::Keyword("auto") if max_basis => return None,
                CalcSizeBasis::Keyword("content") if prop != PropertyId::FlexBasis => {
                    return None;
                }
                _ => {}
            }
            return Some(LengthPctAuto::CalcSize(pool.intern_calc_expr(node)));
        }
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
    let px = parse_length_no_pct(v.trim_ascii(), ctx, limits)?;
    px.is_finite().then_some(px)
}

pub(super) fn parse_outline_offset(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<f32> {
    if crate::ascii::eq_ci(v.trim_ascii(), "inset") {
        return Some(crate::computed::OUTLINE_OFFSET_INSET);
    }
    parse_px(v, ctx, limits)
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
    Some(crate::values::calc::normalize_number(num) as f32)
}

#[inline(never)]
pub(super) fn parse_integer(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<i32> {
    let trimmed = v.trim_ascii();
    if let Some(value) = crate::cascade::rule_index::compiled_val::signed_int_clamped(trimmed) {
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
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'/' => return Some((rest.get(..i)?, rest.get(i + 1..)?)),
            b'(' => i = skip_balanced(bytes, i, bytes.len(), b'('),
            b'"' | b'\'' | b'\\' => {
                i = skip_opaque(bytes, i, bytes.len()).unwrap_or(i + 1);
            }
            _ => i += 1,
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
    let cleaned = strip_comments(v);
    let trimmed = cleaned.trim_ascii();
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
        if auto {
            return None;
        }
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

#[inline(never)]
pub(super) fn parse_corner_radius(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
    prop: PropertyId,
) -> Option<CornerRadius> {
    let cleaned = strip_comments(v);
    let parts = split_tokens(cleaned.trim_ascii(), Sep::Whitespace, limits, false)?;
    let (x_text, y_text) = match parts.as_slice() {
        [x] => (*x, *x),
        [x, y] => (*x, *y),
        _ => return None,
    };
    let x = parse_length_pct(x_text, ctx, limits, pool, prop)?;
    let y = if y_text == x_text {
        x
    } else {
        parse_length_pct(y_text, ctx, limits, pool, prop)?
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
    let cleaned = strip_comments(v);
    let trimmed = cleaned.trim_ascii();
    if crate::ascii::eq_ci(trimmed, "none") {
        return Some(0);
    }
    let mut flags = 0u8;
    let mut count = 0usize;
    for token in trimmed.split_ascii_whitespace() {
        count += 1;
        let bit = find_str(TEXT_DECORATION_BITS, token)?;
        if flags & bit != 0 {
            return None;
        }
        flags |= bit;
    }
    if flags & (16 | 32) != 0 && count != 1 {
        return None;
    }
    (flags != 0).then_some(flags)
}

/// Resolve a color value; `ColorRef::CURRENT` for `currentcolor`.
#[inline(never)]
pub(crate) fn resolve_color_ref(
    v: &str,
    dark_mode: bool,
    fallback_current: ColorRef,
    eval: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<ColorRef> {
    let spec = parse_specified_color(v, dark_mode, eval, limits)?;
    if matches!(&spec, SpecifiedColor::CurrentColor) {
        return Some(ColorRef::CURRENT);
    }
    let fallback = pool.color(fallback_current);
    let current = if spec.uses_current_color() {
        pool.note_current_color_pending();
        pool.color(eval.current_color)
    } else {
        Color::BLACK
    };
    let resolved = spec.resolve_with_palette(current, dark_mode, fallback, eval, limits);
    Some(pool.intern_color(resolved))
}

/// Resolve a color value with `currentcolor` as `current`.
#[inline(never)]
pub(crate) fn resolve_current_color(
    v: &str,
    dark_mode: bool,
    current: ColorRef,
    eval: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<ColorRef> {
    let spec = parse_specified_color(v, dark_mode, eval, limits)?;
    if matches!(&spec, SpecifiedColor::CurrentColor) {
        return Some(current);
    }
    let current_color = pool.color(current);
    let resolved = spec.resolve_with_palette(current_color, dark_mode, current_color, eval, limits);
    Some(pool.intern_color(resolved))
}

#[cfg(test)]
mod tests;
