// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Value parsers for cascade application: keywords, lengths, colors, and fonts.

#![forbid(unsafe_code)]

use std::borrow::Cow;

use crate::computed::{
    AlignValue, AspectRatio, BlendMode, BorderCollapse, BorderStyle, BoxSizing, CaptionSide,
    ClearSide, CornerRadius, Direction, DisplayMode, FlexDirection, FlexWrap, FloatSide, FontStyle,
    GapValue, GenericFamily, LengthPct, LengthPctAuto, LineBreakMode, LineHeightValue,
    ListStyleType, OutlineStyle, OverflowMode, OverflowWrap, PositionKind, ColorRef, StylePool,
    TabSize, TableLayoutMode, TextAlign, TextOrientation, TextWrapMode, TextWrapStyle, Visibility,
    WhiteSpaceCollapse, WordBreak, WritingMode, COLOR_SCHEME_DARK, COLOR_SCHEME_LIGHT,
    COLOR_SCHEME_NONE, COLOR_SCHEME_ONLY,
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
    (parse_display_keyword, DisplayMode, [None, Contents, Block, Inline, InlineBlock, Flex, InlineFlex, Grid, InlineGrid, Table, InlineTable, TableRowGroup, TableHeaderGroup, TableFooterGroup, TableRow, TableCell, TableColumn, TableColumnGroup, TableCaption, ListItem, FlowRoot, Ruby, BlockRuby, RubyBase, RubyBaseContainer, RubyText, RubyTextContainer]);
    (parse_position, PositionKind, [Static, Relative, Absolute, Fixed, Sticky]);
    (parse_float_physical, FloatSide, [None, Left, Right]);
    (parse_clear_physical, ClearSide, [None, Left, Right, Both]);
    (parse_box_sizing, BoxSizing, [ContentBox, BorderBox]);
    (parse_direction, Direction, [Ltr, Rtl]);
    (parse_white_space_collapse, WhiteSpaceCollapse, [Collapse, Preserve, PreserveBreaks, BreakSpaces, PreserveSpaces]);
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
        ("math", (DisplayMode::Inline, false)),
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
        (Out::Inline, In::FlowRoot) => Some(DisplayMode::InlineBlock),
        (Out::Inline, In::Math) => Some(DisplayMode::Inline),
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
pub(super) fn is_valid_content(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> bool {
    let trimmed = v.trim_ascii();
    if trimmed.is_empty() {
        return false;
    }
    if crate::ascii::eq_ci_any(trimmed, &["normal", "none"]) {
        return true;
    }
    let Some(mut input) = Input::new(trimmed, limits) else {
        return false;
    };
    let (mut before, mut after, mut seen_slash) = (0usize, 0usize, false);
    while let Some(component) = input.next_component() {
        if !component.is_closed() {
            return false;
        }
        let tok = component.text();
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
                && crate::computed::bg_filters::parse_background_images(
                    tok, ctx, false, limits, pool,
                )
                .is_some_and(|v| v.len() == 1));
        if !ok {
            return false;
        }
        before += 1;
    }
    before > 0 && (!seen_slash || after > 0)
}

fn has_content_control(text: &str) -> bool {
    text.bytes().any(|b| b.is_ascii_control())
}

fn counter_token_parts(tok: &str) -> Option<(bool, Vec<String>)> {
    let (multi, prefix_len) =
        if tok.len() > 9 && tok.as_bytes()[..9].eq_ignore_ascii_case(b"counters(") {
            (true, 9)
        } else if tok.len() > 8 && tok.as_bytes()[..8].eq_ignore_ascii_case(b"counter(") {
            (false, 8)
        } else {
            return None;
        };
    let inner = tok
        .strip_suffix(')')
        .and_then(|rest| rest.get(prefix_len..))?;
    let cleaned = strip_comments(inner);
    let limits = StyleLimits::default();
    let parts = split_tokens(&cleaned, Sep::Comma, &limits, true)?;
    if parts.iter().any(|part| part.trim_ascii().is_empty()) {
        return None;
    }
    let parts = parts
        .iter()
        .map(|part| without_symbolic(part.trim_ascii()))
        .collect();
    Some((multi, parts))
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

fn write_counter_token(tok: &str, out: &mut String) -> bool {
    let Some((multi, parts)) = counter_token_parts(tok) else {
        return false;
    };
    let style_index = if multi { 2 } else { 1 };
    out.push_str(if multi { "counters(" } else { "counter(" });
    let mut written = 0usize;
    for (index, part) in parts.iter().enumerate() {
        if index == style_index && crate::ascii::eq_ci(part, "decimal") {
            continue;
        }
        if written > 0 {
            out.push_str(", ");
        }
        written += 1;
        if is_quoted_css_string(part) {
            let decoded = crate::syntax::unescape_css(&part[1..part.len() - 1]);
            serialize_string(&decoded, out);
        } else if strip_prefix_ci(part, "symbols(").is_some() && part.ends_with(')') {
            write_token_strings(part, out);
        } else {
            let decoded = crate::syntax::unescape_css(part);
            serialize_identifier(&decoded, out);
        }
    }
    out.push(')');
    true
}

fn write_computed_counter(multi: bool, parts: &[String], out: &mut String) {
    let style_index = if multi { 2 } else { 1 };
    out.push_str(if multi { "counters(" } else { "counter(" });
    let mut written = 0usize;
    for (index, part) in parts.iter().enumerate() {
        if index == style_index && crate::ascii::eq_ci(part, "decimal") {
            continue;
        }
        if written > 0 {
            out.push_str(", ");
        }
        written += 1;
        out.push_str(part);
    }
    out.push(')');
}

fn write_controlled_token(tok: &str, out: &mut String) {
    if write_counter_token(tok, out) {
        return;
    }
    if let Some(url) = crate::computed::shapes::parse_url(tok) {
        out.push_str("url(");
        serialize_string(&url, out);
        out.push(')');
        return;
    }
    write_token_strings(tok, out);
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

/// Rewrite single-quoted and escaped CSS strings in a `content` list per CSSOM.
pub(super) fn serialize_content(input: &str) -> Cow<'_, str> {
    // Runs per generated box, so one byte loop also finds repeated spaces.
    let mut last = 0u8;
    let needs_rewrite = input.bytes().any(|byte| {
        let repeated = byte == b' ' && last == b' ';
        last = byte;
        repeated || matches!(byte, b'\'' | b'\\') || byte.is_ascii_control()
    });
    if !needs_rewrite {
        return Cow::Borrowed(input);
    }
    let limits = StyleLimits::default();
    let Some(mut cursor) = Input::new(input, &limits) else {
        return Cow::Borrowed(input);
    };
    let mut out = String::with_capacity(input.len() + 2);
    let mut first = true;
    while let Some(component) = cursor.next_component() {
        if !first {
            out.push(' ');
        }
        first = false;
        let tok = component.text();
        if is_quoted_css_string(tok) {
            let decoded = crate::syntax::unescape_css(&tok[1..tok.len() - 1]);
            serialize_string(&decoded, &mut out);
        } else if has_content_control(tok) {
            write_controlled_token(tok, &mut out);
        } else {
            out.push_str(tok);
        }
    }
    if out.as_str() == input {
        Cow::Borrowed(input)
    } else {
        Cow::Owned(out)
    }
}

/// Computed `content` text: `none` prints as `normal` and images resolve.
pub(super) fn content_computed(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> String {
    if crate::ascii::eq_ci_any(input, &["normal", "none"]) {
        return "normal".to_owned();
    }
    let Some(mut cursor) = Input::new(input, limits) else {
        return input.to_owned();
    };
    let mut out = String::with_capacity(input.len());
    let mut first = true;
    while let Some(component) = cursor.next_component() {
        if !first {
            out.push(' ');
        }
        first = false;
        let tok = component.text();
        if let Some((multi, parts)) = counter_token_parts(tok) {
            write_computed_counter(multi, &parts, &mut out);
            continue;
        }
        let image = if crate::ascii::eq_ci(tok, "none") {
            None
        } else {
            crate::computed::bg_filters::parse_background_images(tok, ctx, false, limits, pool)
                .and_then(|mut images| (images.len() == 1).then(|| images.remove(0)))
        };
        match image {
            Some(image) => out.push_str(&crate::computed::serialize::fmt_bg_image(
                &image,
                ctx.current_color,
                pool,
            )),
            None => out.push_str(tok),
        }
    }
    out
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
    if crate::ascii::eq_ci(trimmed, "anchor-center") {
        return Some(AlignValue::AnchorCenter);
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
    generic_family(word).is_some() || crate::ascii::eq_ci(word, "math")
}

/// Canonical CSS text of one named family: bare identifiers, or else a quoted string.
fn canonical_family_name(name: &str) -> String {
    let reserved = is_forbidden_family_keyword(name)
        || name.split(' ').all(|word| generic_family(word).is_some())
        || name.starts_with("--");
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
mod tests {
    use super::*;
    use crate::computed::types::MAX_LENGTH_PX;
    use crate::computed::Rgba8;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    use crate::limits::SandConfig;

    fn ctx() -> EvalContext {
        EvalContext::default()
    }

    fn limits() -> StyleLimits {
        StyleLimits::default()
    }

    fn resolve_styles(dom: &TestDom, sheets: &[&str]) -> crate::cascade::DocumentStyles {
        let media = DefaultMediaEnv::default();
        let config = SandConfig::default();
        crate::cascade::resolve_document(dom, &media, &DefaultFontMetrics, &config, sheets)
    }

    #[test]
    fn font_family_names_serialize_as_identifiers_or_strings() {
        for (input, expected) in [
            ("a  b", "a b"),
            ("inherit x", "inherit x"),
            ("\"a  b\"", "\"a  b\""),
            ("\"serif serif\"", "\"serif serif\""),
            ("a\\,b", "\"a,b\""),
            ("\\31 a", "\"1a\""),
            ("\"Foo Bar\"", "Foo Bar"),
            ("\"Arial\"", "Arial"),
            ("\"serif\"", "\"serif\""),
            ("--foo", "\"--foo\""),
            ("math", "math"),
            ("\"math\"", "math"),
            ("emoji monospace", "emoji monospace"),
            ("foo serif", "foo serif"),
            ("-webkit-foo", "-webkit-foo"),
        ] {
            let (names, _, _) = parse_font_family(input).expect(input);
            assert_eq!(names, [expected], "{input}");
        }
        for input in [
            "inherit",
            "1a",
            "a 1b",
            "a\\,b 1",
            "cursive normal",
            "math normal",
            "serif ui-rounded",
            "sans-serif ui-monospace",
            "system-ui ui-serif",
        ] {
            assert!(parse_font_family(input).is_none(), "{input}");
        }
        assert!(!is_valid_counter_ident("revert-rule"));
        assert!(!is_valid_counter_ident("revert"));
        assert!(is_valid_counter_ident("counter"));
    }

    #[test]
    fn font_family_preserves_escaped_and_inner_quotes() {
        let (names, _, _) = parse_font_family("\"foo\\\"\"").unwrap();
        assert_eq!(names, vec!["\"foo\\\"\""]);
        let (names, _, _) = parse_font_family("\"'Arial'\"").unwrap();
        assert_eq!(names, vec!["\"'Arial'\""]);
        let (names, _, _) = parse_font_family("\"Arial\"").unwrap();
        assert_eq!(names, vec!["Arial"]);
    }

    #[test]
    fn container_names_are_custom_identifiers_and_match_queries() {
        assert_eq!(parse_container_name("1px"), None);
        assert_eq!(parse_container_name("\\none"), Some(Vec::new()));
        assert_eq!(
            parse_container_name("\\61  b"),
            Some(vec!["a".to_owned(), "b".to_owned()])
        );
        assert_eq!(parse_container_name("\\31 a"), Some(vec!["1a".to_owned()]));
        assert_eq!(parse_container_name("a\\ b"), Some(vec!["a b".to_owned()]));
        assert_eq!(
            parse_container_name("a\\\0"),
            Some(vec!["a\u{FFFD}".to_owned()])
        );
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = dom.create_element("div");
        dom.set_attr(outer, "class", "outer");
        let inner = dom.create_element("div");
        dom.set_attr(inner, "class", "inner");
        let b = dom.create_element("b");
        dom.append_child(root, outer);
        dom.append_child(outer, inner);
        dom.append_child(inner, b);
        dom.set_container_size(outer, (800.0, 0.0));
        for (name, query) in [("\\61 b", "ab"), ("ab", "\\61 b"), ("a\\ b", "a\\ b")] {
            let sheet = format!(
                ".outer {{ container-type: inline-size; container-name: {name}; }} \
                 @container {query} (width > 700px) {{ .inner b {{ display: flex; }} }}"
            );
            let styles = resolve_styles(&dom, &[&sheet]);
            let style = styles.pool.get(styles.style_for(b.as_usize()));
            assert_eq!(style.display, DisplayMode::Flex, "{name} / {query}");
        }
    }

    #[test]
    fn text_orientation_aliases_sideways_right() {
        assert_eq!(
            parse_text_orientation("sideways-right"),
            Some(TextOrientation::Sideways)
        );
        assert_eq!(
            parse_text_orientation("SIDEWAYS-RIGHT"),
            Some(TextOrientation::Sideways)
        );
        assert_eq!(
            parse_text_orientation("sideways"),
            Some(TextOrientation::Sideways)
        );
        assert_eq!(
            parse_text_orientation("upright"),
            Some(TextOrientation::Upright)
        );
        assert_eq!(parse_text_orientation("sideways-left"), None);
        assert_eq!(parse_font_size("math", 20.0, &ctx(), &limits()), Some(20.0));
        assert_eq!(parse_font_size("math", 16.0, &ctx(), &limits()), Some(16.0));
        assert_eq!(parse_font_size("math 10px", 16.0, &ctx(), &limits()), None);
    }

    #[test]
    fn writing_mode_accepts_legacy_and_webkit_rejects_sideways() {
        assert_eq!(parse_writing_mode("lr-tb"), Some(WritingMode::HorizontalTb));
        assert_eq!(parse_writing_mode("rl-tb"), Some(WritingMode::HorizontalTb));
        assert_eq!(parse_writing_mode("lr"), Some(WritingMode::HorizontalTb));
        assert_eq!(parse_writing_mode("tb-rl"), Some(WritingMode::VerticalRl));
        assert_eq!(parse_writing_mode("tb"), Some(WritingMode::VerticalRl));
        assert_eq!(parse_writing_mode("tb-lr"), None);
        assert_eq!(
            parse_writing_mode("sideways-rl"),
            Some(WritingMode::SidewaysRl)
        );
        assert_eq!(
            parse_webkit_writing_mode("vertical-rl"),
            Some(WritingMode::VerticalRl)
        );
        assert_eq!(parse_webkit_writing_mode("sideways-rl"), None);
        assert_eq!(parse_webkit_writing_mode("lr-tb"), None);
        let kinds = [
            ("-webkit-writing-mode", ALIAS_WEBKIT_WRITING_MODE),
            ("-webkit-background-clip", ALIAS_WEBKIT_BACKGROUND_CLIP),
            ("-webkit-background-origin", ALIAS_WEBKIT_BACKGROUND_ORIGIN),
            ("-webkit-background-size", ALIAS_WEBKIT_BACKGROUND_SIZE),
            ("-webkit-mask-composite", ALIAS_WEBKIT_MASK_COMPOSITE),
            ("-webkit-mask-clip", ALIAS_WEBKIT_MASK_CLIP),
            ("-webkit-mask-origin", ALIAS_WEBKIT_MASK_ORIGIN),
            ("-webkit-line-break", ALIAS_WEBKIT_LINE_BREAK),
        ];
        let mut seen = std::collections::HashSet::from([ALIAS_NONE, ALIAS_PATH_ATTR]);
        for (name, kind) in kinds {
            assert_eq!(alias_kind(name), kind, "{name}");
            assert!(seen.insert(kind), "{name} shares its number");
        }
        assert_eq!(
            parse_webkit_line_break("after-white-space"),
            Some(LineBreakMode::AfterWhiteSpace)
        );
        assert_eq!(
            parse_webkit_line_break("strict"),
            Some(LineBreakMode::Strict)
        );
        assert_eq!(parse_webkit_line_break("anywhere"), None);
    }

    #[test]
    fn container_type_accepts_scroll_state_and_rejects_conflicts() {
        assert_eq!(parse_container_type("normal"), Some(0));
        assert_eq!(parse_container_type("size"), Some(2));
        assert_eq!(parse_container_type("inline-size"), Some(1));
        assert_eq!(parse_container_type("scroll-state"), Some(4));
        assert_eq!(parse_container_type("size scroll-state"), Some(6));
        assert_eq!(parse_container_type("scroll-state size"), Some(6));
        assert_eq!(parse_container_type("inline-size scroll-state"), Some(5));
        assert_eq!(parse_container_type("scroll-state inline-size"), Some(5));
        assert_eq!(parse_container_type("size inline-size"), None);
        assert_eq!(parse_container_type("scroll-state scroll-state"), None);
        assert_eq!(parse_container_type("normal size"), None);
        assert_eq!(parse_container_type(""), None);
    }

    #[test]
    fn font_family_and_container_name_lists_keep_names_above_the_old_cap() {
        let count = 1025;
        let over = vec!["a"; count].join(",");
        let (families, _, _) = parse_font_family(&over).expect("many families");
        assert_eq!(families.len(), count);
        let names_over = vec!["a"; count].join(" ");
        let names = parse_container_name(&names_over).expect("many names");
        assert_eq!(names.len(), count);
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
    fn line_height_stays_finite() {
        let (c, l) = (ctx(), limits());
        let finite = |v: &str| {
            matches!(
                parse_line_height(v, 1000.0, &c, &l),
                Some(LineHeightValue::Px(px)) if px.is_finite()
            )
        };
        assert!(finite("1e37%") && finite("1e38%"));
        assert_eq!(
            parse_line_height("150%", 10.0, &c, &l),
            Some(LineHeightValue::Px(15.0))
        );
        assert_eq!(
            parse_line_height("min(200%, 40px)", 16.0, &c, &l),
            Some(LineHeightValue::Px(32.0))
        );
        assert_eq!(
            parse_line_height("calc(1px + 5%)", 16.0, &c, &l),
            Some(LineHeightValue::Px(1.796875))
        );
        assert_eq!(
            parse_line_height("calc(10px - 5%)", 16.0, &c, &l),
            Some(LineHeightValue::Px(9.1875))
        );
        assert_eq!(
            parse_line_height("5%", 16.0, &c, &l),
            Some(LineHeightValue::Px(0.8))
        );
        let size = parse_font_size("clamp(12px, 80%, 20px)", 16.0, &c, &l).unwrap();
        assert!((size - 12.8).abs() < 1e-3, "{size}");
        assert_eq!(
            parse_line_height("1e40", 1000.0, &c, &l),
            Some(LineHeightValue::Number(f32::MAX))
        );
        assert_eq!(parse_number("1e40", &c, &l), Some(f32::MAX));
        assert_eq!(parse_number("-1e40", &c, &l), Some(f32::MIN));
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
        assert_eq!(parse_integer("9999999999", &c, &l), Some(i32::MAX));
        assert_eq!(parse_integer("-9999999999", &c, &l), Some(i32::MIN));
        assert_eq!(parse_integer("calc(1e20)", &c, &l), Some(i32::MAX));
        for bad in ["1.5", "1e3", "5px"] {
            assert_eq!(parse_integer(bad, &c, &l), None, "{bad}");
        }
    }

    #[test]
    fn line_clamp_clamps_math_and_refuses_zero_literals() {
        let (c, l) = (ctx(), limits());
        assert_eq!(parse_line_clamp("calc(1 - 2)", &c, &l), Some(1));
        assert_eq!(parse_line_clamp("3", &c, &l), Some(3));
        assert_eq!(parse_line_clamp("0", &c, &l), None);
        assert_eq!(parse_line_clamp("-1", &c, &l), None);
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
    fn compat_keywords_accept_and_reject() {
        let c = ctx();
        let l = limits();
        assert_eq!(parse_overflow("overlay"), Some(OverflowMode::Auto));
        assert_eq!(parse_overflow("visible"), Some(OverflowMode::Visible));
        assert_eq!(parse_overflow("bogus"), None);
        assert_eq!(
            font_size_keyword("-webkit-xxx-large"),
            font_size_keyword("xxx-large")
        );
        assert_eq!(parse_aspect_ratio("auto 16 / 9 auto", &c, &l), None);
        assert_eq!(
            parse_aspect_ratio("auto 16 / 9", &c, &l).map(|ratio| ratio.auto),
            Some(true)
        );
        assert_eq!(
            parse_align_for(PropertyId::AlignContent, "last-baseline"),
            None
        );
        assert_eq!(
            parse_align_for(PropertyId::AlignContent, "last baseline"),
            Some(AlignValue::LastBaseline)
        );
        assert_eq!(parse_justify_items("safe normal"), None);
        assert_eq!(parse_justify_items("unsafe stretch"), None);
        assert_eq!(
            parse_justify_items("safe center"),
            Some(AlignValue::SafeCenter)
        );
        assert_eq!(
            parse_justify_items("safe flow-start"),
            Some(AlignValue::SafeFlexStart)
        );
        assert_eq!(
            parse_align_for(PropertyId::JustifyContent, "unsafe end"),
            Some(AlignValue::UnsafeEnd)
        );
        assert_eq!(
            parse_align_for(PropertyId::AlignItems, "safe self-start"),
            Some(AlignValue::SafeSelfStart)
        );
        assert_eq!(
            parse_align_for(PropertyId::JustifyItems, "unsafe right"),
            Some(AlignValue::UnsafeRight)
        );
        assert_eq!(
            parse_align_for(PropertyId::AlignSelf, "safe center"),
            Some(AlignValue::SafeCenter)
        );
        assert_eq!(
            parse_align_for(PropertyId::JustifySelf, "unsafe left"),
            Some(AlignValue::UnsafeLeft)
        );
        assert_eq!(
            parse_align_for(PropertyId::AlignContent, "unsafe flex-start"),
            Some(AlignValue::UnsafeFlexStart)
        );
        assert_eq!(
            parse_align_for(PropertyId::AlignContent, "flow-end"),
            Some(AlignValue::FlexEnd)
        );
        assert_eq!(
            parse_align_compile(PropertyId::AlignContent, "flow-start"),
            Some(AlignValue::FlexStart)
        );
        for (prop, value) in [
            (PropertyId::JustifyItems, "space-between"),
            (PropertyId::JustifyItems, "space-around"),
            (PropertyId::JustifyItems, "space-evenly"),
            (PropertyId::JustifySelf, "space-between"),
            (PropertyId::JustifySelf, "space-around"),
            (PropertyId::JustifySelf, "space-evenly"),
        ] {
            assert_eq!(parse_align_compile(prop, value), None, "{value}");
            assert_eq!(parse_align_for(prop, value), None, "{value}");
        }
        assert_eq!(
            parse_align_compile(PropertyId::AlignContent, "flex-start"),
            Some(AlignValue::FlexStart)
        );
        assert_eq!(AlignValue::FlexStart.as_str(), "flow-start");
        assert_eq!(parse_text_align("-moz-center"), None);
        assert_eq!(
            parse_text_align("-webkit-center"),
            Some(TextAlign::WebkitCenter)
        );
        assert_eq!(
            parse_text_align("-webkit-left"),
            Some(TextAlign::WebkitLeft)
        );
        assert_eq!(
            parse_text_align("-webkit-right"),
            Some(TextAlign::WebkitRight)
        );
        assert_eq!(
            parse_text_align_keyword("-webkit-center"),
            Some(TextAlign::WebkitCenter)
        );
        assert_eq!(parse_text_align("match-parent"), None);
        assert_eq!(parse_text_align("justify-all"), None);
        assert_eq!(parse_text_align("-webkit-auto"), Some(TextAlign::Start));
        assert!(is_match_parent("-webkit-match-parent"));
        assert!(!is_match_parent("match-parent"));
        let mut pool = StylePool::new();
        assert_eq!(
            parse_length_pct(
                "-webkit-calc(100px - 10px)",
                &c,
                &l,
                &mut pool,
                PropertyId::Width
            ),
            Some(LengthPct::Px(90.0))
        );
        for (prop, value, expected) in [
            (
                PropertyId::Width,
                "-webkit-fill-available",
                LengthPctAuto::Stretch,
            ),
            (
                PropertyId::MinWidth,
                "-webkit-max-content",
                LengthPctAuto::MaxContent,
            ),
            (
                PropertyId::Height,
                "-webkit-min-content",
                LengthPctAuto::MinContent,
            ),
            (
                PropertyId::MaxHeight,
                "-webkit-fit-content",
                LengthPctAuto::FitContent,
            ),
        ] {
            assert_eq!(
                parse_length_pct_auto(value, &c, &l, &mut pool, prop),
                Some(expected),
                "{value}"
            );
        }
        assert_eq!(
            parse_length_pct_auto(
                "-webkit-fill-available",
                &c,
                &l,
                &mut pool,
                PropertyId::FlexBasis
            ),
            None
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
    fn serialize_content_rewrites_strings_and_keeps_tokens() {
        let cases = [
            ("''", "\"\""),
            ("'a\"b'", "\"a\\\"b\""),
            ("'a\\'b'", "\"a'b\""),
            ("\"a\\\\b\"", "\"a\\\\b\""),
            ("'\\a'", "\"\\a \""),
            ("attr(data-x)", "attr(data-x)"),
            ("'a' attr(data-x)", "\"a\" attr(data-x)"),
            ("counter(x)", "counter(x)"),
            ("counters(x, '.')", "counters(x, '.')"),
            ("url(a.png)", "url(a.png)"),
            (
                "open-quote close-quote no-open-quote no-close-quote",
                "open-quote close-quote no-open-quote no-close-quote",
            ),
            ("'a' / 'alt'", "\"a\" / \"alt\""),
            ("\"a\" / \"alt\"", "\"a\" / \"alt\""),
        ];
        for (input, expected) in cases {
            assert_eq!(serialize_content(input).as_ref(), expected, "{input}");
        }
    }

    #[test]
    fn color_scheme_keeps_identifiers_in_order() {
        let names = |v: &str| parse_color_scheme(v).map(|c| c.names.join(" "));
        assert_eq!(names("normal").as_deref(), Some(""));
        assert_eq!(names("only light").as_deref(), Some("light only"));
        assert_eq!(names("only dark light").as_deref(), Some("dark light only"));
        assert_eq!(names("Bar none").as_deref(), Some("Bar none"));
        assert_eq!(names("dark dark").as_deref(), Some("dark dark"));
        assert_eq!(names("Light").as_deref(), Some("light"));
        assert!(parse_color_scheme("only").is_none());
        assert!(parse_color_scheme("light only dark").is_none());
        assert!(parse_color_scheme("normal dark").is_none());
        assert!(parse_color_scheme("1px").is_none());
        assert!(parse_color_scheme("default").is_none());
        assert!(parse_color_scheme("inherit").is_none());
    }
    #[test]
    fn comments_and_shared_scanners_in_value_parsers() {
        let mut pool = StylePool::new();
        let c = ctx();
        let l = limits();
        assert_eq!(
            parse_display("inline/**/flow-root"),
            Some((DisplayMode::InlineBlock, false))
        );
        assert_eq!(parse_display("math"), Some((DisplayMode::Inline, false)));
        assert_eq!(
            parse_display("inline math"),
            Some((DisplayMode::Inline, false))
        );
        assert_eq!(
            parse_display("block math"),
            Some((DisplayMode::Block, false))
        );
        assert_eq!(parse_display("inline/**/block"), None);
        assert_eq!(parse_flex_wrap("wrap/**/balance"), Some(FlexWrap::Balance));
        assert_eq!(parse_flex_wrap("wrap/**/reverse"), None);
        assert_eq!(
            parse_color_scheme("light/**/dark").map(|v| (v.bits, v.names)),
            Some((
                COLOR_SCHEME_LIGHT | COLOR_SCHEME_DARK,
                vec!["light".to_owned(), "dark".to_owned()]
            ))
        );
        assert!(parse_color_scheme("light/**/default").is_none());
        assert_eq!(parse_text_decoration_line("underline/**/overline"), Some(3));
        assert_eq!(
            parse_text_decoration_line("spelling-error/**/overline"),
            None
        );
        assert_eq!(
            parse_align_for(PropertyId::AlignContent, "first/**/baseline"),
            Some(AlignValue::Baseline)
        );
        assert_eq!(
            parse_align_for(PropertyId::AlignContent, "first/**/last baseline"),
            None
        );
        let fs = parse_font_style_ctx("oblique/**/10deg", &c, &l).unwrap();
        assert_eq!((fs.as_str(), fs.degrees()), ("oblique", 10.0));
        assert_eq!(parse_font_style_ctx("oblique/**/10deg extra", &c, &l), None);
        assert_eq!(
            parse_aspect_ratio("16 /* / */ / 9", &c, &l),
            Some(AspectRatio {
                auto: false,
                ratio: Some((16.0, 9.0))
            })
        );
        assert_eq!(parse_aspect_ratio("16 / 9 / 2", &c, &l), None);
        assert_eq!(
            parse_corner_radius(
                "1px/**/2px",
                &c,
                &l,
                &mut pool,
                PropertyId::BorderTopLeftRadius
            ),
            Some(CornerRadius {
                x: LengthPct::Px(1.0),
                y: LengthPct::Px(2.0)
            })
        );
        assert_eq!(
            parse_corner_radius(
                "1px 2px 3px",
                &c,
                &l,
                &mut pool,
                PropertyId::BorderTopLeftRadius
            ),
            None
        );
        assert!(is_valid_content("\"a\"/* , */\"b\"", &c, &l, &mut pool));
        assert!(is_valid_content("counter(a/*x*/)", &c, &l, &mut pool));
        assert!(!is_valid_content("counter(a/**/b)", &c, &l, &mut pool));
        let (families, generic, _) = parse_font_family("\"a,b\" /* , */, serif").unwrap();
        assert_eq!(families, vec!["\"a,b\"", "serif"]);
        assert_eq!(generic, GenericFamily::Serif);
        assert!(parse_font_family("\"a,b\" /* , */, ").is_none());
        let (_, flags) = parse_text_indent("2em/**/hanging", &c, &l, &mut pool).unwrap();
        assert_eq!(flags, 1);
        assert!(parse_text_indent("hanging/**/2em/**/extra", &c, &l, &mut pool).is_none());
    }

    #[test]
    fn content_rejects_bad_strings_and_escapes_nul_and_controls() {
        let c = ctx();
        let l = limits();
        let mut pool = StylePool::new();
        assert!(!is_valid_content("\"a\x0cb\"", &c, &l, &mut pool));
        assert!(!is_valid_content("\"a\nb\"", &c, &l, &mut pool));
        assert!(!is_valid_content("counter(a/*)", &c, &l, &mut pool));
        assert_eq!(serialize_content("\"a\0b\"").as_ref(), "\"a\u{FFFD}b\"");
        assert_eq!(
            serialize_content("counters(x, \"a\0b\")").as_ref(),
            "counters(x, \"a\u{FFFD}b\")"
        );
        assert!(is_valid_content("\"a'b\"", &c, &l, &mut pool));
        assert_eq!(
            serialize_content("counters(x, '.')").as_ref(),
            "counters(x, '.')"
        );
    }

    #[test]
    fn content_counter_prefix_handles_multibyte_tokens() {
        let c = ctx();
        let l = limits();
        let mut pool = StylePool::new();
        assert!(!is_valid_content("你好世界", &c, &l, &mut pool));
        assert!(!is_valid_content("🦀🦀🦀", &c, &l, &mut pool));
        assert!(is_valid_content("counter(x)", &c, &l, &mut pool));
        assert!(is_valid_content("counters(x, '.')", &c, &l, &mut pool));
        assert!(!is_valid_content("counter(x", &c, &l, &mut pool));
    }

    #[test]
    fn content_counter_accepts_escaped_identifiers() {
        let c = ctx();
        let l = limits();
        let mut pool = StylePool::new();
        for value in [
            "counter(\\})",
            "counters(\\}, \".\")",
            "counter(\\}) / \"alt text\"",
            "counters(\\}, \".\") / \"alt text\"",
        ] {
            assert!(is_valid_content(value, &c, &l, &mut pool), "{value}");
        }
        assert!(!is_valid_content("counter(1st)", &c, &l, &mut pool));
    }

    #[test]
    fn content_counter_skips_escaped_delimiters() {
        let c = ctx();
        let l = limits();
        let mut pool = StylePool::new();
        let cases = [
            ("counter(\\))", true),
            ("counters(a\\,b, \".\")", true),
            ("counter(\\})", true),
            ("counter(a)", true),
            ("counter(\\)", false),
            ("counter(a, b, c)", false),
        ];
        for (value, expected) in cases {
            assert_eq!(
                is_valid_content(value, &c, &l, &mut pool),
                expected,
                "{value}"
            );
        }
    }

    #[test]
    fn wpt_keyword_tables_accept_and_reject() {
        // WPT css-align, css-text, css-color-adjust and css-contain parsing tests.
        for prop in [PropertyId::AlignSelf, PropertyId::JustifySelf] {
            assert_eq!(
                parse_align_for(prop, "anchor-center"),
                Some(AlignValue::AnchorCenter)
            );
        }
        assert_eq!(parse_word_break("auto-phrase"), Some(WordBreak::AutoPhrase));
        assert_eq!(parse_word_break("manual"), Some(WordBreak::Manual));
        let bits = |v: &str| parse_color_scheme(v).map(|c| c.bits);
        assert_eq!(bits("none"), Some(COLOR_SCHEME_NONE));
        assert_eq!(
            bits("only none"),
            Some(COLOR_SCHEME_NONE | COLOR_SCHEME_ONLY)
        );
        let light_only = Some(COLOR_SCHEME_LIGHT | COLOR_SCHEME_ONLY);
        assert_eq!(bits("only light"), light_only);
        assert_eq!(bits("light only"), light_only);
        assert_eq!(
            bits("light none"),
            Some(COLOR_SCHEME_LIGHT | COLOR_SCHEME_NONE)
        );
        assert_eq!(bits("only"), None);
        assert_eq!(
            bits("light dark"),
            Some(COLOR_SCHEME_LIGHT | COLOR_SCHEME_DARK)
        );
        assert_eq!(bits("light default"), None);
        assert_eq!(bits("light only dark"), None);
        assert_eq!(parse_flex_wrap("wrap"), Some(FlexWrap::Wrap));
        assert_eq!(parse_flex_wrap("wrap wrap"), None);
        assert_eq!(parse_flex_wrap("balance balance"), None);
        assert_eq!(
            parse_text_decoration_line("underline overline"),
            Some(1 | 2)
        );
        assert_eq!(parse_text_decoration_line("spelling-error overline"), None);
        assert_eq!(
            parse_text_decoration_line("spelling-error grammar-error"),
            None
        );
        assert_eq!(
            parse_text_decoration_line("blink underline line-through grammar-error"),
            None
        );
        assert_eq!(parse_container_name("1px"), None);
        assert_eq!(
            parse_container_name("a b"),
            Some(vec!["a".to_owned(), "b".to_owned()])
        );
        let l = limits();
        for value in ["1px", "10px / inline-size"] {
            let expand = crate::properties::expand_shorthand;
            assert!(expand(crate::properties::ShorthandId::Container, value, &l).is_none());
        }
    }

    #[test]
    fn color_values_resolve_palette_inside_expressions() {
        // WPT css-color/parsing/color-computed-contrast-color-function.html.
        let (c, l) = (ctx(), limits());
        let mut pool = StylePool::new();
        let cases = "contrast-color(buttonface)|0|0,0,0,255\ncontrast-color(buttonface)|1|255,255,255,255\ncontrast-color(white)|0|0,0,0,255\ncontrast-color(black)|0|255,255,255,255\nalpha(from red / 0.5)|0|255,0,0,128\nred|0|255,0,0,255\ncurrentcolor|0|none\nnotacolor|0|invalid";
        for line in cases.lines() {
            let mut parts = line.split('|');
            let input = parts.next().unwrap();
            let dark = parts.next().unwrap() == "1";
            let expected = match parts.next().unwrap() {
                "none" => Some(None),
                "invalid" => None,
                rgba => {
                    let channels: Vec<u8> = rgba.split(',').map(|v| v.parse().unwrap()).collect();
                    Some(Some(Rgba8([
                        channels[0],
                        channels[1],
                        channels[2],
                        channels[3],
                    ])))
                }
            };
            let got = resolve_color_ref(input, dark, ColorRef::TRANSPARENT, &c, &l, &mut pool);
            let got = got.map(|color| {
                if color.is_current() {
                    None
                } else {
                    Some(pool.color_rgba8(color))
                }
            });
            assert_eq!(got, expected, "input: {input}");
        }
    }

    #[test]
    fn infinite_calc_lengths_clamp_to_finite_range() {
        let c = ctx();
        let l = limits();
        let mut pool = StylePool::new();
        for (input, expected) in [
            (
                "calc(infinity * 1px - infinity * 1%)",
                Some(LengthPct::Calc {
                    px: MAX_LENGTH_PX,
                    pct: f32::MIN,
                }),
            ),
            ("calc(infinity * 1px)", Some(LengthPct::Px(MAX_LENGTH_PX))),
            ("calc(infinity * 1%)", Some(LengthPct::Pct(f32::MAX))),
            ("calc(NaN * 1px)", Some(LengthPct::Px(0.0))),
            ("calc(NaN * 1%)", Some(LengthPct::Pct(0.0))),
            (
                "calc(10px + 5%)",
                Some(LengthPct::Calc { px: 10.0, pct: 5.0 }),
            ),
            ("calc(1px * 1px)", None),
        ] {
            assert_eq!(
                parse_length_pct(input, &c, &l, &mut pool, PropertyId::Width),
                expected,
                "{input}"
            );
        }
    }

    #[test]
    fn tab_size_rejects_percentages() {
        let c = ctx();
        let l = limits();
        for (input, expected) in [
            ("8", Some(TabSize::Number(8.0))),
            ("calc(10 + 5)", Some(TabSize::Number(15.0))),
            ("calc(10px + 0.5em)", Some(TabSize::Length(18.0))),
            ("calc(1px * sign(1px))", Some(TabSize::Length(1.0))),
            ("calc(1px * sign(10%))", None),
            ("calc(1px * sign(-10%))", None),
            ("calc(10px + 10%)", None),
            ("10%", None),
        ] {
            assert_eq!(parse_tab_size(input, &c, &l), expected, "{input}");
        }
    }

    #[test]
    fn percentage_calc_computed_text_and_clamped_expressions() {
        let c = ctx();
        let l = limits();
        let cases: &[(PropertyId, &str, &str, f32)] = &[
            (
                PropertyId::Width,
                "calc(100% - 32px)",
                "calc(100% - 32px)",
                -32.0,
            ),
            (
                PropertyId::MaxWidth,
                "min(calc(100% - 32px), 722px)",
                "min(calc(100% - 32px), 722px)",
                0.0,
            ),
            (
                PropertyId::Height,
                "min(calc(100% - 32px), 722px)",
                "min(calc(100% - 32px), 722px)",
                0.0,
            ),
            (
                PropertyId::MinHeight,
                "min(calc(100% - 32px), 722px)",
                "min(calc(100% - 32px), 722px)",
                0.0,
            ),
            (
                PropertyId::PaddingLeft,
                "min(calc(100% - 32px), 722px)",
                "min(calc(100% - 32px), 722px)",
                0.0,
            ),
            (
                PropertyId::FlexBasis,
                "min(calc(100% - 32px), 722px)",
                "min(calc(100% - 32px), 722px)",
                0.0,
            ),
            (
                PropertyId::RowGap,
                "min(calc(100% - 32px), 722px)",
                "min(calc(100% - 32px), 722px)",
                0.0,
            ),
            (
                PropertyId::MarginLeft,
                "min(calc(100% - 32px), 722px)",
                "min(calc(100% - 32px), 722px)",
                -32.0,
            ),
            (
                PropertyId::Top,
                "calc(100% - 32px)",
                "calc(100% - 32px)",
                -32.0,
            ),
        ];
        for &(prop, input, expected, at_zero) in cases {
            let mut pool = StylePool::new();
            let value = parse_length_pct(input, &c, &l, &mut pool, prop).unwrap();
            let mut out = String::new();
            crate::computed::serialize::write_length(&pool, value, &mut out);
            assert_eq!(out, expected, "{prop:?}: {input}");
            let resolved = match value {
                LengthPct::Px(px) => px,
                LengthPct::Pct(_) => 0.0,
                LengthPct::Calc { px, .. } => px,
                LengthPct::Expr(id) => pool.resolve_calc_expr(id, 0.0),
            };
            assert_eq!(resolved, at_zero, "{prop:?}: {input}");
        }
    }

    #[test]
    fn nested_currentcolor_uses_the_elements_own_color() {
        let mut dom = TestDom::new();
        let parent = dom.create_element("div");
        let child = dom.create_element("div");
        dom.set_attr(parent, "style", "color: rgb(0, 255, 0)");
        dom.set_attr(
            child,
            "style",
            "background-color: color-mix(in srgb, currentcolor, rgb(255, 0, 0))",
        );
        dom.append_child(dom.root(), parent);
        dom.append_child(parent, child);
        let styles = resolve_styles(&dom, &[]);
        let id = styles.style_for(child.as_usize());
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "background-color")
                .as_deref(),
            Some("color(srgb 0.5 0.5 0)"),
        );
    }

    #[test]
    fn nested_currentcolor_sees_color_declared_after_background() {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.append_child(dom.root(), node);
        let css = "div { background-color: color-mix(in srgb, currentcolor, rgb(255, 0, 0)); \
                   color: rgb(0, 255, 0); }";
        let styles = resolve_styles(&dom, &[css]);
        let id = styles.style_for(node.as_usize());
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "background-color")
                .as_deref(),
            Some("color(srgb 0.5 0.5 0)"),
        );
        assert_eq!(
            styles.pool.serialize_property(id, "color").as_deref(),
            Some("rgb(0, 255, 0)"),
        );
    }

    #[test]
    fn nested_currentcolor_sees_color_declared_before_background() {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.append_child(dom.root(), node);
        let css = "div { color: rgb(0, 255, 0); \
                   background-color: color-mix(in srgb, currentcolor, rgb(255, 0, 0)); }";
        let styles = resolve_styles(&dom, &[css]);
        let id = styles.style_for(node.as_usize());
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "background-color")
                .as_deref(),
            Some("color(srgb 0.5 0.5 0)"),
        );
    }

    #[test]
    fn nested_currentcolor_is_not_shared_across_same_class_siblings() {
        let mut dom = TestDom::new();
        let green_parent = dom.create_element("div");
        let blue_parent = dom.create_element("div");
        let green = dom.create_element("span");
        let blue = dom.create_element("span");
        dom.set_attr(green_parent, "style", "color: rgb(0, 255, 0)");
        dom.set_attr(blue_parent, "style", "color: rgb(0, 0, 255)");
        dom.set_attr(green, "class", "shared");
        dom.set_attr(blue, "class", "shared");
        dom.append_child(dom.root(), green_parent);
        dom.append_child(dom.root(), blue_parent);
        dom.append_child(green_parent, green);
        dom.append_child(blue_parent, blue);
        let css = ".shared { background-color: color-mix(in srgb, currentcolor, rgb(255, 0, 0)); }";
        let styles = resolve_styles(&dom, &[css]);
        let bg = |node: crate::dom::NodeId| {
            styles
                .pool
                .serialize_property(styles.style_for(node.as_usize()), "background-color")
        };
        assert_eq!(bg(green).as_deref(), Some("color(srgb 0.5 0.5 0)"));
        assert_eq!(bg(blue).as_deref(), Some("color(srgb 0.5 0 0.5)"));
    }

    #[test]
    fn nested_currentcolor_in_gradient_stop_and_shadow() {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(
            node,
            "style",
            "color: rgb(0, 255, 0); \
             background-image: linear-gradient(color-mix(in srgb, currentcolor, rgb(255, 0, 0)), blue); \
             box-shadow: 1px 2px color-mix(in srgb, currentcolor, rgb(255, 0, 0))",
        );
        dom.append_child(dom.root(), node);
        let styles = resolve_styles(&dom, &[]);
        let id = styles.style_for(node.as_usize());
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "background-image")
                .as_deref(),
            Some("linear-gradient(color(srgb 0.5 0.5 0), rgb(0, 0, 255))"),
        );
        assert_eq!(
            styles.pool.serialize_property(id, "box-shadow").as_deref(),
            Some("color(srgb 0.5 0.5 0) 1px 2px 0px 0px"),
        );
    }

    #[test]
    fn bare_currentcolor_and_color_pin_already_correct_semantics() {
        let mut dom = TestDom::new();
        let parent = dom.create_element("div");
        let bare = dom.create_element("div");
        let own = dom.create_element("div");
        dom.set_attr(parent, "style", "color: rgb(0, 255, 0)");
        dom.set_attr(bare, "style", "background-color: currentcolor");
        dom.set_attr(
            own,
            "style",
            "color: color-mix(in srgb, currentcolor, rgb(255, 0, 0))",
        );
        dom.append_child(dom.root(), parent);
        dom.append_child(parent, bare);
        dom.append_child(parent, own);
        let styles = resolve_styles(&dom, &[]);
        assert_eq!(
            styles
                .pool
                .serialize_property(styles.style_for(bare.as_usize()), "background-color")
                .as_deref(),
            Some("rgb(0, 255, 0)"),
        );
        assert_eq!(
            styles
                .pool
                .serialize_property(styles.style_for(own.as_usize()), "color")
                .as_deref(),
            Some("color(srgb 0.5 0.5 0)"),
        );
    }
}
