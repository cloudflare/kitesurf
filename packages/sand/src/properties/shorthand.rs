// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shorthand expansion into longhand declarations.

use std::borrow::Cow;

use super::PropertyId::*;
use super::ShorthandId::*;
use super::{
    all_reset_props, longhands_for, lookup_shorthand, parse_css_wide, shorthand_name,
    CssWideKeyword, ExpandedDecl, PropertyId, ShorthandId,
};
use crate::cascade::apply::longhand_accepts;
use crate::conditional::strip_comments;
use crate::computed::grid::{self, GridLine, GridTrackList, TrackListItem};
use crate::computed::serialize::fmt_grid_line;
use crate::computed::shapes::{clip_tokens, split_tokens, Sep};
use crate::limits::StyleLimits;
use crate::inline_vec::InlineVec;
use crate::values::EvalContext;

/// Expand a shorthand declaration into its longhand declarations.
pub fn expand_shorthand(
    shorthand: ShorthandId,
    raw_value: &str,
    limits: &StyleLimits,
) -> Option<Vec<ExpandedDecl>> {
    let mut out = Vec::with_capacity(expansion_capacity(shorthand));
    expand_shorthand_into(shorthand, raw_value, limits, &mut out);
    (!out.is_empty()).then_some(out)
}
/// Upper bound on longhands produced by a shorthand, skipping `all` (lazy).
fn expansion_capacity(shorthand: ShorthandId) -> usize {
    if matches!(shorthand, All) {
        0
    } else {
        longhands_for(shorthand).len()
    }
}
/// Reserve room for a shorthand's longhands on a cleared reusable buffer.
fn reserve_expansion(shorthand: ShorthandId, out: &mut Vec<ExpandedDecl>) {
    let cap = expansion_capacity(shorthand);
    if out.capacity() < cap {
        out.reserve(cap);
    }
}
fn has_comment(value: &str) -> bool {
    value.as_bytes().contains(&b'/') && value.contains("/*")
}
/// Expand one shorthand into `out`; `None` when nothing expands.
fn expand_into<'a, S: ExpandSink<'a>>(
    shorthand: ShorthandId,
    spec: Option<Spec>,
    raw_value: &'a str,
    limits: &StyleLimits,
    out: &mut S,
) -> Option<()> {
    if matches!(shorthand, All) {
        let Some(keyword) = parse_css_wide(raw_value) else {
            return Some(());
        };
        let text = css_wide_text(keyword);
        for &id in all_reset_props() {
            out.emit(id, text);
        }
        return Some(());
    }
    let spec = match spec {
        Some(spec) => spec,
        None => shorthand_spec(shorthand)?,
    };
    let raw = raw_value.trim_ascii();
    if raw.is_empty() {
        return None;
    }
    let wide = if css_wide_candidate(raw) {
        parse_css_wide(raw)
    } else {
        None
    };
    if let Some(keyword) = wide {
        let text = css_wide_text(keyword);
        for &id in longhands_for(shorthand) {
            out.emit(id, text);
        }
        return Some(());
    }
    let mut simple = [""; 8];
    if let Some(count) = try_split_simple_ws(raw, &mut simple) {
        let _ = expand_tokens_into(shorthand, spec, &simple[..count], limits, out);
    } else {
        let Some(tokens) = clip_tokens(raw, limits) else {
            return Some(());
        };
        if !tokens.is_empty() {
            let _ = expand_tokens_into(shorthand, spec, &tokens, limits, out);
        }
    }
    out.validate(shorthand, spec, raw_value, limits);
    Some(())
}
pub fn expand_shorthand_into(
    shorthand: ShorthandId,
    raw_value: &str,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) {
    out.clear();
    reserve_expansion(shorthand, out);
    let cleaned = if has_comment(raw_value) {
        strip_comments(raw_value)
    } else {
        raw_value.into()
    };
    let raw_value = cleaned.as_ref();
    match shorthand {
        GridTemplate => {
            let _ = expand_grid_template_into(raw_value, limits, out);
        }
        Grid => {
            let _ = expand_grid(raw_value, limits, out);
        }
        _ => {
            let _ = expand_into(shorthand, None, raw_value, limits, out);
            return;
        }
    }
    validate_vec(shorthand, raw_value, limits, out);
}
fn validate_vec(
    shorthand: ShorthandId,
    raw_value: &str,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) {
    if out.is_empty() || is_hot_box(shorthand, raw_value) {
        return;
    }
    if parse_css_wide(raw_value.trim_ascii()).is_some() {
        return;
    }
    if !longhands_accept(out, limits) {
        out.clear();
    }
}
fn longhands_accept(out: &[ExpandedDecl], limits: &StyleLimits) -> bool {
    out.iter()
        .all(|d| !wide_part(&d.value) && longhand_accepts(d.property, &d.value, limits))
}
/// A CSS-wide keyword is valid only as the whole shorthand value, never as one part.
fn wide_part(value: &str) -> bool {
    parse_css_wide(value).is_some_and(|keyword| keyword != CssWideKeyword::Initial)
}
pub(crate) trait BorrowedSink<'a> {
    fn emit(&mut self, property: PropertyId, value: Cow<'a, str>);
}
pub(crate) fn is_borrowed_shorthand(shorthand: ShorthandId) -> bool {
    shorthand_spec(shorthand).is_some_and(Spec::borrowed)
}
/// Stack slots for the borrowed subset; each borrowed shorthand has <= 17 longhands.
type BorrowedOut<'a> = ([Option<(PropertyId, &'a str)>; 17], usize);
fn push_borrowed<'a>(out: &mut BorrowedOut<'a>, property: PropertyId, value: &'a str) {
    let (items, len) = out;
    if let Some(slot) = items.get_mut(*len) {
        *slot = Some((property, value));
        *len += 1;
    }
}
fn borrowed_iter<'a, 'b>(
    out: &'b BorrowedOut<'a>,
) -> impl Iterator<Item = (PropertyId, &'a str)> + 'b {
    out.0[..out.1].iter().flatten().copied()
}
/// Expand a borrowed shorthand into its stack buffer; `None` when not borrowed.
#[cfg(test)]
fn expand_borrowed<'a>(
    shorthand: ShorthandId,
    raw_value: &'a str,
    limits: &StyleLimits,
) -> Option<BorrowedOut<'a>> {
    if !is_borrowed_shorthand(shorthand) {
        return None;
    }
    let mut decls: BorrowedOut<'a> = ([None; 17], 0);
    let _ = expand_into(shorthand, None, raw_value, limits, &mut decls);
    Some(decls)
}
/// Expand a hot shorthand into longhands borrowed from `raw_value`.
/// Returns `false` when the shorthand needs `expand_shorthand_into`.
pub(crate) fn expand_shorthand_borrowed_into<'a, S: BorrowedSink<'a>>(
    shorthand: ShorthandId,
    raw_value: &'a str,
    limits: &StyleLimits,
    sink: &mut S,
    sides_only: bool,
) -> bool {
    if !is_borrowed_shorthand(shorthand) || has_comment(raw_value) {
        return false;
    }
    let mut decls: BorrowedOut<'a> = ([None; 17], 0);
    let spec = sides_only.then_some(Spec::BorderSides(&ALL_BORDER_SIDES, &[]));
    let _ = expand_into(shorthand, spec, raw_value, limits, &mut decls);
    for (p, v) in borrowed_iter(&decls) {
        sink.emit(p, Cow::Borrowed(v));
    }
    true
}
#[derive(Clone, Copy)]
enum Spec {
    Box4,
    Pair,
    PairKw(&'static [&'static str]),
    BorderSide,
    BorderSides(&'static [PropertyId], &'static [PropertyId]),
    PlaceAlign,
    TwoCorner,
    GridLine,
    Slots(&'static [SlotRule], &'static [&'static str]),
    Fn(fn(&[&str], &StyleLimits, &mut Vec<ExpandedDecl>) -> Option<()>),
    Rule,
}
impl Spec {
    fn borrowed(self) -> bool {
        matches!(
            self,
            Spec::Box4 | Spec::Pair | Spec::PairKw(_) | Spec::BorderSide | Spec::BorderSides(..)
        )
    }
}
#[derive(Clone, Copy)]
enum SlotRule {
    Accept,
    Keywords(&'static [&'static str]),
}

fn shorthand_spec(shorthand: ShorthandId) -> Option<Spec> {
    Some(match shorthand {
        Margin | Padding | Inset | BorderWidth | BorderStyle | BorderColor | CornerShape
        | ScrollMargin | ScrollPadding => Spec::Box4,
        Gap
        | GridGap
        | MarginBlock
        | MarginInline
        | PaddingBlock
        | PaddingInline
        | ScrollMarginBlock
        | ScrollMarginInline
        | ScrollPaddingBlock
        | ScrollPaddingInline
        | InsetBlock
        | InsetInline
        | BorderBlockWidth
        | BorderInlineWidth
        | BorderBlockStyle
        | BorderInlineStyle
        | BorderBlockColor
        | BorderInlineColor
        | OverscrollBehavior
        | InterestDelay
        | CornerTopShape
        | CornerRightShape
        | CornerBottomShape
        | CornerLeftShape
        | CornerBlockStartShape
        | CornerBlockEndShape
        | CornerInlineStartShape
        | CornerInlineEndShape => Spec::Pair,
        Overflow => Spec::PairKw(OVERFLOW_KEYWORDS),
        BorderTop | BorderRight | BorderBottom | BorderLeft | Outline | BorderBlockStart
        | BorderBlockEnd | BorderInlineStart | BorderInlineEnd => Spec::BorderSide,
        ColumnRule | RowRule | Rule | RuleColor | RuleStyle | RuleWidth | RuleBreak
        | RuleVisibilityItems | ColumnRuleInsetStart | ColumnRuleInsetEnd | RowRuleInsetStart
        | RowRuleInsetEnd | RuleInsetStart | RuleInsetEnd | RuleInsetCap | RuleInsetJunction
        | ColumnRuleInset | RowRuleInset | RuleInset => Spec::Rule,
        ColumnRuleInsetCap | ColumnRuleInsetJunction | RowRuleInsetCap | RowRuleInsetJunction => {
            Spec::Pair
        }
        Border => Spec::BorderSides(&ALL_BORDER_SIDES, &BORDER_IMAGE_RESETS),
        BorderBlock => Spec::BorderSides(&BLOCK_BORDER_SIDES, &[]),
        BorderInline => Spec::BorderSides(&INLINE_BORDER_SIDES, &[]),
        PlaceContent | PlaceItems | PlaceSelf => Spec::PlaceAlign,
        GridColumn | GridRow => Spec::GridLine,
        BorderTopRadius
        | BorderRightRadius
        | BorderBottomRadius
        | BorderLeftRadius
        | BorderBlockStartRadius
        | BorderBlockEndRadius
        | BorderInlineStartRadius
        | BorderInlineEndRadius => Spec::TwoCorner,
        Background => Spec::Fn(expand_background),
        Font => Spec::Fn(expand_font),
        Flex => Spec::Fn(expand_flex),
        FlexFlow => Spec::Fn(expand_flex_flow),
        WebkitBorderImage => Spec::Fn(expand_webkit_border_image),
        WebkitColumnBreakAfter => Spec::Fn(expand_webkit_column_break_after),
        WebkitColumnBreakBefore => Spec::Fn(expand_webkit_column_break_before),
        WebkitColumnBreakInside => Spec::Fn(expand_webkit_column_break_inside),
        WebkitMaskBoxImage => Spec::Fn(expand_mask_box_image),
        WebkitPerspective => Spec::Fn(expand_webkit_perspective),
        WebkitPerspectiveOriginX => Spec::Fn(webkit_origin_px),
        WebkitPerspectiveOriginY => Spec::Fn(webkit_origin_py),
        WebkitTextStroke => Spec::Fn(expand_webkit_text_stroke),
        WebkitTransform => Spec::Fn(expand_webkit_transform),
        WebkitTransformOriginX => Spec::Fn(webkit_origin_tx),
        WebkitTransformOriginY => Spec::Fn(webkit_origin_ty),
        WebkitTransformOriginZ => Spec::Fn(expand_webkit_transform_origin_z),
        BorderRadius => Spec::Fn(expand_radius),
        BackgroundPosition => Spec::Fn(expand_background_position),
        MaskPosition => Spec::Fn(expand_mask_position),
        WebkitMaskPosition => Spec::Fn(expand_webkit_mask_position),
        BlockStep => Spec::Slots(&BLOCK_STEP_RULES, &BLOCK_STEP_DEFAULTS),
        TextWrap => Spec::Slots(&TEXT_WRAP_RULES, &TEXT_WRAP_DEFAULTS),
        PageBreakAfter => Spec::Fn(expand_page_break_after),
        PageBreakBefore => Spec::Fn(expand_page_break_before),
        PageBreakInside => Spec::Fn(expand_page_break_inside),
        Marker => Spec::Fn(expand_marker),
        FontSynthesis => Spec::Fn(expand_font_synthesis),
        FontVariant => Spec::Fn(expand_font_variant),
        Mask => Spec::Fn(expand_mask),
        BorderImage => Spec::Fn(expand_border_image),
        ContainIntrinsicSize => Spec::Fn(expand_contain_intrinsic_size),
        PositionTry => Spec::Fn(expand_position_try),
        Transition => Spec::Fn(expand_transition),
        Animation => Spec::Fn(expand_animation),
        Columns => Spec::Fn(expand_columns),
        AnimationRange => Spec::Fn(expand_animation_range),
        ScrollTimeline => Spec::Fn(expand_scroll_timeline),
        ViewTimeline => Spec::Fn(expand_view_timeline),
        TimelineTrigger => Spec::Fn(expand_timeline_trigger),
        TimelineTriggerActivationRange => Spec::Fn(expand_timeline_trigger_activation_range),
        TimelineTriggerActiveRange => Spec::Fn(expand_timeline_trigger_active_range),
        TextBox => Spec::Fn(expand_text_box),
        TextEmphasis => Spec::Fn(expand_text_emphasis),
        Offset => Spec::Fn(expand_offset),
        TextDecoration => Spec::Fn(expand_text_decoration),
        WhiteSpace => Spec::Fn(expand_white_space),
        ListStyle => Spec::Fn(expand_list_style),
        GridArea => Spec::Fn(expand_grid_area),
        Container => Spec::Fn(expand_container),
        GridTemplate | Grid | All => return None,
    })
}

/// Sink for shorthand expansions shared by the cold Vec and hot borrowed paths.
trait ExpandSink<'a> {
    fn emit(&mut self, property: PropertyId, value: &'a str);
    fn expand_owned(
        &mut self,
        _shorthand: ShorthandId,
        _spec: Spec,
        _tokens: &[&'a str],
        _limits: &StyleLimits,
    ) -> Option<()> {
        None
    }
    fn validate(
        &mut self,
        shorthand: ShorthandId,
        spec: Spec,
        raw_value: &str,
        limits: &StyleLimits,
    );
}
impl<'a> ExpandSink<'a> for BorrowedOut<'a> {
    fn emit(&mut self, property: PropertyId, value: &'a str) {
        push_borrowed(self, property, value);
    }
    fn validate(
        &mut self,
        shorthand: ShorthandId,
        spec: Spec,
        raw_value: &str,
        limits: &StyleLimits,
    ) {
        // Border shorthands validate every token before pushing, so their
        // borrowed entries need no second longhand_accepts pass.
        let accepted = matches!(spec, Spec::BorderSide | Spec::BorderSides(..))
            || is_hot_box(shorthand, raw_value)
            || borrowed_iter(self).all(|(property, value)| {
                !wide_part(value) && longhand_accepts(property, value, limits)
            });
        self.1 = if accepted { self.1 } else { 0 };
    }
}
impl<'a> ExpandSink<'a> for Vec<ExpandedDecl> {
    fn emit(&mut self, property: PropertyId, value: &'a str) {
        push_decl(self, property, value);
    }
    fn expand_owned(
        &mut self,
        shorthand: ShorthandId,
        spec: Spec,
        tokens: &[&'a str],
        limits: &StyleLimits,
    ) -> Option<()> {
        expand_owned_tokens(shorthand, spec, tokens, limits, self)
    }
    fn validate(
        &mut self,
        shorthand: ShorthandId,
        _spec: Spec,
        raw_value: &str,
        limits: &StyleLimits,
    ) {
        validate_vec(shorthand, raw_value, limits, self);
    }
}
fn longhand_pair(shorthand: ShorthandId) -> (PropertyId, PropertyId) {
    let s = longhands_for(shorthand);
    (s[0], s[1])
}
fn expand_pattern<'a, S: ExpandSink<'a>>(
    spec: Spec,
    shorthand: ShorthandId,
    tokens: &[&'a str],
    limits: &StyleLimits,
    out: &mut S,
) -> Option<()> {
    match spec {
        Spec::Box4 => {
            let s = longhands_for(shorthand);
            box_sides(tokens, [s[0], s[1], s[2], s[3]], out)
        }
        Spec::Pair => {
            let (a, b) = longhand_pair(shorthand);
            two_props(tokens, a, b, out)
        }
        Spec::PairKw(words) => {
            let (a, b) = two_values(tokens)?;
            if !keyword_in(a, words) || !keyword_in(b, words) {
                return None;
            }
            let (p, q) = longhand_pair(shorthand);
            out.emit(p, a);
            out.emit(q, b);
            Some(())
        }
        Spec::BorderSide => {
            let s = longhands_for(shorthand);
            border_side(tokens, [s[0], s[1], s[2]], limits, out)
        }
        Spec::BorderSides(sides, resets) => border_sides(tokens, sides, resets, limits, out),
        _ => None,
    }
}
fn plain_px(tok: &str) -> Option<f32> {
    if tok == "0" {
        return Some(0.0);
    }
    let n = crate::ascii::parse_css_f32(tok.strip_suffix("px")?)?;
    n.is_finite().then_some(n)
}
fn is_hot_box(shorthand: ShorthandId, raw: &str) -> bool {
    let negative_ok = match shorthand {
        Margin | Inset | MarginBlock | MarginInline | InsetBlock | InsetInline => true,
        Padding | BorderWidth | PaddingBlock | PaddingInline | BorderBlockWidth
        | BorderInlineWidth => false,
        _ => return false,
    };
    let mut buf = [""; 8];
    let Some(count) = try_split_simple_ws(raw.trim_ascii(), &mut buf) else {
        return false;
    };
    (1..=4).contains(&count)
        && buf[..count]
            .iter()
            .all(|t| plain_px(t).is_some_and(|v| negative_ok || v >= 0.0))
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
#[inline(never)]
fn push_decl(out: &mut Vec<ExpandedDecl>, property: PropertyId, value: &str) {
    out.push(ExpandedDecl {
        property,
        value: value.to_owned(),
    });
}
#[inline(never)]
fn push_decls(out: &mut Vec<ExpandedDecl>, items: &[(PropertyId, &str)]) {
    out.reserve(items.len());
    for &(property, value) in items {
        out.push(ExpandedDecl {
            property,
            value: value.to_owned(),
        });
    }
}
#[inline(never)]
fn push_joined<S: AsRef<str>>(out: &mut Vec<ExpandedDecl>, property: PropertyId, parts: &[S]) {
    let mut value = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            value.push_str(", ");
        }
        value.push_str(part.as_ref());
    }
    out.push(ExpandedDecl { property, value });
}
/// Push one declaration per property, joining that property across all layers.
#[inline(never)]
fn push_layers<const N: usize, S: AsRef<str>>(
    out: &mut Vec<ExpandedDecl>,
    layers: &[[S; N]],
    props: [PropertyId; N],
) {
    out.reserve(N);
    for (i, &property) in props.iter().enumerate() {
        let mut value = String::new();
        for (j, layer) in layers.iter().enumerate() {
            if j > 0 {
                value.push_str(", ");
            }
            value.push_str(layer[i].as_ref());
        }
        out.push(ExpandedDecl { property, value });
    }
}
/// Join two tokens with a single space.
#[inline(never)]
fn join2(a: &str, b: &str) -> String {
    let mut out = String::with_capacity(a.len() + b.len() + 1);
    out.push_str(a);
    out.push(' ');
    out.push_str(b);
    out
}
#[inline(never)]
fn ws_tokens<'a>(layer: &'a str, limits: &StyleLimits) -> Option<InlineVec<&'a str, 8>> {
    clip_tokens(layer, limits)
}
#[inline(never)]
fn comma_layers<'a>(joined: &'a str, limits: &StyleLimits) -> Option<InlineVec<&'a str, 4>> {
    let layers = split_tokens(joined, Sep::Comma, limits, false)?;
    (!layers.is_empty()).then_some(layers)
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
/// Canonical lowercase name and longhands for a shorthand property name.
pub fn shorthand_longhands(name: &str) -> Option<(&'static str, &'static [PropertyId])> {
    let shorthand = lookup_shorthand(name)?;
    Some((shorthand_name(shorthand), longhands_for(shorthand)))
}

fn expand_tokens_into<'a, S: ExpandSink<'a>>(
    shorthand: ShorthandId,
    spec: Spec,
    tokens: &[&'a str],
    limits: &StyleLimits,
    out: &mut S,
) -> Option<()> {
    if tokens.iter().any(|token| parse_css_wide(token).is_some()) {
        return None;
    }
    match spec {
        Spec::Box4 | Spec::Pair | Spec::PairKw(_) | Spec::BorderSide | Spec::BorderSides(..) => {
            expand_pattern(spec, shorthand, tokens, limits, out)
        }
        Spec::PlaceAlign
        | Spec::TwoCorner
        | Spec::GridLine
        | Spec::Slots(..)
        | Spec::Fn(_)
        | Spec::Rule => out.expand_owned(shorthand, spec, tokens, limits),
    }
}
fn expand_owned_tokens(
    shorthand: ShorthandId,
    spec: Spec,
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    match spec {
        Spec::PlaceAlign => {
            let (a, j) = longhand_pair(shorthand);
            expand_place_align(tokens, a, j, limits, out)
        }
        Spec::TwoCorner => {
            let (a, b) = longhand_pair(shorthand);
            expand_two_corner_radius(tokens, a, b, out)
        }
        Spec::GridLine => {
            let (a, b) = longhand_pair(shorthand);
            expand_grid_line(tokens, [a, b], limits, out)
        }
        Spec::Slots(rules, defaults) => {
            expand_slots(shorthand, tokens, rules, defaults, limits, out)
        }
        Spec::Fn(f) => f(tokens, limits, out),
        Spec::Rule => expand_rule(shorthand, tokens, limits, out),
        _ => None,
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
pub(crate) const ALL_BORDER_SIDES: [PropertyId; 12] = [
    BorderTopWidth,
    BorderTopStyle,
    BorderTopColor,
    BorderRightWidth,
    BorderRightStyle,
    BorderRightColor,
    BorderBottomWidth,
    BorderBottomStyle,
    BorderBottomColor,
    BorderLeftWidth,
    BorderLeftStyle,
    BorderLeftColor,
];
pub(crate) const BORDER_IMAGE_RESETS: [PropertyId; 5] = [
    BorderImageSource,
    BorderImageSlice,
    BorderImageWidth,
    BorderImageOutset,
    BorderImageRepeat,
];
const SIMPLE_WS_CLASS: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b'\t' as usize] = 1;
    table[b'\n' as usize] = 1;
    table[0x0c] = 1;
    table[b'\r' as usize] = 1;
    table[b' ' as usize] = 1;
    table[b'(' as usize] = 2;
    table[b')' as usize] = 2;
    table[b'"' as usize] = 2;
    table[b'\'' as usize] = 2;
    table[b'/' as usize] = 2;
    table[b'\\' as usize] = 2;
    table[b',' as usize] = 2;
    table[b'[' as usize] = 2;
    table[b']' as usize] = 2;
    table[b'#' as usize] = 3;
    table
};
fn try_split_simple_ws<'a>(raw: &'a str, buf: &mut [&'a str; 8]) -> Option<usize> {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let (mut count, mut i) = (0, 0);
    while i < len {
        let mut class = SIMPLE_WS_CLASS[bytes[i] as usize];
        if class == 1 {
            i += 1;
            continue;
        }
        if class == 2 {
            return None;
        }
        let begin = i;
        i += 1;
        while i < len {
            class = SIMPLE_WS_CLASS[bytes[i] as usize];
            if class == 3 {
                return None;
            }
            if class != 0 {
                break;
            }
            i += 1;
        }
        if class == 2 {
            return None;
        }
        *buf.get_mut(count)? = raw.get(begin..i)?;
        count += 1;
        i += 1;
    }
    (count > 0).then_some(count)
}

fn box4<'a>(tokens: &[&'a str]) -> Option<[&'a str; 4]> {
    let values = match tokens {
        [a] => [*a; 4],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    };
    Some(values)
}
fn two_values<'a>(tokens: &[&'a str]) -> Option<(&'a str, &'a str)> {
    match tokens {
        [a] => Some((*a, *a)),
        [a, b] => Some((*a, *b)),
        _ => None,
    }
}
#[inline]
fn box_sides<'a, S: ExpandSink<'a>>(
    tokens: &[&'a str],
    props: [PropertyId; 4],
    out: &mut S,
) -> Option<()> {
    let values = box4(tokens)?;
    for (prop, value) in props.into_iter().zip(values) {
        out.emit(prop, value);
    }
    Some(())
}
#[inline]
fn two_props<'a, S: ExpandSink<'a>>(
    tokens: &[&'a str],
    a: PropertyId,
    b: PropertyId,
    out: &mut S,
) -> Option<()> {
    let (x, y) = two_values(tokens)?;
    out.emit(a, x);
    out.emit(b, y);
    Some(())
}
#[cold]
#[inline(never)]
fn expand_radius(
    tokens: &[&str],
    _limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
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
    out.reserve(4);
    for (corner, (h, v)) in CORNERS
        .into_iter()
        .zip(horizontal.into_iter().zip(vertical))
    {
        out.push(ExpandedDecl {
            property: corner,
            value: join2(h, v),
        });
    }
    Some(())
}
fn keyword_in(tok: &str, words: &[&str]) -> bool {
    crate::ascii::eq_ci_any(tok, words)
}
fn classify_border<'a>(
    tokens: &[&'a str],
    order: [PropertyId; 3],
    limits: &StyleLimits,
) -> Option<(Option<&'a str>, Option<&'a str>, Option<&'a str>)> {
    let mut values = [None; 3];
    for &tok in tokens {
        let mut matched = false;
        for (slot, &prop) in order.iter().enumerate() {
            if values[slot].is_none() && longhand_accepts(prop, tok, limits) {
                values[slot] = Some(tok);
                matched = true;
                break;
            }
        }
        if !matched {
            return None;
        }
    }
    (!tokens.is_empty()).then_some((values[0], values[1], values[2]))
}
fn classify_border_values<'a>(
    tokens: &[&'a str],
    props: [PropertyId; 3],
    limits: &StyleLimits,
) -> Option<[&'a str; 3]> {
    let (width, style, color) = if props[0] == OutlineWidth {
        let (color, style, width) =
            classify_border(tokens, [OutlineColor, OutlineStyle, OutlineWidth], limits)?;
        (width, style, color)
    } else {
        classify_border(tokens, props, limits)?
    };
    Some([
        width.unwrap_or("initial"),
        style.unwrap_or("initial"),
        color.unwrap_or("initial"),
    ])
}
fn border_sides<'a, S: ExpandSink<'a>>(
    tokens: &[&'a str],
    sides: &[PropertyId],
    resets: &[PropertyId],
    limits: &StyleLimits,
    out: &mut S,
) -> Option<()> {
    let values = classify_border_values(tokens, [sides[0], sides[1], sides[2]], limits)?;
    for chunk in sides.chunks_exact(3) {
        for (prop, value) in chunk.iter().zip(values) {
            out.emit(*prop, value);
        }
    }
    for &prop in resets {
        out.emit(prop, "initial");
    }
    Some(())
}
fn border_side<'a, S: ExpandSink<'a>>(
    tokens: &[&'a str],
    props: [PropertyId; 3],
    limits: &StyleLimits,
    out: &mut S,
) -> Option<()> {
    let values = classify_border_values(tokens, props, limits)?;
    for (prop, value) in props.into_iter().zip(values) {
        out.emit(prop, value);
    }
    Some(())
}

fn is_pos_x_kw(t: &str) -> bool {
    crate::ascii::eq_ci(t, "left") || crate::ascii::eq_ci(t, "right")
}

fn is_pos_y_kw(t: &str) -> bool {
    crate::ascii::eq_ci(t, "top") || crate::ascii::eq_ci(t, "bottom")
}

fn is_pos_token(t: &str, limits: &StyleLimits) -> bool {
    is_pos_x_kw(t)
        || is_pos_y_kw(t)
        || crate::ascii::eq_ci(t, "center")
        || longhand_accepts(BackgroundPositionX, t, limits)
}

#[cold]
#[inline(never)]
fn split_pos_layer(
    toks: &[&str],
    allow_three: bool,
    limits: &StyleLimits,
) -> Option<(String, String)> {
    match toks.len() {
        1 => {
            let a = toks[0];
            if is_pos_y_kw(a) {
                Some(("center".to_owned(), a.to_owned()))
            } else if is_pos_token(a, limits) {
                Some((a.to_owned(), "center".to_owned()))
            } else {
                None
            }
        }
        2 => {
            let (a, b) = (toks[0], toks[1]);
            if (is_pos_y_kw(a) && (is_pos_x_kw(b) || crate::ascii::eq_ci(b, "center")))
                || (crate::ascii::eq_ci(a, "center") && is_pos_x_kw(b))
            {
                Some((b.to_owned(), a.to_owned()))
            } else if longhand_accepts(BackgroundPositionX, a, limits)
                && longhand_accepts(BackgroundPositionY, b, limits)
            {
                Some((a.to_owned(), b.to_owned()))
            } else {
                None
            }
        }
        3 if allow_three => split_pos_three(toks[0], toks[1], toks[2]),
        4 => {
            let (a, b, c, d) = (toks[0], toks[1], toks[2], toks[3]);
            if is_pos_x_kw(a) && is_pos_y_kw(c) {
                Some((join2(a, b), join2(c, d)))
            } else if is_pos_y_kw(a) && is_pos_x_kw(c) {
                Some((join2(c, d), join2(a, b)))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cold]
#[inline(never)]
fn split_pos_three(a: &str, b: &str, c: &str) -> Option<(String, String)> {
    let plain_b = !is_pos_x_kw(b) && !is_pos_y_kw(b);
    let plain_c = !is_pos_x_kw(c) && !is_pos_y_kw(c);
    let center_a = crate::ascii::eq_ci(a, "center");
    let center_c = crate::ascii::eq_ci(c, "center");
    if is_pos_x_kw(a) && is_pos_y_kw(c) && plain_b {
        Some((join2(a, b), c.to_owned()))
    } else if is_pos_y_kw(a) && is_pos_x_kw(c) && plain_b {
        Some((c.to_owned(), join2(a, b)))
    } else if is_pos_x_kw(a) && is_pos_y_kw(b) && plain_c {
        Some((a.to_owned(), join2(b, c)))
    } else if is_pos_y_kw(a) && is_pos_x_kw(b) && plain_c {
        Some((join2(b, c), a.to_owned()))
    } else if center_a && is_pos_x_kw(b) && plain_c {
        Some((join2(b, c), "center".to_owned()))
    } else if center_a && is_pos_y_kw(b) && plain_c {
        Some(("center".to_owned(), join2(b, c)))
    } else if is_pos_x_kw(a) && plain_b && center_c {
        Some((join2(a, b), "center".to_owned()))
    } else if is_pos_y_kw(a) && plain_b && center_c {
        Some(("center".to_owned(), join2(a, b)))
    } else {
        None
    }
}

#[inline(never)]
fn expand_pos_shorthand(
    tokens: &[&str],
    prop_x: PropertyId,
    prop_y: PropertyId,
    allow_three: bool,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let joined = tokens.join(" ");
    let layers = comma_layers(&joined, limits)?;
    let mut xs: Vec<String> = Vec::new();
    let mut ys: Vec<String> = Vec::new();
    for layer in layers {
        let toks = ws_tokens(layer, limits)?;
        let (x, y) = split_pos_layer(&toks, allow_three, limits)?;
        if !longhand_accepts(prop_x, &x, limits) || !longhand_accepts(prop_y, &y, limits) {
            return None;
        }
        xs.push(x);
        ys.push(y);
    }
    push_joined(out, prop_x, &xs[..]);
    push_joined(out, prop_y, &ys[..]);
    Some(())
}

fn expand_background_position(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    expand_pos_shorthand(
        tokens,
        BackgroundPositionX,
        BackgroundPositionY,
        true,
        limits,
        out,
    )
}
fn expand_mask_position(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    expand_pos_shorthand(tokens, MaskPositionX, MaskPositionY, false, limits, out)
}
fn expand_webkit_mask_position(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    expand_pos_shorthand(tokens, MaskPositionX, MaskPositionY, true, limits, out)
}
#[inline(never)]
fn expand_contain_intrinsic_size(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (mut items, mut i): (Vec<String>, usize) = (Vec::new(), 0);
    while i < tokens.len() {
        if crate::ascii::eq_ci(tokens[i], "auto") {
            let next = *tokens.get(i + 1)?;
            items.push(join2("auto", next));
            i += 2;
        } else {
            items.push(tokens[i].to_owned());
            i += 1;
        }
    }
    let [w, h] = match items.as_slice() {
        [w] => [w, w],
        [w, h] => [w, h],
        _ => return None,
    };
    if !longhand_accepts(ContainIntrinsicWidth, w, limits)
        || !longhand_accepts(ContainIntrinsicHeight, h, limits)
    {
        return None;
    }
    push_decls(
        out,
        &[(ContainIntrinsicWidth, w), (ContainIntrinsicHeight, h)],
    );
    Some(())
}
const POSITION_TRY_ORDER: &[&str] = &[
    "normal",
    "most-width",
    "most-height",
    "most-block-size",
    "most-inline-size",
];
#[inline(never)]
fn expand_position_try(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.is_empty() {
        return None;
    }
    let (order, rest) = if keyword_in(tokens[0], POSITION_TRY_ORDER) {
        (tokens[0], &tokens[1..])
    } else {
        ("normal", tokens)
    };
    if rest.is_empty() {
        return None;
    }
    let fallbacks = rest.join(" ");
    if !longhand_accepts(PositionTryFallbacks, &fallbacks, limits) {
        return None;
    }
    push_decls(
        out,
        &[
            (PositionTryOrder, order),
            (PositionTryFallbacks, &fallbacks),
        ],
    );
    Some(())
}
#[cold]
#[inline(never)]
fn parse_transition_layer<'a>(layer: &'a str, limits: &StyleLimits) -> Option<[&'a str; 5]> {
    let toks = ws_tokens(layer, limits)?;
    if toks.is_empty() || toks.len() > 5 {
        return None;
    }
    let (mut prop, mut dur, mut timing, mut delay, mut behavior) = (None, None, None, None, None);
    for tok in toks {
        if parse_css_wide(tok).is_some() {
            return None;
        }
        if dur.is_none() && longhand_accepts(TransitionDuration, tok, limits) {
            dur = Some(tok);
        } else if delay.is_none() && longhand_accepts(TransitionDelay, tok, limits) {
            delay = Some(tok);
        } else if behavior.is_none() && keyword_in(tok, &["normal", "allow-discrete"]) {
            behavior = Some(tok);
        } else if timing.is_none() && longhand_accepts(TransitionTimingFunction, tok, limits) {
            timing = Some(tok);
        } else if prop.is_none() && longhand_accepts(TransitionProperty, tok, limits) {
            prop = Some(tok);
        } else {
            return None;
        }
    }
    Some([
        prop.unwrap_or("all"),
        dur.unwrap_or("0s"),
        timing.unwrap_or("ease"),
        delay.unwrap_or("0s"),
        behavior.unwrap_or("normal"),
    ])
}

/// Split tokens into comma layers, parse each into an N-tuple, and push per-property layers.
#[inline(never)]
fn expand_comma_layers<const N: usize>(
    tokens: &[&str],
    limits: &StyleLimits,
    props: [PropertyId; N],
    parse: impl for<'b> Fn(&'b str, &StyleLimits) -> Option<[&'b str; N]>,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let joined = tokens.join(" ");
    let raw_layers = comma_layers(&joined, limits)?;
    let mut layers: Vec<[&str; N]> = Vec::new();
    for raw in raw_layers {
        layers.push(parse(raw, limits)?);
    }
    push_layers(out, &layers[..], props);
    Some(())
}
#[inline(never)]
fn expand_transition(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let props = [
        TransitionProperty,
        TransitionDuration,
        TransitionTimingFunction,
        TransitionDelay,
        TransitionBehavior,
    ];
    expand_comma_layers(tokens, limits, props, parse_transition_layer, out)
}

fn is_bi_repeat(tok: &str) -> bool {
    keyword_in(tok, &["stretch", "repeat", "round", "space"])
}

fn collect_bi_group<'a>(
    tokens: &[&'a str],
    i: &mut usize,
    limits: &StyleLimits,
    dst: &mut Vec<&'a str>,
) {
    while *i < tokens.len()
        && tokens[*i] != "/"
        && !is_bi_repeat(tokens[*i])
        && !crate::ascii::eq_ci(tokens[*i], "none")
        && !longhand_accepts(BorderImageSource, tokens[*i], limits)
    {
        dst.push(tokens[*i]);
        *i += 1;
    }
}

#[inline(never)]
fn expand_two_corner_radius(
    tokens: &[&str],
    first: PropertyId,
    second: PropertyId,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (h, v) = match tokens.iter().position(|&t| t == "/") {
        Some(idx) => {
            let right = &tokens[idx + 1..];
            if right.is_empty() || right.contains(&"/") {
                return None;
            }
            (&tokens[..idx], Some(right))
        }
        None => (tokens, None),
    };
    if !(1..=2).contains(&h.len()) {
        return None;
    }
    let (h1, h2) = (h[0], *h.get(1).unwrap_or(&h[0]));
    let Some(vt) = v else {
        push_decls(out, &[(first, h1), (second, h2)]);
        return Some(());
    };
    if !(1..=2).contains(&vt.len()) {
        return None;
    }
    let (v1, v2) = (vt[0], *vt.get(1).unwrap_or(&vt[0]));
    let (c1, c2) = (join2(h1, v1), join2(h2, v2));
    push_decls(out, &[(first, &c1), (second, &c2)]);
    Some(())
}
#[inline(never)]
fn expand_columns(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.is_empty() || tokens.len() > 5 {
        return None;
    }
    let (head, height, wrap_tail) = match tokens.iter().position(|&t| t == "/") {
        Some(slash) => {
            let after = tokens.get(slash + 1..)?;
            let (h, tail) = after.split_first()?;
            if slash == 0 || after.len() > 2 || !longhand_accepts(ColumnHeight, h, limits) {
                return None;
            }
            (&tokens[..slash], *h, tail.first().copied())
        }
        None => (tokens, "auto", None),
    };
    let (mut width, mut count, mut wrap, mut autos) = (None, None, None, 0u8);
    if let Some(w) = wrap_tail {
        if !keyword_in(w, &["wrap", "nowrap"]) {
            return None;
        }
        wrap = Some(w);
    }
    for &tok in head {
        if crate::ascii::eq_ci(tok, "auto") {
            autos += 1;
        } else if wrap.is_none() && keyword_in(tok, &["wrap", "nowrap"]) {
            wrap = Some(tok);
        } else if count.is_none() && longhand_accepts(ColumnCount, tok, limits) {
            count = Some(tok);
        } else if width.is_none() && longhand_accepts(ColumnWidth, tok, limits) {
            width = Some(tok);
        } else {
            return None;
        }
    }
    let non_wrap = usize::from(autos) + usize::from(width.is_some()) + usize::from(count.is_some());
    if non_wrap > 2 || (non_wrap == 0 && wrap.is_none()) {
        return None;
    }
    push_decls(
        out,
        &[
            (ColumnWidth, width.unwrap_or("auto")),
            (ColumnCount, count.unwrap_or("auto")),
            (ColumnHeight, height),
            (ColumnWrap, wrap.unwrap_or("auto")),
        ],
    );
    Some(())
}
#[cold]
#[inline(never)]
fn parse_animation_layer<'a>(layer: &'a str, limits: &StyleLimits) -> Option<[&'a str; 8]> {
    let toks = ws_tokens(layer, limits)?;
    if toks.is_empty() || toks.len() > 8 {
        return None;
    }
    let (mut name, mut dur, mut timing, mut delay) = (None, None, None, None);
    let (mut iter, mut dir, mut fill, mut state) = (None, None, None, None);
    for tok in toks {
        if parse_css_wide(tok).is_some() {
            return None;
        }
        if dur.is_none() && longhand_accepts(AnimationDuration, tok, limits) {
            dur = Some(tok);
        } else if delay.is_none() && longhand_accepts(AnimationDelay, tok, limits) {
            delay = Some(tok);
        } else if dir.is_none()
            && keyword_in(
                tok,
                &["normal", "reverse", "alternate", "alternate-reverse"],
            )
        {
            dir = Some(tok);
        } else if fill.is_none() && keyword_in(tok, &["none", "forwards", "backwards", "both"]) {
            fill = Some(tok);
        } else if state.is_none() && keyword_in(tok, &["running", "paused"]) {
            state = Some(tok);
        } else if timing.is_none() && longhand_accepts(AnimationTimingFunction, tok, limits) {
            timing = Some(tok);
        } else if iter.is_none() && longhand_accepts(AnimationIterationCount, tok, limits) {
            iter = Some(tok);
        } else if name.is_none() && longhand_accepts(AnimationName, tok, limits) {
            name = Some(tok);
        } else {
            return None;
        }
    }
    Some([
        dur.unwrap_or("0s"),
        timing.unwrap_or("ease"),
        delay.unwrap_or("0s"),
        iter.unwrap_or("1"),
        dir.unwrap_or("normal"),
        fill.unwrap_or("none"),
        state.unwrap_or("running"),
        name.unwrap_or("none"),
    ])
}

#[inline(never)]
fn expand_animation(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let props = [
        AnimationDuration,
        AnimationTimingFunction,
        AnimationDelay,
        AnimationIterationCount,
        AnimationDirection,
        AnimationFillMode,
        AnimationPlayState,
        AnimationName,
    ];
    expand_comma_layers(tokens, limits, props, parse_animation_layer, out)?;
    push_decls(
        out,
        &[
            (AnimationTimeline, "auto"),
            (AnimationRangeStart, "normal"),
            (AnimationRangeEnd, "normal"),
        ],
    );
    Some(())
}

const ANIMATION_RANGE_NAMES: &[&str] = &[
    "normal",
    "cover",
    "contain",
    "entry",
    "exit",
    "entry-crossing",
    "exit-crossing",
    "scroll",
];

fn animation_range_end_default(start: &str, allow_auto: bool) -> &str {
    let first = start.split_ascii_whitespace().next().unwrap_or("");
    if keyword_in(first, ANIMATION_RANGE_NAMES) && !crate::ascii::eq_ci(first, "normal") {
        first
    } else if allow_auto {
        "auto"
    } else {
        "normal"
    }
}

/// Slice spanning `tokens` in `raw`, whose slices come from `raw`.
fn token_span<'a>(raw: &'a str, tokens: &[&str]) -> Option<&'a str> {
    let first = tokens.first()?;
    let last = tokens.last()?;
    let start = (first.as_ptr() as usize).checked_sub(raw.as_ptr() as usize)?;
    let end = (last.as_ptr() as usize)
        .checked_sub(raw.as_ptr() as usize)?
        .checked_add(last.len())?;
    raw.get(start..end)
}

fn parse_range_layer<'a>(
    raw: &'a str,
    tokens: &[&str],
    limits: &StyleLimits,
    ids: (PropertyId, PropertyId),
    allow_auto: bool,
) -> Option<[&'a str; 2]> {
    let (start_id, end_id) = ids;
    let start_all = token_span(raw, tokens)?;
    if longhand_accepts(start_id, start_all, limits) {
        let end = animation_range_end_default(start_all, allow_auto);
        return longhand_accepts(end_id, end, limits).then_some([start_all, end]);
    }
    (1..tokens.len()).rev().find_map(|split| {
        let start = token_span(raw, &tokens[..split])?;
        let end = token_span(raw, &tokens[split..])?;
        (longhand_accepts(start_id, start, limits) && longhand_accepts(end_id, end, limits))
            .then_some([start, end])
    })
}

#[inline(never)]
fn expand_range_shorthand(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
    ids: (PropertyId, PropertyId),
    allow_auto: bool,
) -> Option<()> {
    let joined = tokens.join(" ");
    let raw_layers = comma_layers(&joined, limits)?;
    let mut layers: Vec<[&str; 2]> = Vec::with_capacity(raw_layers.len());
    for raw in raw_layers {
        let layer_tokens = ws_tokens(raw, limits)?;
        if layer_tokens.is_empty() || layer_tokens.len() > 4 {
            return None;
        }
        layers.push(parse_range_layer(
            raw,
            &layer_tokens,
            limits,
            ids,
            allow_auto,
        )?);
    }
    push_layers(out, &layers[..], [ids.0, ids.1]);
    Some(())
}

fn expand_animation_range(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let ids = (AnimationRangeStart, AnimationRangeEnd);
    expand_range_shorthand(tokens, limits, out, ids, false)
}

fn expand_timeline_trigger_activation_range(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let ids = (
        TimelineTriggerActivationRangeStart,
        TimelineTriggerActivationRangeEnd,
    );
    expand_range_shorthand(tokens, limits, out, ids, false)
}

fn expand_timeline_trigger_active_range(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let ids = (
        TimelineTriggerActiveRangeStart,
        TimelineTriggerActiveRangeEnd,
    );
    expand_range_shorthand(tokens, limits, out, ids, true)
}

fn parse_scroll_layer<'a>(raw: &'a str, limits: &StyleLimits) -> Option<[&'a str; 2]> {
    let toks = ws_tokens(raw, limits)?;
    if toks.is_empty() || toks.len() > 2 {
        return None;
    }
    let name = toks[0];
    if !longhand_accepts(ScrollTimelineName, name, limits) {
        return None;
    }
    let axis = match toks.get(1) {
        Some(tok) if longhand_accepts(ScrollTimelineAxis, tok, limits) => *tok,
        Some(_) => return None,
        None => "block",
    };
    Some([name, axis])
}

fn parse_view_layer<'a>(raw: &'a str, limits: &StyleLimits) -> Option<[&'a str; 3]> {
    let toks = ws_tokens(raw, limits)?;
    let name = *toks.first()?;
    if !longhand_accepts(ViewTimelineName, name, limits) {
        return None;
    }
    let (mut axis, mut inset) = (None, None);
    let mut index = 1usize;
    while index < toks.len() {
        if axis.is_none() && longhand_accepts(ViewTimelineAxis, toks[index], limits) {
            axis = Some(toks[index]);
            index += 1;
            continue;
        }
        if inset.is_none() {
            if index + 1 < toks.len() {
                let pair = token_span(raw, &toks[index..index + 2])?;
                if longhand_accepts(ViewTimelineInset, pair, limits) {
                    inset = Some(pair);
                    index += 2;
                    continue;
                }
            }
            if longhand_accepts(ViewTimelineInset, toks[index], limits) {
                inset = Some(toks[index]);
                index += 1;
                continue;
            }
        }
        return None;
    }
    Some([name, axis.unwrap_or("block"), inset.unwrap_or("auto")])
}

fn expand_scroll_timeline(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let props = [ScrollTimelineName, ScrollTimelineAxis];
    expand_comma_layers(tokens, limits, props, parse_scroll_layer, out)
}

fn expand_view_timeline(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let props = [ViewTimelineName, ViewTimelineAxis, ViewTimelineInset];
    expand_comma_layers(tokens, limits, props, parse_view_layer, out)
}

fn consume_range_tokens<'a>(
    raw: &'a str,
    tokens: &[&'a str],
    index: &mut usize,
    id: PropertyId,
    limits: &StyleLimits,
) -> Option<&'a str> {
    if *index >= tokens.len() {
        return None;
    }
    if *index + 1 < tokens.len() {
        let pair = token_span(raw, &tokens[*index..*index + 2])?;
        if longhand_accepts(id, pair, limits) {
            *index += 2;
            return Some(pair);
        }
    }
    let first = tokens[*index];
    if longhand_accepts(id, first, limits) {
        *index += 1;
        return Some(first);
    }
    None
}

fn parse_range_pair<'a>(
    raw: &'a str,
    tokens: &[&'a str],
    limits: &StyleLimits,
    ids: (PropertyId, PropertyId),
    allow_auto: bool,
    required: bool,
) -> Option<Option<[&'a str; 2]>> {
    let mut index = 0usize;
    let start = consume_range_tokens(raw, tokens, &mut index, ids.0, limits);
    let end = consume_range_tokens(raw, tokens, &mut index, ids.1, limits);
    if index != tokens.len() {
        return None;
    }
    let default_start = if allow_auto { "auto" } else { "normal" };
    match (start, end) {
        (Some(start), Some(end)) => Some(Some([start, end])),
        (Some(start), None) => {
            let end = animation_range_end_default(start, allow_auto);
            Some(Some([start, end]))
        }
        (None, Some(end)) => Some(Some([default_start, end])),
        (None, None) if required => None,
        (None, None) => Some(None),
    }
}

fn parse_timeline_trigger_layer<'a>(raw: &'a str, limits: &StyleLimits) -> Option<[&'a str; 6]> {
    let toks = ws_tokens(raw, limits)?;
    if toks.is_empty() {
        return None;
    }
    let slash = toks.iter().position(|tok| *tok == "/");
    let activation = match slash {
        Some(index) => &toks[..index],
        None => &toks[..],
    };
    let mut index = 0usize;
    let name = match activation.first() {
        Some(tok) if longhand_accepts(TimelineTriggerName, tok, limits) => {
            index = 1;
            *tok
        }
        _ => "none",
    };
    let source = match activation.get(index) {
        Some(tok) if longhand_accepts(TimelineTriggerSource, tok, limits) => {
            index += 1;
            *tok
        }
        _ => "auto",
    };
    let activation_ids = (
        TimelineTriggerActivationRangeStart,
        TimelineTriggerActivationRangeEnd,
    );
    let [start, end] = parse_range_pair(
        raw,
        &activation[index..],
        limits,
        activation_ids,
        false,
        false,
    )?
    .unwrap_or(["normal", "normal"]);
    let [active_start, active_end] = match slash {
        Some(slash_index) => {
            let active_ids = (
                TimelineTriggerActiveRangeStart,
                TimelineTriggerActiveRangeEnd,
            );
            parse_range_pair(
                raw,
                &toks[slash_index + 1..],
                limits,
                active_ids,
                true,
                true,
            )?
            .unwrap()
        }
        None => ["auto", "auto"],
    };
    Some([name, source, start, end, active_start, active_end])
}

#[inline(never)]
fn expand_timeline_trigger(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let props = [
        TimelineTriggerName,
        TimelineTriggerSource,
        TimelineTriggerActivationRangeStart,
        TimelineTriggerActivationRangeEnd,
        TimelineTriggerActiveRangeStart,
        TimelineTriggerActiveRangeEnd,
    ];
    expand_comma_layers(tokens, limits, props, parse_timeline_trigger_layer, out)
}
const TEXT_BOX_TRIM: &[&str] = &["none", "trim-start", "trim-end", "trim-both"];
#[inline(never)]
fn expand_text_box(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.len() == 1 && crate::ascii::eq_ci(tokens[0], "normal") {
        push_decls(out, &[(TextBoxTrim, "none"), (TextBoxEdge, "auto")]);
        return Some(());
    }
    if tokens.is_empty() || tokens.len() > 3 {
        return None;
    }
    let (trim, edge_toks) = if keyword_in(tokens[0], TEXT_BOX_TRIM) {
        (tokens[0], &tokens[1..])
    } else if keyword_in(tokens[tokens.len() - 1], TEXT_BOX_TRIM) {
        (tokens[tokens.len() - 1], &tokens[..tokens.len() - 1])
    } else {
        ("trim-both", tokens)
    };
    let edge = if edge_toks.is_empty() {
        "auto".to_owned()
    } else {
        edge_toks.join(" ")
    };
    if !longhand_accepts(TextBoxEdge, &edge, limits) {
        return None;
    }
    push_decls(out, &[(TextBoxTrim, trim), (TextBoxEdge, &edge)]);
    Some(())
}
#[inline(never)]
fn expand_text_emphasis(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.is_empty() || tokens.len() > 3 {
        return None;
    }
    let (mut color, mut style): (Option<&str>, Vec<&str>) = (None, Vec::new());
    for &tok in tokens {
        if color.is_none() && longhand_accepts(TextEmphasisColor, tok, limits) {
            color = Some(tok);
        } else {
            style.push(tok);
        }
    }
    let style_s = if style.is_empty() {
        "none".to_owned()
    } else {
        style.join(" ")
    };
    if !longhand_accepts(TextEmphasisStyle, &style_s, limits) {
        return None;
    }
    push_decls(
        out,
        &[
            (TextEmphasisStyle, &style_s),
            (TextEmphasisColor, color.unwrap_or("currentcolor")),
        ],
    );
    Some(())
}
/// Longest prefix of at most two tokens accepted by `property`.
fn take_longhand(property: PropertyId, rest: &mut &[&str], limits: &StyleLimits) -> Option<String> {
    for count in [2usize, 1] {
        let slice = *rest;
        let Some(prefix) = slice.get(..count) else {
            continue;
        };
        let value = prefix.join(" ");
        if longhand_accepts(property, &value, limits) {
            *rest = slice.get(count..)?;
            return Some(value);
        }
    }
    None
}
/// One token accepted by `property`.
fn take_one(property: PropertyId, rest: &mut &[&str], limits: &StyleLimits) -> Option<String> {
    let slice = *rest;
    let token = *slice.first()?;
    if !longhand_accepts(property, token, limits) {
        return None;
    }
    *rest = slice.get(1..)?;
    Some(token.to_owned())
}
/// `offset` shorthand: position, path, distance and rotate in either order, `/` anchor.
#[inline(never)]
fn expand_offset(tokens: &[&str], limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let slash = tokens.iter().position(|token| *token == "/");
    let (head, anchor) = match slash {
        Some(index) => (tokens.get(..index)?, tokens.get(index + 1..)?),
        None => (tokens, tokens.get(tokens.len()..)?),
    };
    let anchor = if slash.is_some() {
        let value = anchor.join(" ");
        longhand_accepts(OffsetAnchor, &value, limits).then_some(value)
    } else {
        None
    };
    if slash.is_some() && anchor.is_none() {
        return None;
    }
    let mut rest = head;
    let position = take_longhand(OffsetPosition, &mut rest, limits);
    let path = match rest.first().copied() {
        Some(token) if longhand_accepts(OffsetPath, token, limits) => {
            rest = rest.get(1..)?;
            Some(token.to_owned())
        }
        _ => None,
    };
    if position.is_none() && path.is_none() {
        return None;
    }
    if path.is_none() && !rest.is_empty() {
        return None;
    }
    let (mut distance, mut rotate) = (None, None);
    while !rest.is_empty() {
        if distance.is_none() {
            if let Some(value) = take_one(OffsetDistance, &mut rest, limits) {
                distance = Some(value);
                continue;
            }
        }
        if rotate.is_none() {
            if let Some(value) = take_longhand(OffsetRotate, &mut rest, limits) {
                rotate = Some(value);
                continue;
            }
        }
        return None;
    }
    push_decls(
        out,
        &[
            (OffsetPosition, position.as_deref().unwrap_or("normal")),
            (OffsetPath, path.as_deref().unwrap_or("none")),
            (OffsetDistance, distance.as_deref().unwrap_or("0px")),
            (OffsetRotate, rotate.as_deref().unwrap_or("auto")),
            (OffsetAnchor, anchor.as_deref().unwrap_or("auto")),
        ],
    );
    Some(())
}
#[cold]
#[inline(never)]
fn expand_webkit_perspective(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.len() != 1 {
        return None;
    }
    let token = tokens[0];
    let rewritten = crate::values::calc::parse_css_number(token)
        .filter(|number| *number >= 0.0 && number.is_finite())
        .map(|_| format!("{token}px"));
    let value = rewritten.as_deref().unwrap_or(token);
    if !longhand_accepts(Perspective, value, limits) {
        return None;
    }
    push_decl(out, Perspective, value);
    Some(())
}

/// Rewrite a unitless perspective() argument to pixels for -webkit-transform.
#[cold]
#[inline(never)]
fn rewrite_legacy_perspective(token: &str) -> Option<String> {
    let trimmed = token.trim_ascii();
    let open = trimmed.find('(')?;
    let head = trimmed.get(..open)?.trim_ascii();
    if !crate::ascii::eq_ci(head, "perspective") {
        return None;
    }
    let inner = trimmed.get(open + 1..)?.strip_suffix(')')?.trim_ascii();
    let number = crate::values::calc::parse_css_number(inner)?;
    if number < 0.0 || !number.is_finite() {
        return None;
    }
    Some(format!("{head}({inner}px)"))
}

#[cold]
#[inline(never)]
fn expand_webkit_transform(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let mut value = String::new();
    for (index, token) in tokens.iter().enumerate() {
        if index > 0 {
            value.push(' ');
        }
        match rewrite_legacy_perspective(token) {
            Some(rewritten) => value.push_str(&rewritten),
            None => value.push_str(token),
        }
    }
    if !longhand_accepts(Transform, &value, limits) {
        return None;
    }
    push_decl(out, Transform, &value);
    Some(())
}
fn expand_border_image(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let ids = [
        BorderImageOutset,
        BorderImageRepeat,
        BorderImageSlice,
        BorderImageSource,
        BorderImageWidth,
    ];
    expand_nine_piece(tokens, limits, out, &ids, "100%", "1", false)
}
/// Legacy `-webkit-border-image`: border-image with a default `fill` slice.
fn expand_webkit_border_image(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let ids = [
        BorderImageOutset,
        BorderImageRepeat,
        BorderImageSlice,
        BorderImageSource,
        BorderImageWidth,
    ];
    expand_nine_piece(tokens, limits, out, &ids, "100%", "1", true)
}
fn expand_mask_box_image(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let ids = [
        WebkitMaskBoxImageOutset,
        WebkitMaskBoxImageRepeat,
        WebkitMaskBoxImageSlice,
        WebkitMaskBoxImageSource,
        WebkitMaskBoxImageWidth,
    ];
    expand_nine_piece(tokens, limits, out, &ids, "0 fill", "auto", true)
}
fn expand_nine_piece(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
    ids: &[PropertyId; 5],
    slice_default: &str,
    width_default: &str,
    force_fill: bool,
) -> Option<()> {
    if tokens.is_empty() {
        return None;
    }
    let mut source: Option<&str> = None;
    let mut repeat: Vec<&str> = Vec::new();
    let mut slice: Vec<&str> = Vec::new();
    let mut width: Vec<&str> = Vec::new();
    let mut outset: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        if repeat.is_empty() && is_bi_repeat(tok) {
            repeat.push(tok);
            if i + 1 < tokens.len() && is_bi_repeat(tokens[i + 1]) {
                repeat.push(tokens[i + 1]);
                i += 1;
            }
            i += 1;
            continue;
        }
        if source.is_none()
            && (crate::ascii::eq_ci(tok, "none") || longhand_accepts(ids[3], tok, limits))
        {
            source = Some(tok);
            i += 1;
            continue;
        }
        if !slice.is_empty() {
            return None;
        }
        collect_bi_group(tokens, &mut i, limits, &mut slice);
        if slice.is_empty() {
            return None;
        }
        if tokens.get(i) != Some(&"/") {
            continue;
        }
        i += 1;
        collect_bi_group(tokens, &mut i, limits, &mut width);
        if tokens.get(i) == Some(&"/") {
            i += 1;
            collect_bi_group(tokens, &mut i, limits, &mut outset);
            if outset.is_empty() {
                return None;
            }
        } else if width.is_empty() {
            return None;
        }
    }
    let slice_s = if slice.is_empty() {
        slice_default.to_owned()
    } else {
        let mut parts = slice
            .iter()
            .copied()
            .filter(|token| !crate::ascii::eq_ci(token, "fill"))
            .collect::<Vec<_>>();
        shorten_slice_sides(&mut parts);
        let fill = slice
            .iter()
            .position(|token| crate::ascii::eq_ci(token, "fill"));
        // `fill` may stand before or after the sides, never between them.
        if fill.is_some_and(|at| at != 0 && at + 1 != slice.len()) {
            return None;
        }
        let has_fill = fill.is_some();
        if force_fill || has_fill {
            parts.push("fill");
        }
        parts.join(" ")
    };
    let width_s = if width.is_empty() {
        width_default.to_owned()
    } else {
        width.join(" ")
    };
    let outset_s = if outset.is_empty() {
        "0".to_owned()
    } else {
        outset.join(" ")
    };
    let repeat_s = if repeat.is_empty() {
        "stretch".to_owned()
    } else {
        repeat.join(" ")
    };
    let source_s = source.unwrap_or("none");
    if !longhand_accepts(ids[2], &slice_s, limits)
        || !longhand_accepts(ids[4], &width_s, limits)
        || !longhand_accepts(ids[0], &outset_s, limits)
        || !longhand_accepts(ids[1], &repeat_s, limits)
    {
        return None;
    }
    push_decls(
        out,
        &[
            (ids[3], source_s),
            (ids[2], &slice_s),
            (ids[4], &width_s),
            (ids[0], &outset_s),
            (ids[1], &repeat_s),
        ],
    );
    Some(())
}

/// Collapse repeated rect sides as a one-to-four value shorthand.
fn shorten_slice_sides(parts: &mut Vec<&str>) {
    let eq = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let n = parts.len();
    if n == 2 && eq(parts[0], parts[1]) {
        parts.truncate(1);
    } else if n == 4 && eq(parts[0], parts[2]) && eq(parts[1], parts[3]) {
        parts.truncate(if eq(parts[0], parts[1]) { 1 } else { 2 });
    } else if n == 3 && eq(parts[0], parts[2]) {
        parts.truncate(2);
    }
}

#[inline(never)]
fn expand_marker(tokens: &[&str], limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let [value] = tokens else {
        return None;
    };
    if !longhand_accepts(MarkerStart, value, limits) {
        return None;
    }
    push_decls(
        out,
        &[(MarkerStart, value), (MarkerMid, value), (MarkerEnd, value)],
    );
    Some(())
}
const BLOCK_STEP_RULES: [SlotRule; 4] = [SlotRule::Accept; 4];
const BLOCK_STEP_DEFAULTS: [&str; 4] = ["none", "margin-box", "auto", "up"];
const TEXT_WRAP_RULES: [SlotRule; 2] = [
    SlotRule::Keywords(&["wrap", "nowrap"]),
    SlotRule::Keywords(&["auto", "stable", "balance", "pretty"]),
];
const TEXT_WRAP_DEFAULTS: [&str; 2] = ["initial"; 2];
const PAGE_BREAK_BETWEEN: [(&str, &str); 5] = [
    ("auto", "auto"),
    ("always", "page"),
    ("left", "left"),
    ("right", "right"),
    ("avoid", "avoid"),
];
const PAGE_BREAK_INSIDE: [(&str, &str); 2] = [("auto", "auto"), ("avoid", "avoid")];
fn page_break_value<'a>(token: &'a str, map: &[(&'static str, &'static str)]) -> Option<&'a str> {
    if crate::cascade::rule_index::contains_substitution(token) {
        return Some(token);
    }
    map.iter()
        .find(|(input, _)| crate::ascii::eq_ci(token, input))
        .map(|&(_, mapped)| mapped)
}
fn page_break_decl(
    tokens: &[&str],
    property: PropertyId,
    map: &[(&'static str, &'static str)],
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let [token] = tokens else {
        return None;
    };
    push_decl(out, property, page_break_value(token, map)?);
    Some(())
}
fn expand_page_break_before(
    tokens: &[&str],
    _limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    page_break_decl(tokens, BreakBefore, &PAGE_BREAK_BETWEEN, out)
}
fn expand_page_break_after(
    tokens: &[&str],
    _limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    page_break_decl(tokens, BreakAfter, &PAGE_BREAK_BETWEEN, out)
}
fn expand_page_break_inside(
    tokens: &[&str],
    _limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    page_break_decl(tokens, BreakInside, &PAGE_BREAK_INSIDE, out)
}
const WEBKIT_COLUMN_BREAK_BETWEEN: [(&str, &str); 3] =
    [("auto", "auto"), ("always", "column"), ("avoid", "avoid")];
const WEBKIT_COLUMN_BREAK_INSIDE: [(&str, &str); 2] = [("auto", "auto"), ("avoid", "avoid")];
fn expand_webkit_column_break_before(
    tokens: &[&str],
    _limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    page_break_decl(tokens, BreakBefore, &WEBKIT_COLUMN_BREAK_BETWEEN, out)
}
fn expand_webkit_column_break_after(
    tokens: &[&str],
    _limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    page_break_decl(tokens, BreakAfter, &WEBKIT_COLUMN_BREAK_BETWEEN, out)
}
fn expand_webkit_column_break_inside(
    tokens: &[&str],
    _limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    page_break_decl(tokens, BreakInside, &WEBKIT_COLUMN_BREAK_INSIDE, out)
}
fn expand_webkit_text_stroke(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.is_empty() || tokens.len() > 2 {
        return None;
    }
    let (mut width, mut color) = (None, None);
    for &token in tokens {
        if width.is_none() && longhand_accepts(WebkitTextStrokeWidth, token, limits) {
            width = Some(token);
        } else if color.is_none() && longhand_accepts(WebkitTextStrokeColor, token, limits) {
            color = Some(token);
        } else {
            return None;
        }
    }
    push_decls(
        out,
        &[
            (WebkitTextStrokeWidth, width.unwrap_or("initial")),
            (WebkitTextStrokeColor, color.unwrap_or("initial")),
        ],
    );
    Some(())
}
fn webkit_origin_axis(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
    property: PropertyId,
    reject: &[&str],
) -> Option<()> {
    let [token] = tokens else {
        return None;
    };
    if keyword_in(token, reject) || !longhand_accepts(property, token, limits) {
        return None;
    }
    push_decl(out, property, token);
    Some(())
}
macro_rules! origin_axis_shorthand {
    ($name:ident, $property:ident, $reject:expr) => {
        fn $name(tokens: &[&str], limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
            webkit_origin_axis(tokens, limits, out, $property, $reject)
        }
    };
}
origin_axis_shorthand!(webkit_origin_px, PerspectiveOriginXAxis, &["top", "bottom"]);
origin_axis_shorthand!(webkit_origin_py, PerspectiveOriginYAxis, &["left", "right"]);
origin_axis_shorthand!(webkit_origin_tx, TransformOriginXAxis, &["top", "bottom"]);
origin_axis_shorthand!(webkit_origin_ty, TransformOriginYAxis, &["left", "right"]);
fn expand_webkit_transform_origin_z(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let [token] = tokens else {
        return None;
    };
    if token.contains('%') || !longhand_accepts(TransformOriginZAxis, token, limits) {
        return None;
    }
    push_decl(out, TransformOriginZAxis, token);
    Some(())
}
fn expand_slots(
    shorthand: ShorthandId,
    tokens: &[&str],
    rules: &[SlotRule],
    defaults: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.is_empty() {
        return None;
    }
    let props = longhands_for(shorthand);
    let n = rules.len();
    let mut values: [Option<&str>; 4] = [None; 4];
    for &tok in tokens {
        let slot = (0..n).find(|&i| {
            values[i].is_none()
                && match rules[i] {
                    SlotRule::Accept => longhand_accepts(props[i], tok, limits),
                    SlotRule::Keywords(words) => keyword_in(tok, words),
                }
        })?;
        values[slot] = Some(tok);
    }
    for i in 0..n {
        push_decl(out, props[i], values[i].unwrap_or(defaults[i]));
    }
    Some(())
}
fn expand_font_synthesis(
    tokens: &[&str],
    _limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    const KEYS: [(&str, usize, &str); 4] = [
        ("weight", 0, "auto"),
        ("style", 1, "auto"),
        ("oblique-only", 1, "oblique-only"),
        ("small-caps", 2, "auto"),
    ];
    let props = longhands_for(FontSynthesis);
    if tokens.len() == 1 && crate::ascii::eq_ci(tokens[0], "none") {
        out.reserve(3);
        for &prop in props {
            push_decl(out, prop, "none");
        }
        return Some(());
    }
    if tokens.is_empty() || tokens.len() > 3 {
        return None;
    }
    let mut values = ["none"; 3];
    let mut seen = [false; 3];
    for &tok in tokens {
        let (slot, value) = KEYS
            .iter()
            .find(|(key, _, _)| crate::ascii::eq_ci(tok, key))
            .map(|&(_, slot, value)| (slot, value))?;
        if seen[slot] {
            return None;
        }
        seen[slot] = true;
        values[slot] = value;
    }
    out.reserve(3);
    for (i, &prop) in props.iter().enumerate() {
        push_decl(out, prop, values[i]);
    }
    Some(())
}
fn expand_font_variant(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let props = longhands_for(FontVariant);
    if tokens.len() == 1 && crate::ascii::eq_ci(tokens[0], "normal") {
        for &p in props {
            push_decl(out, p, "normal");
        }
        return Some(());
    }
    if tokens.len() == 1 && crate::ascii::eq_ci(tokens[0], "none") {
        let values = [
            "none", "normal", "normal", "normal", "normal", "normal", "normal",
        ];
        out.reserve(7);
        for (i, &prop) in props.iter().enumerate() {
            push_decl(out, prop, values[i]);
        }
        return Some(());
    }
    if tokens.is_empty() {
        return None;
    }
    let (mut caps, mut pos, mut emoji) = (None, None, None);
    let mut groups: [Vec<&str>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for &tok in tokens {
        if crate::ascii::eq_ci(tok, "normal") || crate::ascii::eq_ci(tok, "none") {
            return None;
        }
        if caps.is_none() && longhand_accepts(FontVariantCaps, tok, limits) {
            caps = Some(tok);
        } else if pos.is_none() && longhand_accepts(FontVariantPosition, tok, limits) {
            pos = Some(tok);
        } else if emoji.is_none() && longhand_accepts(FontVariantEmoji, tok, limits) {
            emoji = Some(tok);
        } else if longhand_accepts(FontVariantLigatures, tok, limits) {
            groups[0].push(tok);
        } else if longhand_accepts(FontVariantNumeric, tok, limits) {
            groups[1].push(tok);
        } else if longhand_accepts(FontVariantEastAsian, tok, limits) {
            groups[2].push(tok);
        } else if longhand_accepts(FontVariantAlternates, tok, limits) {
            groups[3].push(tok);
        } else {
            return None;
        }
    }
    let joined: [String; 4] = std::array::from_fn(|i| {
        if groups[i].is_empty() {
            "normal".to_owned()
        } else {
            groups[i].join(" ")
        }
    });
    for &(prop, idx) in &[
        (FontVariantAlternates, 3),
        (FontVariantEastAsian, 2),
        (FontVariantLigatures, 0),
        (FontVariantNumeric, 1),
    ] {
        if !longhand_accepts(prop, &joined[idx], limits) {
            return None;
        }
    }
    let values = [
        joined[0].as_str(),
        caps.unwrap_or("normal"),
        joined[1].as_str(),
        joined[2].as_str(),
        joined[3].as_str(),
        pos.unwrap_or("normal"),
        emoji.unwrap_or("normal"),
    ];
    out.reserve(7);
    for (i, &prop) in props.iter().enumerate() {
        push_decl(out, prop, values[i]);
    }
    Some(())
}

#[inline(never)]
/// Legacy mask box keywords, mapped to the `-box` form they compute to.
fn mask_box(tok: &str) -> &str {
    if crate::ascii::eq_ci(tok, "border") {
        "border-box"
    } else if crate::ascii::eq_ci(tok, "padding") {
        "padding-box"
    } else if crate::ascii::eq_ci(tok, "content") {
        "content-box"
    } else {
        tok
    }
}

fn is_mask_box(tok: &str) -> bool {
    keyword_in(
        tok,
        &[
            "content-box",
            "padding-box",
            "border-box",
            "fill-box",
            "stroke-box",
            "view-box",
            "border",
            "padding",
            "content",
        ],
    )
}

const MASK_MODE_KW: [&str; 3] = ["alpha", "luminance", "match-source"];
const MASK_COMPOSITE_KW: [&str; 4] = ["add", "subtract", "intersect", "exclude"];
const MASK_REPEAT_KW: [&str; 6] = [
    "repeat-x",
    "repeat-y",
    "repeat",
    "space",
    "round",
    "no-repeat",
];
const MASK_REPEAT_PAIR_KW: [&str; 4] = ["repeat", "space", "round", "no-repeat"];

#[derive(Clone, Copy, PartialEq)]
enum LayerKind {
    Background,
    Mask,
}

/// Sub-properties collected from one `background` or `mask` layer.
#[derive(Default)]
struct LayerParts<'a> {
    mode: Option<&'a str>,
    composite: Option<&'a str>,
    image: Option<&'a str>,
    color: Option<&'a str>,
    attachment: Option<&'a str>,
    origin: Option<&'a str>,
    clip: Option<&'a str>,
    repeat: Vec<&'a str>,
    pos: Vec<&'a str>,
    size: Vec<&'a str>,
}

fn is_layer_box(kind: LayerKind, tok: &str) -> bool {
    match kind {
        LayerKind::Background => keyword_in(tok, &["border-box", "padding-box", "content-box"]),
        LayerKind::Mask => is_mask_box(tok),
    }
}

fn is_clip_only(kind: LayerKind, tok: &str) -> bool {
    match kind {
        LayerKind::Background => {
            crate::ascii::eq_ci(tok, "text") || crate::ascii::eq_ci(tok, "border-area")
        }
        LayerKind::Mask => crate::ascii::eq_ci(tok, "no-clip") || crate::ascii::eq_ci(tok, "text"),
    }
}

fn layer_image(kind: LayerKind) -> PropertyId {
    match kind {
        LayerKind::Background => BackgroundImage,
        LayerKind::Mask => MaskImage,
    }
}

fn layer_size(kind: LayerKind) -> PropertyId {
    match kind {
        LayerKind::Background => BackgroundSize,
        LayerKind::Mask => MaskSize,
    }
}

#[cold]
#[inline(never)]
fn parse_layer<'a>(
    layer: &'a str,
    kind: LayerKind,
    limits: &StyleLimits,
) -> Option<LayerParts<'a>> {
    let toks = ws_tokens(layer, limits)?;
    if toks.is_empty() {
        return None;
    }
    let mut parts = LayerParts::default();
    let mut i = 0;
    while i < toks.len() {
        i += layer_step(&mut parts, kind, &toks[..], i, limits)?;
    }
    Some(parts)
}

/// Consume the tokens one `background` or `mask` sub-property owns.
#[cold]
#[inline(never)]
fn layer_step<'a>(
    parts: &mut LayerParts<'a>,
    kind: LayerKind,
    toks: &[&'a str],
    i: usize,
    limits: &StyleLimits,
) -> Option<usize> {
    let tok = toks[i];
    if tok == "/" {
        if i == 0 || !is_pos_token(toks[i - 1], limits) {
            return None;
        }
        return layer_take_size(parts, kind, toks, i, limits);
    }
    if kind == LayerKind::Mask {
        if parts.mode.is_none() && keyword_in(tok, &MASK_MODE_KW) {
            parts.mode = Some(tok);
            return Some(1);
        }
        if parts.composite.is_none() && keyword_in(tok, &MASK_COMPOSITE_KW) {
            parts.composite = Some(tok);
            return Some(1);
        }
    } else {
        if parts.attachment.is_none() && longhand_accepts(BackgroundAttachment, tok, limits) {
            parts.attachment = Some(tok);
            return Some(1);
        }
        if parts.color.is_none() && longhand_accepts(BackgroundColor, tok, limits) {
            parts.color = Some(tok);
            return Some(1);
        }
    }
    if parts.repeat.is_empty() && keyword_in(tok, &MASK_REPEAT_KW) {
        return layer_take_repeat(parts, toks, i);
    }
    if is_layer_box(kind, tok) {
        let box_tok = if kind == LayerKind::Mask {
            mask_box(tok)
        } else {
            tok
        };
        if parts.origin.is_none() {
            parts.origin = Some(box_tok);
            return Some(1);
        }
        if parts.clip.is_none() {
            parts.clip = Some(box_tok);
            return Some(1);
        }
        return None;
    }
    if is_clip_only(kind, tok) {
        if parts.clip.is_some() {
            return None;
        }
        parts.clip = Some(tok);
        return Some(1);
    }
    if parts.image.is_none() && longhand_accepts(layer_image(kind), tok, limits) {
        parts.image = Some(tok);
        return Some(1);
    }
    if parts.pos.is_empty() && is_pos_token(tok, limits) {
        return layer_take_pos(parts, kind, toks, i, limits);
    }
    None
}

/// Take the `/` and the one or two size tokens that follow a position.
#[cold]
#[inline(never)]
fn layer_take_size<'a>(
    parts: &mut LayerParts<'a>,
    kind: LayerKind,
    toks: &[&'a str],
    i: usize,
    limits: &StyleLimits,
) -> Option<usize> {
    if parts.pos.is_empty() || !parts.size.is_empty() || i + 1 >= toks.len() {
        return None;
    }
    let size_prop = layer_size(kind);
    let s1 = toks[i + 1];
    if !longhand_accepts(size_prop, s1, limits) {
        return None;
    }
    parts.size.push(s1);
    if i + 2 < toks.len()
        && !crate::ascii::eq_ci(s1, "cover")
        && !crate::ascii::eq_ci(s1, "contain")
        && longhand_accepts(size_prop, &join2(s1, toks[i + 2]), limits)
    {
        parts.size.push(toks[i + 2]);
        return Some(3);
    }
    Some(2)
}

/// Take one repeat keyword and, unless it is an axis pair, its second keyword.
#[cold]
#[inline(never)]
fn layer_take_repeat<'a>(parts: &mut LayerParts<'a>, toks: &[&'a str], i: usize) -> Option<usize> {
    let tok = toks[i];
    parts.repeat.push(tok);
    if i + 1 < toks.len()
        && !crate::ascii::eq_ci(tok, "repeat-x")
        && !crate::ascii::eq_ci(tok, "repeat-y")
        && keyword_in(toks[i + 1], &MASK_REPEAT_PAIR_KW)
    {
        parts.repeat.push(toks[i + 1]);
        return Some(2);
    }
    Some(1)
}

/// Take a position token and up to three more tokens that continue it.
#[cold]
#[inline(never)]
fn layer_take_pos<'a>(
    parts: &mut LayerParts<'a>,
    kind: LayerKind,
    toks: &[&'a str],
    i: usize,
    limits: &StyleLimits,
) -> Option<usize> {
    parts.pos.push(toks[i]);
    let mut j = i;
    while parts.pos.len() < 4 && j + 1 < toks.len() && is_pos_token(toks[j + 1], limits) {
        if is_layer_box(kind, toks[j + 1]) || crate::ascii::eq_ci(toks[j + 1], "none") {
            break;
        }
        j += 1;
        parts.pos.push(toks[j]);
    }
    Some(j - i + 1)
}

/// Join collected keywords with a space, or answer the default when there are none.
#[inline(never)]
fn mask_joined(parts: &[&str], default: &str) -> String {
    if parts.is_empty() {
        default.to_owned()
    } else {
        parts.join(" ")
    }
}

/// Resolve the origin and clip boxes from the collected box keywords.
fn layer_boxes<'a>(parts: &LayerParts<'a>, kind: LayerKind) -> (&'a str, &'a str) {
    let default = if kind == LayerKind::Mask {
        "border-box"
    } else {
        "initial"
    };
    match (parts.origin, parts.clip) {
        (Some(o), Some(c)) => (o, c),
        (Some(o), None) => (o, o),
        (None, Some(c)) if is_layer_box(kind, c) => (c, c),
        (None, Some(c)) => (default, c),
        (None, None) => (default, default),
    }
}

fn layer_position(
    parts: &LayerParts<'_>,
    default: (&str, &str),
    limits: &StyleLimits,
) -> Option<(String, String)> {
    if parts.pos.is_empty() {
        return Some((default.0.to_owned(), default.1.to_owned()));
    }
    split_pos_layer(&parts.pos[..], true, limits)
}

#[cold]
#[inline(never)]
fn finish_mask_layer(parts: &LayerParts<'_>, limits: &StyleLimits) -> Option<[String; 9]> {
    let (pos_x, pos_y) = layer_position(parts, ("0%", "0%"), limits)?;
    let (origin, clip) = layer_boxes(parts, LayerKind::Mask);
    Some([
        parts.image.unwrap_or("none").to_owned(),
        pos_x,
        pos_y,
        mask_joined(&parts.size, "auto"),
        mask_joined(&parts.repeat, "repeat"),
        origin.to_owned(),
        clip.to_owned(),
        parts.composite.unwrap_or("add").to_owned(),
        parts.mode.unwrap_or("match-source").to_owned(),
    ])
}

#[cold]
#[inline(never)]
fn finish_background_layer(parts: &LayerParts<'_>, limits: &StyleLimits) -> Option<[String; 9]> {
    let (pos_x, pos_y) = layer_position(parts, ("initial", "initial"), limits)?;
    let (origin, clip) = layer_boxes(parts, LayerKind::Background);
    Some([
        parts.image.unwrap_or("initial").to_owned(),
        pos_x,
        pos_y,
        mask_joined(&parts.size, "initial"),
        mask_joined(&parts.repeat, "initial"),
        parts.attachment.unwrap_or("initial").to_owned(),
        origin.to_owned(),
        clip.to_owned(),
        parts.color.unwrap_or("initial").to_owned(),
    ])
}

#[cold]
#[inline(never)]
fn parse_mask_layer(layer: &str, limits: &StyleLimits) -> Option<[String; 9]> {
    let parts = parse_layer(layer, LayerKind::Mask, limits)?;
    finish_mask_layer(&parts, limits)
}

#[inline(never)]
fn expand_mask(tokens: &[&str], limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let joined = tokens.join(" ");
    let raw_layers = comma_layers(&joined, limits)?;
    let mut layers: Vec<[String; 9]> = Vec::new();
    for raw in raw_layers {
        layers.push(parse_mask_layer(raw, limits)?);
    }
    push_layers(
        out,
        &layers[..],
        [
            MaskImage,
            MaskPositionX,
            MaskPositionY,
            MaskSize,
            MaskRepeat,
            MaskOrigin,
            MaskClip,
            MaskComposite,
            MaskMode,
        ],
    );
    Some(())
}

const BACKGROUND_PROPS: [PropertyId; 9] = [
    BackgroundImage,
    BackgroundPositionX,
    BackgroundPositionY,
    BackgroundSize,
    BackgroundRepeat,
    BackgroundAttachment,
    BackgroundOrigin,
    BackgroundClip,
    BackgroundColor,
];

/// Fast path for a single color or image token, the common `background` forms.
fn expand_background_single(
    tok: &str,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tok.contains(',') || tok.contains('/') {
        return None;
    }
    let chosen = if longhand_accepts(BackgroundColor, tok, limits) {
        BackgroundColor
    } else if longhand_accepts(BackgroundImage, tok, limits) {
        BackgroundImage
    } else {
        return None;
    };
    out.reserve(BACKGROUND_PROPS.len());
    for &prop in &BACKGROUND_PROPS {
        if prop == chosen {
            push_decl(out, prop, tok);
        } else {
            push_decl(out, prop, "initial");
        }
    }
    Some(())
}

#[inline(never)]
fn expand_background(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.len() == 1 && expand_background_single(tokens[0], limits, out).is_some() {
        return Some(());
    }
    let joined = tokens.join(" ");
    let raw_layers = comma_layers(&joined, limits)?;
    let count = raw_layers.len();
    let mut layers: Vec<[String; 9]> = Vec::new();
    for (idx, raw) in raw_layers.iter().enumerate() {
        let parts = parse_layer(raw, LayerKind::Background, limits)?;
        if idx + 1 < count && parts.color.is_some() {
            return None;
        }
        let mut layer = finish_background_layer(&parts, limits)?;
        if count > 1 {
            for (slot, default) in layer.iter_mut().zip(BACKGROUND_INITIALS) {
                if slot == "initial" {
                    *slot = default.to_owned();
                }
            }
        }
        layers.push(layer);
    }
    push_background_layers(out, &layers[..]);
    Some(())
}

/// Per-layer initial values used when a multi-layer shorthand omits a part.
const BACKGROUND_INITIALS: [&str; 9] = [
    "none",
    "0%",
    "0%",
    "auto",
    "repeat",
    "scroll",
    "padding-box",
    "border-box",
    "initial",
];
/// Push background longhands: the layered properties join across layers, while
/// background-color comes only from the final layer.
fn push_background_layers(out: &mut Vec<ExpandedDecl>, layers: &[[String; 9]]) {
    const LIST_PROPS: [PropertyId; 8] = [
        BackgroundImage,
        BackgroundPositionX,
        BackgroundPositionY,
        BackgroundSize,
        BackgroundRepeat,
        BackgroundAttachment,
        BackgroundOrigin,
        BackgroundClip,
    ];
    out.reserve(BACKGROUND_PROPS.len());
    for (i, &property) in LIST_PROPS.iter().enumerate() {
        let mut value = String::new();
        for (j, layer) in layers.iter().enumerate() {
            if j > 0 {
                value.push_str(", ");
            }
            value.push_str(&layer[i]);
        }
        out.push(ExpandedDecl { property, value });
    }
    let color = layers.last().map_or("initial", |layer| layer[8].as_str());
    push_decl(out, BackgroundColor, color);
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

#[inline(never)]
fn expand_container(
    tokens: &[&str],
    _limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let parts = split_slash_parts(tokens)?;
    let (names, kind) = match parts.as_slice() {
        [names] => (names.as_str(), "normal"),
        [names, kind] => (names.as_str(), kind.as_str()),
        _ => return None,
    };
    if !keyword_in(kind, &["normal", "size", "inline-size"]) {
        return None;
    }
    if names.contains(' ')
        && names
            .split_ascii_whitespace()
            .any(|t| crate::ascii::eq_ci(t, "none"))
    {
        return None;
    }
    push_decls(out, &[(ContainerName, names), (ContainerType, kind)]);
    Some(())
}

fn auto_line(line: &GridLine) -> GridLine {
    if let GridLine::Named(name, None) = line {
        GridLine::Named(name.clone(), None)
    } else {
        GridLine::Auto
    }
}
fn grid_line_group(tokens: &[&str], limits: &StyleLimits) -> Option<GridLine> {
    (!tokens.is_empty()).then_some(())?;
    grid::parse_grid_line_with(&tokens.join(" "), &EvalContext::default(), limits)
}
/// Raw tokens for a group containing a function, so element-relative calc survives.
fn grid_line_text(tokens: &[&str], line: &GridLine) -> String {
    if tokens.iter().any(|t| t.contains('(')) {
        tokens.join(" ")
    } else {
        fmt_grid_line(line)
    }
}
fn grid_line_text_or(
    group: Option<&[&str]>,
    line: Option<&GridLine>,
    omitted: &GridLine,
) -> String {
    match (group, line) {
        (Some(group), Some(line)) => grid_line_text(group, line),
        _ => fmt_grid_line(omitted),
    }
}
#[cold]
#[inline(never)]
fn expand_grid_line(
    tokens: &[&str],
    props: [PropertyId; 2],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let mut groups = tokens.split(|tok| *tok == "/");
    let start_group = groups.next()?;
    let start = grid_line_group(start_group, limits)?;
    let end_group = groups.next();
    if groups.next().is_some() {
        return None;
    }
    let end_text = match end_group {
        Some(group) => grid_line_text(group, &grid_line_group(group, limits)?),
        None => fmt_grid_line(&auto_line(&start)),
    };
    let start_text = grid_line_text(start_group, &start);
    push_decls(out, &[(props[0], &start_text), (props[1], &end_text)]);
    Some(())
}
#[cold]
#[inline(never)]
fn expand_grid_area(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (mut groups, mut lines) = (Vec::with_capacity(4), Vec::with_capacity(4));
    for group in tokens.split(|tok| *tok == "/") {
        if group.is_empty() || lines.len() >= 4 {
            return None;
        }
        groups.push(group);
        lines.push(grid_line_group(group, limits)?);
    }
    let rs = lines.first()?;
    let cs = lines.get(1);
    let re = lines.get(2);
    let ce = lines.get(3);
    let start_auto = auto_line(rs);
    let end_auto = auto_line(cs.unwrap_or(&start_auto));
    let texts = [
        grid_line_text(groups[0], rs),
        grid_line_text_or(groups.get(1).copied(), cs, &start_auto),
        grid_line_text_or(groups.get(2).copied(), re, &start_auto),
        grid_line_text_or(groups.get(3).copied(), ce, &end_auto),
    ];
    for (prop, value) in [GridRowStart, GridColumnStart, GridRowEnd, GridColumnEnd]
        .into_iter()
        .zip(texts)
    {
        push_decl(out, prop, &value);
    }
    Some(())
}
#[cold]
#[inline(never)]
pub fn expand_grid_template(raw_value: &str, limits: &StyleLimits) -> Option<Vec<ExpandedDecl>> {
    let mut out = Vec::with_capacity(longhands_for(GridTemplate).len());
    expand_grid_template_into(raw_value, limits, &mut out)?;
    Some(out)
}
fn grid_css_wide(
    raw_value: &str,
    props: &[PropertyId],
    out: &mut Vec<ExpandedDecl>,
) -> Option<bool> {
    let raw = raw_value.trim_ascii();
    if raw.is_empty() {
        return None;
    }
    let Some(keyword) = parse_css_wide(raw) else {
        return Some(false);
    };
    let text = css_wide_text(keyword);
    for &id in props {
        out.push(decl(id, text));
    }
    Some(true)
}
#[cold]
#[inline(never)]
fn expand_grid_template_into(
    raw_value: &str,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let props = [GridTemplateRows, GridTemplateColumns, GridTemplateAreas];
    if grid_css_wide(raw_value, &props, out)? {
        return Some(());
    }
    grid::with_value(raw_value.trim_ascii(), limits, |value| {
        grid_template_tokens(value, limits, out)
    })
}
#[cold]
#[inline(never)]
fn expand_grid(raw_value: &str, limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
    if grid_css_wide(raw_value, longhands_for(Grid), out)? {
        return Some(());
    }
    grid::with_value(raw_value.trim_ascii(), limits, |value| {
        grid_tokens(value, limits, out)
    })
}
fn grid_tokens(
    value: &mut grid::Value<'_>,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let mut cursor = *value;
    if grid_template_tokens(&mut cursor, limits, out).is_some() {
        push_decls(
            out,
            &[
                (GridAutoFlow, "row"),
                (GridAutoColumns, "initial"),
                (GridAutoRows, "initial"),
            ],
        );
        return Some(());
    }
    grid_auto_flow_tokens(value, limits, out)
}
#[cold]
#[inline(never)]
fn grid_template_tokens(
    value: &mut grid::Value<'_>,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let ctx = EvalContext::default();
    let save = value.pos;
    if value.eat_keyword("none") {
        if value.done() {
            push_decls(
                out,
                &[
                    (GridTemplateRows, "none"),
                    (GridTemplateColumns, "none"),
                    (GridTemplateAreas, "none"),
                ],
            );
            return Some(());
        }
        value.pos = save;
    }
    let line_save = value.pos;
    value.skip_line_names()?;
    if !value.at_string() {
        value.pos = line_save;
        return grid_template_axes(value, &ctx, limits, out);
    }
    value.pos = line_save;
    grid_template_areas(value, &ctx, limits, out)
}
/// Appends the names of the bracket group at the cursor, if any, to `names`.
fn take_line_names(value: &mut grid::Value<'_>, names: &mut String) -> Option<bool> {
    let start = value.pos;
    if !value.skip_line_names()? {
        return Some(false);
    }
    let inner = value.slice(start)?.strip_prefix('[')?.strip_suffix(']')?;
    let inner = normalize_grid_text(inner);
    if !names.is_empty() && !inner.is_empty() {
        names.push(' ');
    }
    names.push_str(&inner);
    Some(true)
}
/// Appends `names` to `rows` as one bracket group and clears it; the longhand allows only one
/// group between two tracks.
fn flush_line_names(rows: &mut String, names: &mut String) {
    if names.is_empty() {
        return;
    }
    if !rows.is_empty() {
        rows.push(' ');
    }
    rows.push('[');
    rows.push_str(names);
    rows.push(']');
    names.clear();
}
#[cold]
#[inline(never)]
fn grid_template_areas(
    value: &mut grid::Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (mut areas, mut rows, mut decoded) = (String::new(), String::new(), Vec::new());
    let mut names = String::new();
    take_line_names(value, &mut names)?;
    loop {
        let raw = value.take_string()?;
        decoded.push(grid::decode_string(raw)?);
        if !areas.is_empty() {
            areas.push(' ');
        }
        areas.push_str(raw);
        let size_start = value.pos;
        let no_size =
            value.done() || value.at_slash() || value.at_string() || value.at_line_names();
        let size = if no_size {
            None
        } else {
            Some((size_start, value.parse_track_size(ctx, limits)?))
        };
        flush_line_names(&mut rows, &mut names);
        if !rows.is_empty() {
            rows.push(' ');
        }
        match size {
            Some((start, _)) => rows.push_str(&grid_axis_text(value, start)?),
            None => rows.push_str("auto"),
        }
        let mut groups = 0;
        while groups < 2 && take_line_names(value, &mut names)? {
            groups += 1;
        }
        if value.at_string() {
            continue;
        }
        if groups == 2 {
            return None;
        }
        break;
    }
    flush_line_names(&mut rows, &mut names);
    let columns = if value.at_slash() {
        value.eat_slash();
        let start = value.pos;
        let (list, _) = grid::parse_track_run(value, ctx, limits)?;
        if matches!(&list, GridTrackList::None) {
            return None;
        }
        let repeats = matches!(&list, GridTrackList::Tracks(items) if items.iter().any(|item| matches!(item, TrackListItem::Repeat(..))));
        if repeats {
            return None;
        }
        let text = grid_axis_text(value, start)?;
        value.done().then_some(())?;
        text
    } else {
        "none".to_owned()
    };
    value.done().then_some(())?;
    grid::areas_from_rows(&decoded)?;
    push_decls(
        out,
        &[
            (GridTemplateRows, &rows),
            (GridTemplateColumns, &columns),
            (GridTemplateAreas, &areas),
        ],
    );
    Some(())
}
#[cold]
#[inline(never)]
fn grid_template_axes(
    value: &mut grid::Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let rows_start = value.pos;
    grid::parse_track_run(value, ctx, limits)?;
    let rows = grid_axis_text(value, rows_start)?;
    value.at_slash().then_some(())?;
    value.eat_slash();
    let cols_start = value.pos;
    grid::parse_track_run(value, ctx, limits)?;
    let cols = grid_axis_text(value, cols_start)?;
    value.done().then_some(())?;
    push_decls(
        out,
        &[
            (GridTemplateRows, &rows),
            (GridTemplateColumns, &cols),
            (GridTemplateAreas, "none"),
        ],
    );
    Some(())
}
fn grid_axis_text(value: &grid::Value<'_>, start: usize) -> Option<String> {
    Some(normalize_grid_text(value.slice(start)?))
}
fn normalize_grid_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let (mut depth, mut quote, mut escaped) = (0i32, None::<char>, false);
    let (mut pending, mut started) = (false, false);
    for ch in raw.chars() {
        if escaped {
            escaped = false;
        } else if let Some(q) = quote {
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        } else if depth == 0 && ch.is_ascii_whitespace() {
            if started {
                pending = true;
            }
            continue;
        }
        if pending && started {
            out.push(' ');
        }
        pending = false;
        started = true;
        out.push(ch);
    }
    out
}
fn parse_flow_keywords(value: &mut grid::Value<'_>, is_row: bool) -> Option<&'static str> {
    let (mut track, mut dense) = (false, false);
    for _ in 0..2 {
        let save = value.pos;
        if value.eat_keyword("auto-flow") {
            track = true;
        } else if value.eat_keyword("dense") {
            dense = true;
        } else {
            value.pos = save;
            break;
        }
    }
    if !track {
        return None;
    }
    Some(match (is_row, dense) {
        (true, false) => "row",
        (true, true) => "row dense",
        (false, false) => "column",
        (false, true) => "column dense",
    })
}
fn implicit_axis_text(
    value: &mut grid::Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<String> {
    let start = value.pos;
    if value.done() || value.at_slash() {
        return Some("initial".to_owned());
    }
    let tracks = grid::parse_implicit_run(value, ctx, limits)?;
    if tracks.is_empty() {
        return Some("initial".to_owned());
    }
    grid_axis_text(value, start)
}
#[cold]
#[inline(never)]
fn grid_auto_flow_tokens(
    value: &mut grid::Value<'_>,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let ctx = EvalContext::default();
    let start = value.pos;
    let mut probe = *value;
    let left_ok = grid::parse_track_run(&mut probe, &ctx, limits).is_some() && probe.at_slash();
    if left_ok {
        let rows = grid_axis_text(&probe, start)?;
        probe.eat_slash();
        let flow = parse_flow_keywords(&mut probe, false)?;
        let cols = implicit_axis_text(&mut probe, &ctx, limits)?;
        probe.done().then_some(())?;
        grid_decls("none", &rows, "none", flow, "initial", &cols, out);
        return Some(());
    }
    let flow = parse_flow_keywords(value, true)?;
    let rows = implicit_axis_text(value, &ctx, limits)?;
    value.at_slash().then_some(())?;
    value.eat_slash();
    let cols_start = value.pos;
    grid::parse_track_run(value, &ctx, limits)?;
    let cols = grid_axis_text(value, cols_start)?;
    value.done().then_some(())?;
    grid_decls("none", "none", &cols, flow, &rows, "initial", out);
    Some(())
}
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
    push_decls(
        out,
        &[
            (GridTemplateRows, rows),
            (GridTemplateColumns, columns),
            (GridTemplateAreas, areas),
            (GridAutoFlow, auto_flow),
            (GridAutoColumns, auto_columns),
            (GridAutoRows, auto_rows),
        ],
    );
}

#[cold]
#[inline(never)]
fn is_font_stretch(tok: &str) -> bool {
    keyword_in(
        tok,
        &[
            "ultra-condensed",
            "extra-condensed",
            "condensed",
            "semi-condensed",
            "semi-expanded",
            "expanded",
            "extra-expanded",
            "ultra-expanded",
        ],
    )
}
/// System font keywords; each expands to the platform default font.
fn is_system_font(word: &str) -> bool {
    crate::ascii::eq_ci_any(
        word,
        &[
            "caption",
            "icon",
            "menu",
            "message-box",
            "small-caption",
            "status-bar",
        ],
    )
}

#[cold]
#[inline(never)]
fn expand_system_font(out: &mut Vec<ExpandedDecl>) -> Option<()> {
    push_decls(
        out,
        &[
            (FontStyle, "normal"),
            (FontVariantCaps, "normal"),
            (FontVariantLigatures, "normal"),
            (FontVariantNumeric, "normal"),
            (FontVariantEastAsian, "normal"),
            (FontVariantAlternates, "normal"),
            (FontSizeAdjust, "none"),
            (FontLanguageOverride, "normal"),
            (FontKerning, "auto"),
            (FontOpticalSizing, "auto"),
            (FontFeatureSettings, "normal"),
            (FontVariationSettings, "normal"),
            (FontVariantPosition, "normal"),
            (FontVariantEmoji, "normal"),
            (FontWeight, "normal"),
            (FontWidth, "normal"),
            (FontSize, "16px"),
            (LineHeight, "normal"),
            (FontFamily, "Arial"),
        ],
    );
    Some(())
}

#[cold]
#[inline(never)]
fn expand_font(tokens: &[&str], limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
    if let [only] = tokens {
        if is_system_font(only) {
            return expand_system_font(out);
        }
    }
    let (mut style, mut weight, mut caps, mut width, mut normals, mut i) =
        (None, None, false, None, 0u8, 0);
    loop {
        let tok = *tokens.get(i)?;
        if crate::ascii::eq_ci(tok, "normal") {
            normals = normals.saturating_add(1);
            i += 1;
            continue;
        }
        if style.is_none() && longhand_accepts(FontStyle, tok, limits) {
            let angle = crate::ascii::eq_ci(tok, "oblique")
                .then(|| tokens.get(i + 1).copied())
                .flatten()
                .filter(|next| longhand_accepts(FontStyle, &join2(tok, next), limits));
            style = Some((tok, angle));
            i += if angle.is_some() { 2 } else { 1 };
            continue;
        }
        if weight.is_none() && longhand_accepts(FontWeight, tok, limits) {
            weight = Some(tok);
            i += 1;
            continue;
        }
        if !caps && crate::ascii::eq_ci(tok, "small-caps") {
            caps = true;
            i += 1;
            continue;
        }
        if width.is_none() && is_font_stretch(tok) {
            width = Some(tok);
            i += 1;
            continue;
        }
        break;
    }
    let size = *tokens.get(i)?;
    if !longhand_accepts(FontSize, size, limits) {
        return None;
    }
    i += 1;
    let mut line_height = "normal";
    if tokens.get(i) == Some(&"/") {
        let v = *tokens.get(i + 1)?;
        if !longhand_accepts(LineHeight, v, limits) {
            return None;
        }
        line_height = v;
        i += 2;
    }
    if normals
        + u8::from(style.is_some())
        + u8::from(weight.is_some())
        + u8::from(caps)
        + u8::from(width.is_some())
        > 4
    {
        return None;
    }
    let family = tokens.get(i..)?;
    if family.is_empty() || family.contains(&"/") {
        return None;
    }
    let family_text = family.join(" ");
    let style_text = match style {
        Some((tok, Some(angle))) => join2(tok, angle),
        Some((tok, None)) => tok.to_owned(),
        None => "normal".to_owned(),
    };
    let caps_text = if caps { "small-caps" } else { "normal" };
    push_decls(
        out,
        &[
            (FontStyle, &style_text),
            (FontVariantCaps, caps_text),
            (FontVariantLigatures, "normal"),
            (FontVariantNumeric, "normal"),
            (FontVariantEastAsian, "normal"),
            (FontVariantAlternates, "normal"),
            (FontSizeAdjust, "none"),
            (FontLanguageOverride, "normal"),
            (FontKerning, "auto"),
            (FontOpticalSizing, "auto"),
            (FontFeatureSettings, "normal"),
            (FontVariationSettings, "normal"),
            (FontVariantPosition, "normal"),
            (FontVariantEmoji, "normal"),
            (FontWeight, weight.unwrap_or("normal")),
            (FontWidth, width.unwrap_or("normal")),
            (FontSize, size),
            (LineHeight, line_height),
            (FontFamily, &family_text),
        ],
    );
    Some(())
}

fn flex_decls(g: &str, s: &str, b: &str, out: &mut Vec<ExpandedDecl>) {
    push_decls(out, &[(FlexGrow, g), (FlexShrink, s), (FlexBasis, b)]);
}
#[cold]
#[inline(never)]
fn expand_flex(tokens: &[&str], limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
    if let [only] = tokens {
        if crate::ascii::eq_ci(only, "none") {
            flex_decls("0", "0", "auto", out);
            return Some(());
        }
    }
    let (mut grow, mut shrink, mut basis, mut i) = (None, None, None, 0);
    while i < tokens.len() {
        if grow.is_none() && longhand_accepts(FlexGrow, tokens[i], limits) {
            grow = Some(tokens[i]);
            i += 1;
            if i < tokens.len() && longhand_accepts(FlexShrink, tokens[i], limits) {
                shrink = Some(tokens[i]);
                i += 1;
            }
        } else if basis.is_none() && longhand_accepts(FlexBasis, tokens[i], limits) {
            basis = Some(tokens[i]);
            i += 1;
        } else {
            break;
        }
    }
    if i != tokens.len() || (grow.is_none() && basis.is_none()) {
        return None;
    }
    flex_decls(
        grow.unwrap_or("1"),
        shrink.unwrap_or("1"),
        basis.unwrap_or("0%"),
        out,
    );
    Some(())
}
fn flex_wrap_text(tokens: &[&str]) -> String {
    let wrap = tokens
        .iter()
        .rev()
        .copied()
        .find(|t| !crate::ascii::eq_ci(t, "balance"));
    let balance = tokens.iter().any(|t| crate::ascii::eq_ci(t, "balance"));
    match (wrap, balance) {
        (Some(k), true) if crate::ascii::eq_ci(k, "wrap-reverse") => "wrap-reverse balance".into(),
        (_, true) => "balance".into(),
        (Some(k), false) => k.into(),
        (None, false) => "nowrap".into(),
    }
}
#[cold]
#[inline(never)]
fn expand_flex_flow(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (mut direction, mut wrap, mut i) = (None, None, 0);
    while i < tokens.len() {
        if direction.is_none() && longhand_accepts(FlexDirection, tokens[i], limits) {
            direction = Some(tokens[i]);
            i += 1;
            continue;
        }
        if wrap.is_none() {
            let found = (i + 1..=tokens.len().min(i + 2)).rev().find_map(|end| {
                let slice = tokens.get(i..end)?;
                longhand_accepts(FlexWrap, &slice.join(" "), limits)
                    .then(|| (flex_wrap_text(slice), end))
            });
            if let Some((v, e)) = found {
                wrap = Some(v);
                i = e;
                continue;
            }
        }
        break;
    }
    if i != tokens.len() || (direction.is_none() && wrap.is_none()) {
        return None;
    }
    push_decls(
        out,
        &[
            (FlexDirection, direction.unwrap_or("row")),
            (FlexWrap, wrap.as_deref().unwrap_or("nowrap")),
        ],
    );
    Some(())
}

const OVERFLOW_KEYWORDS: &[&str] = &["visible", "hidden", "clip", "scroll", "auto", "overlay"];

fn normalize_alignment(value: String) -> String {
    if crate::ascii::eq_ci(&value, "first baseline") {
        return "baseline".into();
    }
    let mut w = value.split_ascii_whitespace();
    if let (Some(pos), Some("legacy"), None) = (w.next(), w.next(), w.next()) {
        if keyword_in(pos, &["left", "right", "center"]) {
            return join2("legacy", pos);
        }
    }
    value
}
fn prefix_value(
    tokens: &[&str],
    start: usize,
    max: usize,
    prop: PropertyId,
    limits: &StyleLimits,
) -> Option<(String, usize)> {
    for end in (start + 1..=(start + max).min(tokens.len())).rev() {
        let candidate = tokens.get(start..end)?.join(" ");
        if longhand_accepts(prop, &candidate, limits) {
            return Some((candidate, end));
        }
    }
    None
}
#[inline(never)]
fn expand_place_align(
    tokens: &[&str],
    align: PropertyId,
    justify: PropertyId,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (a, next) = prefix_value(tokens, 0, 3, align, limits)?;
    let (j, end) = if let Some((j, end)) = prefix_value(tokens, next, 3, justify, limits) {
        (j, end)
    } else {
        let baseline = crate::ascii::eq_ci(&a, "baseline")
            || crate::ascii::eq_ci(&a, "first baseline")
            || crate::ascii::eq_ci(&a, "last baseline");
        let fallback = if align == AlignContent && baseline {
            "start".into()
        } else {
            a.clone()
        };
        (fallback, next)
    };
    if end != tokens.len() {
        return None;
    }
    let (a, j) = (normalize_alignment(a), normalize_alignment(j));
    push_decls(out, &[(align, &a), (justify, &j)]);
    Some(())
}
#[cold]
#[inline(never)]
fn expand_text_decoration(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (mut lines, mut style, mut color, mut thickness, mut i) = (None, None, None, None, 0);
    while i < tokens.len() {
        let tok = tokens[i];
        if lines.is_none() && longhand_accepts(TextDecorationLine, tok, limits) {
            let (mut end, mut candidate) = (i + 1, tok.to_owned());
            while end < tokens.len() {
                let next = join2(&candidate, tokens[end]);
                if !longhand_accepts(TextDecorationLine, &next, limits) {
                    break;
                }
                candidate = next;
                end += 1;
            }
            lines = Some(candidate);
            i = end;
        } else if style.is_none() && longhand_accepts(TextDecorationStyle, tok, limits) {
            style = Some(tok);
            i += 1;
        } else if color.is_none() && longhand_accepts(TextDecorationColor, tok, limits) {
            color = Some(tok);
            i += 1;
        } else if thickness.is_none() && longhand_accepts(TextDecorationThickness, tok, limits) {
            thickness = Some(tok);
            i += 1;
        } else {
            return None;
        }
    }
    push_decls(
        out,
        &[
            (TextDecorationLine, lines.as_deref().unwrap_or("initial")),
            (TextDecorationThickness, thickness.unwrap_or("initial")),
            (TextDecorationStyle, style.unwrap_or("initial")),
            (TextDecorationColor, color.unwrap_or("initial")),
        ],
    );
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
const WHITE_SPACE_LEGACY: [(&str, &str, &str); 6] = [
    ("normal", "collapse", "wrap"),
    ("nowrap", "collapse", "nowrap"),
    ("pre", "preserve", "nowrap"),
    ("pre-wrap", "preserve", "wrap"),
    ("pre-line", "preserve-breaks", "wrap"),
    ("break-spaces", "break-spaces", "wrap"),
];
#[inline(never)]
fn expand_white_space(
    tokens: &[&str],
    _limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if let [only] = tokens {
        if let Some(&(_, collapse, mode)) = WHITE_SPACE_LEGACY
            .iter()
            .find(|(key, _, _)| crate::ascii::eq_ci(only, key))
        {
            push_decls(out, &[(WhiteSpaceCollapse, collapse), (TextWrapMode, mode)]);
            return Some(());
        }
    }
    let (collapse, mode) = match tokens {
        [only] if is_collapse_keyword(only) => (*only, "wrap"),
        [only] if keyword_in(only, &["wrap", "nowrap"]) => ("collapse", *only),
        [a, b] if is_collapse_keyword(a) && keyword_in(b, &["wrap", "nowrap"]) => (*a, *b),
        [a, b] if keyword_in(a, &["wrap", "nowrap"]) && is_collapse_keyword(b) => (*b, *a),
        _ => return None,
    };
    push_decls(out, &[(WhiteSpaceCollapse, collapse), (TextWrapMode, mode)]);
    Some(())
}
#[cold]
#[inline(never)]
fn expand_list_style(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (mut nones, mut ty, mut pos, mut image) = (0u8, None, None, None);
    for &tok in tokens {
        if crate::ascii::eq_ci(tok, "none") {
            nones += 1;
            if nones > 2 {
                return None;
            }
        } else if image.is_none() && longhand_accepts(ListStyleImage, tok, limits) {
            image = Some(tok);
        } else if pos.is_none() && longhand_accepts(ListStylePosition, tok, limits) {
            pos = Some(tok);
        } else if ty.is_none() && longhand_accepts(ListStyleType, tok, limits) {
            ty = Some(tok);
        } else {
            return None;
        }
    }
    if tokens.is_empty() {
        return None;
    }
    let pos = pos.unwrap_or("initial");
    let (image, ty) = match (nones, ty, image) {
        (2, None, None) => ("none", "none"),
        (1, None, Some(i)) => (i, "none"),
        (1, Some(t), None) => ("none", t),
        (1, None, None) => ("none", "none"),
        (0, t, i) => (i.unwrap_or("initial"), t.unwrap_or("initial")),
        _ => return None,
    };
    push_decls(
        out,
        &[
            (ListStylePosition, pos),
            (ListStyleImage, image),
            (ListStyleType, ty),
        ],
    );
    Some(())
}

/// Expand one gap-decoration rule shorthand into its longhands.
fn expand_rule(
    shorthand: ShorthandId,
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let props = longhands_for(shorthand);
    match shorthand {
        ColumnRule | RowRule | Rule => expand_rule_family(tokens, limits, props, out),
        RuleColor | RuleStyle | RuleWidth | RuleBreak | RuleVisibilityItems
        | ColumnRuleInsetStart | ColumnRuleInsetEnd | RowRuleInsetStart | RowRuleInsetEnd
        | RuleInsetStart | RuleInsetEnd => {
            let joined = tokens.join(" ");
            for &prop in props {
                push_decl(out, prop, &joined);
            }
            Some(())
        }
        RuleInsetCap | RuleInsetJunction => {
            let (start, end) = two_values(tokens)?;
            for (prop, value) in props.iter().zip([start, end, start, end]) {
                push_decl(out, *prop, value);
            }
            Some(())
        }
        ColumnRuleInset | RowRuleInset | RuleInset => expand_rule_inset(tokens, props, out),
        _ => None,
    }
}

/// Classify one `<gap-rule>` segment into width, style and color parts.
fn rule_segment(segment: &str, limits: &StyleLimits, lists: &mut [Vec<String>; 3]) -> Option<()> {
    let tokens = split_tokens(segment, Sep::Whitespace, limits, false)?;
    let order = [ColumnRuleWidth, ColumnRuleStyle, ColumnRuleColor];
    let (width, style, color) = classify_border(&tokens, order, limits)?;
    lists[0].push(width.unwrap_or("medium").to_owned());
    lists[1].push(style.unwrap_or("none").to_owned());
    lists[2].push(color.unwrap_or("currentcolor").to_owned());
    Some(())
}

/// Comma-separated `<gap-rule>` and `repeat()` segments into groups of three.
fn expand_rule_family(
    tokens: &[&str],
    limits: &StyleLimits,
    props: &[PropertyId],
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let joined = tokens.join(" ");
    let mut lists: [Vec<String>; 3] = Default::default();
    let mut segments = split_tokens(&joined, Sep::Comma, limits, true)?;
    if segments.last().is_some_and(|s| s.trim_ascii().is_empty()) {
        segments.pop();
    }
    for segment in segments {
        let segment = segment.trim_ascii();
        if segment.is_empty() {
            return None;
        }
        let repeat = crate::values::calc::strip_prefix_ci(segment, "repeat(")
            .and_then(|rest| rest.strip_suffix(')'));
        let Some(inner) = repeat else {
            rule_segment(segment, limits, &mut lists)?;
            continue;
        };
        let mut parts = split_tokens(inner, Sep::Comma, limits, true)?;
        if parts.last().is_some_and(|s| s.trim_ascii().is_empty()) {
            parts.pop();
        }
        let (rep, segments) = parts.split_first()?;
        if segments.is_empty() {
            return None;
        }
        let mut sub: [Vec<String>; 3] = Default::default();
        for segment in segments {
            rule_segment(segment.trim_ascii(), limits, &mut sub)?;
        }
        for slot in 0..3 {
            lists[slot].push(format!("repeat({}, {})", rep.trim(), sub[slot].join(", ")));
        }
    }
    for chunk in props.chunks_exact(3) {
        for (prop, values) in chunk.iter().zip(lists.iter()) {
            push_joined(out, *prop, values);
        }
    }
    Some(())
}

/// `<inset> <inset>? [ / <inset> <inset>? ]?` per group of four longhands.
fn expand_rule_inset(
    tokens: &[&str],
    props: &[PropertyId],
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (cap, junction) = match tokens.iter().position(|t| *t == "/") {
        Some(index) => (&tokens[..index], Some(&tokens[index + 1..])),
        None => (tokens, None),
    };
    if cap.is_empty() || cap.len() > 2 {
        return None;
    }
    let cap_end = cap.get(1).copied().unwrap_or(cap[0]);
    let (junction_start, junction_end) = match junction {
        None => (cap[0], cap_end),
        Some(rest) if !rest.is_empty() && rest.len() <= 2 => {
            (rest[0], rest.get(1).copied().unwrap_or(rest[0]))
        }
        Some(_) => return None,
    };
    let values = [cap[0], cap_end, junction_start, junction_end];
    for chunk in props.chunks_exact(4) {
        for (prop, value) in chunk.iter().zip(values) {
            push_decl(out, *prop, value);
        }
    }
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
            [WhiteSpaceCollapse, TextWrapMode]
        );
        assert_eq!(values(WhiteSpace, "pre-wrap"), ["preserve", "wrap"]);
        assert_eq!(values(WhiteSpace, "nowrap"), ["collapse", "nowrap"]);
        assert_eq!(values(WhiteSpace, "inherit"), ["inherit", "inherit"]);
        assert_eq!(props(TextWrap, "nowrap"), [TextWrapMode, TextWrapStyle]);
        assert_eq!(values(TextWrap, "nowrap"), ["nowrap", "initial"]);
        assert_eq!(values(TextWrap, "balance"), ["initial", "balance"]);
        assert!(expanded(WhiteSpace, "pre nowrap").is_empty());
        assert!(expanded(TextWrap, "nowrap balance extra").is_empty());
    }

    #[test]
    fn offset_shorthand() {
        assert_eq!(
            props(Offset, "none"),
            [
                OffsetPosition,
                OffsetPath,
                OffsetDistance,
                OffsetRotate,
                OffsetAnchor
            ]
        );
        assert_eq!(
            values(Offset, "none"),
            ["normal", "none", "0px", "auto", "auto"]
        );
        assert_eq!(
            values(Offset, "10px"),
            ["10px", "none", "0px", "auto", "auto"]
        );
        assert_eq!(
            values(Offset, "auto"),
            ["auto", "none", "0px", "auto", "auto"]
        );
        assert_eq!(
            values(Offset, "path(\"M0 0\") 10px 45deg"),
            ["normal", "path(\"M0 0\")", "10px", "45deg", "auto"]
        );
        assert_eq!(
            values(Offset, "path(\"M0 0\") / 10px"),
            ["normal", "path(\"M0 0\")", "0px", "auto", "10px"]
        );
        assert_eq!(
            values(Offset, "10px/auto"),
            ["10px", "none", "0px", "auto", "auto"]
        );
        assert_eq!(
            values(Offset, "center / 10px 20%"),
            ["center", "none", "0px", "auto", "10px 20%"]
        );
        assert!(expanded(Offset, "auto 45deg").is_empty());
        assert!(expanded(Offset, "/ auto").is_empty());
        assert!(expanded(Offset, "bogus").is_empty());
    }

    #[test]
    fn unspaced_slashes_split_like_chrome() {
        for (shorthand, spaced) in [
            (Offset, "path(\"M0 0\") / auto"),
            (BorderRadius, "1px / 2px"),
            (BorderImage, "url(a) 1 / 2px"),
            (GridArea, "a / b"),
            (GridRow, "span 2 / 3"),
            (Background, "center / cover"),
            (Background, "calc(1px) 0 / auto"),
            (Mask, "center / cover"),
        ] {
            let unspaced = spaced.replace(" / ", "/");
            assert_eq!(
                values(shorthand, &unspaced),
                values(shorthand, spaced),
                "{unspaced}"
            );
        }
        assert_eq!(
            values(BorderRadius, "calc(1px)/calc(2px)"),
            ["calc(1px) calc(2px)"; 4]
        );
        assert_eq!(values(GridRow, "span 2/3"), ["span 2", "3"]);
        assert_eq!(
            values(Offset, "path(\"M0 0\")/auto"),
            ["normal", "path(\"M0 0\")", "0px", "auto", "auto"]
        );
        assert!(expanded(Font, "16px/calc(2)").is_empty());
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
        assert_eq!(border.len(), 17);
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
        assert_eq!(border.len(), 17);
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
        let font_props = [
            FontStyle,
            FontVariantCaps,
            FontVariantLigatures,
            FontVariantNumeric,
            FontVariantEastAsian,
            FontVariantAlternates,
            FontSizeAdjust,
            FontLanguageOverride,
            FontKerning,
            FontOpticalSizing,
            FontFeatureSettings,
            FontVariationSettings,
            FontVariantPosition,
            FontVariantEmoji,
            FontWeight,
            FontWidth,
            FontSize,
            LineHeight,
            FontFamily,
        ];
        assert_eq!(props(Font, "italic bold 12px/1.5 Arial"), font_props);
        let font_values = [
            "italic", "normal", "normal", "normal", "normal", "normal", "none", "normal", "auto",
            "auto", "normal", "normal", "normal", "normal", "bold", "normal", "12px", "1.5",
            "Arial",
        ];
        assert_eq!(values(Font, "italic bold 12px/1.5 Arial"), font_values);
        assert_eq!(values(Gap, "10px 20px"), ["10px", "20px"]);
        assert_eq!(values(GridGap, "5px"), ["5px", "5px"]);
        assert_eq!(values(Overflow, "hidden auto"), ["hidden", "auto"]);
        assert!(expanded(Overflow, "bogus").is_empty());
        assert_eq!(values(PlaceItems, "center"), ["center", "center"]);
        assert_eq!(values(PlaceSelf, "start end"), ["start", "end"]);
    }

    #[test]
    fn background_rejects_garbage_and_accepts_vw_calc_before_slash() {
        assert!(expanded(Background, "bogus-invalid").is_empty());
        assert!(expanded(Background, "red bogus-invalid").is_empty());
        assert_eq!(
            values(Background, "url(a.png) 10vw / cover"),
            [
                "url(a.png)",
                "10vw",
                "center",
                "cover",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial"
            ]
        );
        assert!(expanded(Background, "black 0 url(https://example.invalid/) / cover").is_empty());
        assert!(!expanded(Background, "black 0 / cover url(a)").is_empty());
        assert!(!expanded(Background, "black url(a) 0 / cover").is_empty());
        assert_eq!(
            values(Background, "url(a.png) calc(50% - 10px) / cover"),
            [
                "url(a.png)",
                "calc(50% - 10px)",
                "center",
                "cover",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial"
            ]
        );
    }

    #[test]
    fn background_accepts_border_area_clip() {
        assert_eq!(
            values(Background, "url(a.png) border-area"),
            [
                "url(a.png)",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial",
                "border-area",
                "initial",
            ]
        );
        assert_eq!(
            values(Background, "border-area border-box"),
            [
                "initial",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial",
                "border-box",
                "border-area",
                "initial",
            ]
        );
        assert!(expanded(Background, "border-area text").is_empty());
    }

    #[test]
    fn grid_line_shorthand_preserves_element_relative_calc() {
        assert_eq!(
            values(GridColumn, "calc(1 + sign(1em - 20px))"),
            ["calc(1 + sign(1em - 20px))", "auto"]
        );
    }

    #[test]
    fn only_the_prefixed_mask_position_accepts_three_values() {
        let id = lookup_shorthand("-webkit-mask-position").unwrap();
        assert_eq!(values(id, "right 10px top"), ["right 10px", "top"]);
        assert!(expanded(MaskPosition, "right 10px top").is_empty());
        let four = values(MaskPosition, "right 10px top 2px");
        assert_eq!(four, ["right 10px", "top 2px"]);
    }

    #[test]
    fn background_decoration_list_and_wide() {
        let bg = values(Background, "url(x.png) no-repeat #fff");
        assert_eq!(
            bg,
            [
                "url(x.png)",
                "initial",
                "initial",
                "initial",
                "no-repeat",
                "initial",
                "initial",
                "initial",
                "#fff"
            ]
        );
        assert_eq!(props(Background, "red"), BACKGROUND_PROPS);
        let cases: &[(&str, [&str; 9])] = &[
            (
                "red",
                [
                    "initial", "initial", "initial", "initial", "initial", "initial", "initial",
                    "initial", "red",
                ],
            ),
            (
                "none",
                [
                    "none", "initial", "initial", "initial", "initial", "initial", "initial",
                    "initial", "initial",
                ],
            ),
            (
                "url(a.png) no-repeat center / cover",
                [
                    "url(a.png)",
                    "center",
                    "center",
                    "cover",
                    "no-repeat",
                    "initial",
                    "initial",
                    "initial",
                    "initial",
                ],
            ),
            (
                "url(a.png) fixed content-box",
                [
                    "url(a.png)",
                    "initial",
                    "initial",
                    "initial",
                    "initial",
                    "fixed",
                    "content-box",
                    "content-box",
                    "initial",
                ],
            ),
            (
                "url(a.png) border-box padding-box",
                [
                    "url(a.png)",
                    "initial",
                    "initial",
                    "initial",
                    "initial",
                    "initial",
                    "border-box",
                    "padding-box",
                    "initial",
                ],
            ),
            (
                "url(a.png) text",
                [
                    "url(a.png)",
                    "initial",
                    "initial",
                    "initial",
                    "initial",
                    "initial",
                    "initial",
                    "text",
                    "initial",
                ],
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(values(Background, input), expected, "{input}");
        }
        assert!(expanded(Background, "red, url(a.png)").is_empty());
        assert!(expanded(Background, "url(a.png) border-box padding-box content-box").is_empty());
        let decoration = ["underline", "2px", "solid", "red"];
        assert_eq!(
            values(TextDecoration, "underline solid red 2px"),
            decoration
        );
        assert_eq!(
            values(ListStyle, "square inside"),
            ["inside", "initial", "square"]
        );
        assert_eq!(values(Margin, "inherit"), ["inherit"; 4]);
        assert_eq!(expanded(Border, "unset").len(), 17);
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
    fn escaped_grid_lines_corner_shapes_and_wide_tokens() {
        assert_eq!(
            values(GridColumn, "\\31st / \\31 st"),
            ["\\31 st", "\\31 st"]
        );
        assert!(expanded(GridColumn, "1st").is_empty());
        assert_eq!(
            props(CornerLeftShape, "round scoop"),
            [CornerTopLeftShape, CornerBottomLeftShape]
        );
        assert_eq!(
            props(CornerBottomShape, "round scoop"),
            [CornerBottomLeftShape, CornerBottomRightShape]
        );
        assert_eq!(values(CornerLeftShape, "round scoop"), ["round", "scoop"]);
        assert!(expanded(CornerLeftShape, "round scoop bevel").is_empty());
        assert!(expanded(Transition, "initial 1s").is_empty());
        assert!(expanded(Animation, "initial 1s").is_empty());
        assert_eq!(values(Transition, "initial"), ["initial"; 5]);
        assert_eq!(values(Animation, "initial"), ["initial"; 11]);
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
                (GridTemplateRows, "min-content".to_owned()),
                (GridTemplateColumns, "1fr 2fr".to_owned()),
                (GridTemplateAreas, "\"a b\"".to_owned()),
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
                (GridTemplateRows, "auto auto".to_owned()),
                (GridTemplateColumns, "auto 1fr".to_owned()),
                (GridTemplateAreas, "\"a b\" \"c c\"".to_owned()),
            ]
        );
        assert_eq!(
            decls("\"a\"40px\"b\"auto"),
            [
                (GridTemplateRows, "40px auto".to_owned()),
                (GridTemplateColumns, "none".to_owned()),
                (GridTemplateAreas, "\"a\" \"b\"".to_owned()),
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
            GridAutoColumns,
            GridAutoRows,
        ];
        assert_eq!(props(Grid, "10px 10px / minmax(auto, 0px)"), grid_props);
        assert_eq!(
            values(Grid, "10px 10px / minmax(auto, 0px)"),
            [
                "10px 10px",
                "minmax(auto, 0px)",
                "none",
                "row",
                "initial",
                "initial"
            ]
        );
        assert_eq!(
            values(Grid, "auto-flow dense 20px / 1fr 1fr"),
            ["none", "1fr 1fr", "none", "row dense", "initial", "20px"]
        );
        assert_eq!(
            values(Grid, "1fr / auto-flow dense 20px"),
            ["1fr", "none", "none", "column dense", "20px", "initial"]
        );
        let all_props = props(All, "initial");
        assert!(!all_props.contains(&Direction));
        assert!(!all_props.contains(&BlockSize));
        assert!(all_props.contains(&Color));
        assert!(expanded(All, "red").is_empty());
        assert_eq!(values(All, "inherit")[0], "inherit");
        assert_eq!(values(GridTemplate, "inherit"), ["inherit"; 3]);
        assert_eq!(values(Grid, "inherit"), ["inherit"; 6]);
    }

    #[test]
    fn place_alignment_phrases() {
        assert_eq!(
            values(PlaceContent, "safe center"),
            ["safe center", "safe center"]
        );
        assert_eq!(
            values(PlaceItems, "first baseline end"),
            ["baseline", "end"]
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
    fn scroll_margin_and_padding_shorthands() {
        assert_eq!(
            values(ScrollMargin, "1px 2px"),
            ["1px", "2px", "1px", "2px"]
        );
        assert_eq!(values(ScrollMarginBlock, "-1px 2px"), ["-1px", "2px"]);
        assert!(expanded(ScrollMargin, "auto").is_empty());
        assert!(expanded(ScrollMargin, "10%").is_empty());
        assert_eq!(
            values(ScrollPadding, "auto 10%"),
            ["auto", "10%", "auto", "10%"]
        );
        assert_eq!(values(ScrollPaddingInline, "auto"), ["auto", "auto"]);
        assert!(expanded(ScrollPadding, "-1px").is_empty());
        assert!(expanded(ScrollPadding, "auto revert-rule").is_empty());
        assert!(expanded(ScrollPaddingBlock, "1px 2px 3px").is_empty());
    }

    #[test]
    fn shorthand_longhand_table() {
        let flex = shorthand_longhands("FLEX");
        assert_eq!(flex, Some(("flex", &[FlexGrow, FlexShrink, FlexBasis][..])));
        let border = shorthand_longhands(" border ");
        assert_eq!(
            border.map(|(name, ids)| (name, ids.len())),
            Some(("border", 17))
        );
        let template = shorthand_longhands("grid-template");
        assert_eq!(
            template,
            Some((
                "grid-template",
                &[GridTemplateRows, GridTemplateColumns, GridTemplateAreas][..]
            ))
        );
        assert!(shorthand_longhands("margin-top").is_none());
        assert!(shorthand_longhands("bogus").is_none());
        let grid_gap = shorthand_longhands("grid-gap");
        assert_eq!(grid_gap, Some(("grid-gap", &[RowGap, ColumnGap][..])));
    }

    #[test]
    fn shorthand_splits_comments_escapes_and_quoted_backgrounds() {
        assert_eq!(values(Margin, "1px/**/2px"), ["1px", "2px", "1px", "2px"]);
        assert!(expanded(Margin, "1px 2px 3px 4px 5px").is_empty());
        assert_eq!(values(GridColumn, "a\\/b / c"), ["a\\/b", "c"]);
        assert_eq!(values(GridColumn, "a\\20 b / c"), ["a\\ b", "c"]);
        assert!(expanded(GridColumn, "a / b / c").is_empty());
        assert_eq!(
            values(Background, "url(\"a),b(\")"),
            [
                "url(\"a),b(\")",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial"
            ]
        );
        assert!(expanded(Background, "url(\"a),b(\") bogus").is_empty());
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
            let tokens = clip_tokens(raw, &limits).expect("tokens");
            assert_eq!(&buf[..count], tokens.as_slice(), "{raw}");
            let mut fast = Vec::new();
            expand_shorthand_into(shorthand, raw, &limits, &mut fast);
            let Some(spec) = shorthand_spec(shorthand) else {
                panic!("spec {shorthand:?}");
            };
            let mut slow = Vec::new();
            expand_tokens_into(shorthand, spec, &tokens, &limits, &mut slow).expect("slow expand");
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
    fn minified_values_split_at_token_boundaries() {
        assert_eq!(
            values(Border, "1px solid#000"),
            values(Border, "1px solid #000")
        );
        assert_eq!(
            values(Margin, "calc(10px)calc(20px)"),
            ["calc(10px)", "calc(20px)", "calc(10px)", "calc(20px)"]
        );
        assert_eq!(
            values(
                Transition,
                "opacity .2s ease,color .3s cubic-bezier(.4,0,.2,1)0s"
            ),
            [
                "opacity, color",
                ".2s, .3s",
                "ease, cubic-bezier(.4,0,.2,1)",
                "0s, 0s",
                "normal, normal",
            ]
        );
        assert_eq!(
            values(Background, "#fff url(a.png)no-repeat"),
            [
                "url(a.png)",
                "initial",
                "initial",
                "initial",
                "no-repeat",
                "initial",
                "initial",
                "initial",
                "#fff"
            ]
        );
        assert!(expanded(Border, "1px solidred").is_empty());
        assert!(expanded(Margin, "calc(10px)foo").is_empty());
    }

    #[test]
    fn font_shorthand_rules_from_font_parsing() {
        // Stylo shorthands.rs font: order of style/weight/small-caps/stretch/normal.
        assert_eq!(
            values(
                Font,
                "normal normal italic small-caps larger/calc(120% + 1.2em) monospace"
            ),
            [
                "italic",
                "small-caps",
                "normal",
                "normal",
                "normal",
                "normal",
                "none",
                "normal",
                "auto",
                "auto",
                "normal",
                "normal",
                "normal",
                "normal",
                "normal",
                "normal",
                "larger",
                "calc(120% + 1.2em)",
                "monospace",
            ]
        );
        assert_eq!(
            values(Font, "small-caps medium/normal FB Armada"),
            [
                "normal",
                "small-caps",
                "normal",
                "normal",
                "normal",
                "normal",
                "none",
                "normal",
                "auto",
                "auto",
                "normal",
                "normal",
                "normal",
                "normal",
                "normal",
                "normal",
                "medium",
                "normal",
                "FB Armada",
            ]
        );
        assert!(expanded(
            Font,
            "normal normal normal normal normal 20%/1.2 \"FB Armada\""
        )
        .is_empty());
        assert!(expanded(Font, "100% larger / 2 fantasy").is_empty());
        assert!(expanded(Font, "normal small-caps 12px / 1.2").is_empty());
    }

    #[test]
    fn font_shorthand_expands_all_sub_properties() {
        // WPT css-fonts/parsing/font-computed.html and font-valid.html.
        let full = "italic small-caps ultra-condensed bold \
            calc(30% - 40px)/calc(120% + 1.2em) Non-Generic Example Family Name";
        let got = expanded(Font, full);
        let find = |prop: PropertyId| {
            got.iter()
                .find(|(p, _)| *p == prop)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(got.len(), 19);
        assert_eq!(find(FontStyle), Some("italic"));
        assert_eq!(find(FontVariantCaps), Some("small-caps"));
        assert_eq!(find(FontWeight), Some("bold"));
        assert_eq!(find(FontWidth), Some("ultra-condensed"));
        assert_eq!(find(FontSize), Some("calc(30% - 40px)"));
        assert_eq!(find(LineHeight), Some("calc(120% + 1.2em)"));
        for value in [
            "16px/calc(2) serif",
            "16px/calc(1px + 2px) serif",
            "16px/min(1,2) serif",
            "larger/calc(120% + 1.2em) monospace",
        ] {
            assert!(!expanded(Font, value).is_empty(), "{value}");
        }
        assert_eq!(find(FontFamily), Some("Non-Generic Example Family Name"));
        assert_eq!(find(FontVariantEmoji), Some("normal"));
        let oblique = expanded(Font, "oblique 10deg 12px Arial");
        assert_eq!(
            oblique.first().map(|(_, v)| v.as_str()),
            Some("oblique 10deg")
        );
        let quoted = expanded(Font, "12px \"FB Armada\", serif");
        assert_eq!(
            quoted
                .iter()
                .find(|(p, _)| *p == FontFamily)
                .map(|(_, v)| v.as_str()),
            Some("\"FB Armada\", serif")
        );
        assert_eq!(
            values(Font, "italic 12px Arial"),
            [
                "italic", "normal", "normal", "normal", "normal", "normal", "none", "normal",
                "auto", "auto", "normal", "normal", "normal", "normal", "normal", "normal", "12px",
                "normal", "Arial",
            ]
        );
        assert_eq!(
            values(Font, "icon"),
            [
                "normal", "normal", "normal", "normal", "normal", "normal", "none", "normal",
                "auto", "auto", "normal", "normal", "normal", "normal", "normal", "normal", "16px",
                "normal", "Arial",
            ]
        );
        for keyword in [
            "caption",
            "menu",
            "message-box",
            "small-caption",
            "status-bar",
        ] {
            assert_eq!(values(Font, keyword), values(Font, "icon"), "{keyword}");
        }
        assert!(expanded(Font, "icon bold").is_empty());
        assert_eq!(values(Font, "inherit"), ["inherit"; 19]);
        assert_eq!(values(Font, "revert-layer"), ["revert-layer"; 19]);
        assert!(expanded(Font, "italic italic 12px Arial").is_empty());
        assert!(expanded(Font, "small-caps small-caps 12px Arial").is_empty());
        assert!(expanded(Font, "condensed expanded 12px Arial").is_empty());
        assert!(expanded(Font, "bold 1001 12px Arial").is_empty());
        assert!(expanded(Font, "12px").is_empty());
        assert!(expanded(Font, "12px Arial /").is_empty());
    }

    #[test]
    fn flex_shorthand_rules_from_flexbox_parsing() {
        // WPT css-flexbox/parsing/flex-valid.html and flex-invalid.html.
        assert_eq!(values(Flex, "1 2 3px"), ["1", "2", "3px"]);
        assert_eq!(values(Flex, "auto 0"), ["0", "1", "auto"]);
        assert_eq!(
            values(Flex, "calc(1) calc(2 + 1) calc(3px)"),
            ["calc(1)", "calc(2 + 1)", "calc(3px)"]
        );
        for value in [
            "2 3 4",
            "1 -1",
            "1 3px 2",
            "1 auto 1",
            "1 2 calc(0)",
            "1 2 calc(3 - 3)",
            "none 1",
            "0 0 1",
            "0 0px 0",
        ] {
            assert!(expanded(Flex, value).is_empty(), "{value}");
        }
        // WPT css-flexbox/balance/flex-flow-valid.html.
        assert_eq!(
            values(FlexFlow, "column wrap-reverse balance"),
            ["column", "wrap-reverse balance"]
        );
        assert_eq!(values(FlexFlow, "balance wrap row"), ["row", "balance"]);
    }

    #[test]
    fn grid_rules_from_grid_parsing() {
        // WPT css-grid/parsing/grid-row-invalid.html and grid-area-valid.html.
        for value in [
            "0 / 6",
            "4 4 / 3 span",
            "-3 span / -4",
            "first last / 3 span",
        ] {
            assert!(expanded(GridRow, value).is_empty(), "{value}");
        }
        assert_eq!(values(GridRow, "-zπ"), ["-zπ", "-zπ"]);
        assert_eq!(
            values(GridArea, "span 2"),
            ["span 2", "auto", "auto", "auto"]
        );
        // Stylo shorthands.rs parse_grid_template and WPT grid-template-shorthand-valid.
        let template = |raw: &str| {
            expand_grid_template(raw, &StyleLimits::default())
                .unwrap_or_default()
                .into_iter()
                .map(|d| (d.property, d.value))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            template("\"a\" 10px \"b\" 20px / 30px"),
            [
                (GridTemplateRows, "10px 20px".to_owned()),
                (GridTemplateColumns, "30px".to_owned()),
                (GridTemplateAreas, "\"a\" \"b\"".to_owned()),
            ]
        );
        assert_eq!(
            template("\"a\" [a] \"b\" [a] / 0"),
            [
                (GridTemplateRows, "auto [a] auto [a]".to_owned()),
                (GridTemplateColumns, "0".to_owned()),
                (GridTemplateAreas, "\"a\" \"b\"".to_owned()),
            ]
        );
        for (value, rows) in [
            ("\"a\" 40px[b] \"c\"", "40px [b] auto"),
            (
                "[s] \"a\" 40px [b][ c  d ] \"c\" [e]",
                "[s] 40px [b c d] auto [e]",
            ),
            ("[] \"a\" [] [b] \"c\"", "auto [b] auto"),
        ] {
            let decls = template(value);
            assert_eq!(
                decls.first(),
                Some(&(GridTemplateRows, rows.to_owned())),
                "{value}"
            );
            assert!(
                longhand_accepts(GridTemplateRows, rows, &StyleLimits::default()),
                "{rows}"
            );
        }
        assert!(template("\"a\" [b] [c]").is_empty());
        for value in [
            "auto",
            "10px",
            "10px \"a\"",
            "[] 10px \"a\"",
            "\"a\" none",
            "\"a\" / none",
        ] {
            assert!(
                expand_grid_template(value, &StyleLimits::default()).is_none(),
                "{value}"
            );
        }
        // WPT css-grid/parsing/grid-shorthand-valid.html.
        assert_eq!(
            values(Grid, "none / none"),
            ["none", "none", "none", "row", "initial", "initial"]
        );
        assert_eq!(
            values(Grid, "dense auto-flow 1fr / 100px"),
            ["none", "100px", "none", "row dense", "initial", "1fr"]
        );
        for value in [
            "10px",
            "none / \"a\"",
            "auto / auto-flow foo()",
            "none none",
        ] {
            assert!(expanded(Grid, value).is_empty(), "{value}");
        }
    }

    #[test]
    fn grid_shorthands_keep_many_tracks_and_areas() {
        let count = 1025;
        let auto_rows = format!("auto-flow {} / 1fr", vec!["0"; count].join(" "));
        let rows = values(Grid, &auto_rows);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[5].split_ascii_whitespace().count(), count);
        let auto_columns = format!("40px / auto-flow {}", vec!["0"; count].join(" "));
        let columns = values(Grid, &auto_columns);
        assert_eq!(columns.len(), 6);
        assert_eq!(columns[4].split_ascii_whitespace().count(), count);
        let areas = vec!["\"a\""; 40_000].join(" ");
        let template = values(GridTemplate, &areas);
        assert_eq!(template.len(), 3);
        assert_eq!(template[2].matches("\"a\"").count(), 40_000);
    }

    #[test]
    fn grid_shorthands_only_emit_accepted_longhands() {
        let limits = StyleLimits::default();
        let cases: &[(ShorthandId, &str)] = &[
            (GridTemplate, "\"a b\"min-content/1fr 2fr"),
            (GridTemplate, "\"a b\"\"c c\"/auto 1fr"),
            (GridTemplate, "\"a\"40px\"b\"auto"),
            (GridTemplate, "\"a\" 10px \"b\" 20px / 30px"),
            (GridTemplate, "\"a\" [a] \"b\" [a] / 0"),
            (GridTemplate, "\"a b\"\"c c"),
            (GridTemplate, "\"a\" 40px 20px"),
            (GridTemplate, "\"a\" none"),
            (GridTemplate, "\"a\" / none"),
            (GridTemplate, "[] 10px \"a\""),
            (Grid, "10px 10px / minmax(auto, 0px)"),
            (Grid, "auto-flow dense 20px / 1fr 1fr"),
            (Grid, "1fr / auto-flow dense 20px"),
            (Grid, "none / none"),
            (Grid, "dense auto-flow 1fr / 100px"),
            (Grid, "none"),
            (Grid, "10px"),
            (Grid, "none / \"a\""),
            (Grid, "auto / auto-flow foo()"),
            (Grid, "none none"),
            (GridColumn, "1 / 3"),
            (GridColumn, "header"),
            (GridRow, "span 2 / -1"),
            (GridArea, "a / b / c / d"),
            (GridArea, "span 2"),
        ];
        for &(shorthand, raw) in cases {
            let mut out = Vec::new();
            expand_shorthand_into(shorthand, raw, &limits, &mut out);
            for decl in &out {
                assert!(
                    parse_css_wide(&decl.value).is_some()
                        || longhand_accepts(decl.property, &decl.value, &limits),
                    "{shorthand:?} {raw}: {:?} {:?}",
                    decl.property,
                    decl.value
                );
            }
        }
    }

    #[test]
    fn place_rules_from_align_parsing() {
        // WPT css-align/parsing/place-content-valid.html and computed.html.
        assert_eq!(
            values(PlaceContent, "first baseline"),
            ["baseline", "start"]
        );
        assert_eq!(
            values(PlaceContent, "last baseline"),
            ["last baseline", "start"]
        );
        for value in [
            "auto",
            "self-start",
            "left",
            "unsafe right stretch",
            "first baseline first baseline",
            "baseline safe",
        ] {
            assert!(expanded(PlaceContent, value).is_empty(), "{value}");
        }
        // WPT css-align/parsing/place-items-valid.html.
        assert_eq!(
            values(PlaceItems, "stretch legacy left"),
            ["stretch", "legacy left"]
        );
        assert_eq!(
            values(PlaceItems, "first baseline right legacy"),
            ["baseline", "legacy right"]
        );
        for value in [
            "auto",
            "space-around",
            "left",
            "unsafe right",
            "legacy center",
            "baseline safe",
            "center revert-rule",
            "center inherit",
            "center initial",
            "center unset",
            "center revert",
            "center revert-layer",
        ] {
            assert!(expanded(PlaceItems, value).is_empty(), "{value}");
        }
        for value in ["right", "normal safe", "normal safe normal", "unsafe left"] {
            assert!(expanded(PlaceSelf, value).is_empty(), "{value}");
        }
    }

    #[test]
    fn list_decoration_outline_and_box_rules() {
        // WPT css-lists/parsing/list-style-valid.html and computed.sub.html.
        assert_eq!(
            values(ListStyle, "inside none disc"),
            ["inside", "none", "disc"]
        );
        assert_eq!(
            values(ListStyle, "outside none square"),
            ["outside", "none", "square"]
        );
        assert_eq!(
            values(ListStyle, "inside symbols(\"a\")"),
            ["inside", "initial", "symbols(\"a\")"]
        );
        assert_eq!(
            values(ListStyle, "square linear-gradient(red,blue) inside"),
            ["inside", "linear-gradient(red,blue)", "square"]
        );
        assert_eq!(
            values(ListStyle, "outside outside"),
            ["outside", "initial", "outside"]
        );
        assert_eq!(values(ListStyle, "none none"), ["initial", "none", "none"]);
        assert!(expanded(ListStyle, "none none none").is_empty());
        // WPT css-text-decor/parsing/text-decoration-valid.html and invalid.html.
        assert_eq!(
            values(TextDecoration, "underline overline line-through blink red"),
            [
                "underline overline line-through blink",
                "initial",
                "initial",
                "red"
            ]
        );
        assert!(expanded(TextDecoration, "overline blue underline").is_empty());
        assert_eq!(
            values(TextDecoration, "from-font"),
            ["initial", "from-font", "initial", "initial"]
        );
        // WPT css-ui/parsing/outline-valid.html.
        assert_eq!(values(Outline, "auto"), ["initial", "auto", "initial"]);
        // WPT css-box/parsing/padding-invalid.html and margin-invalid.html.
        assert!(expanded(Padding, "10px border-box").is_empty());
        assert!(expanded(Padding, "calc(2em + 3ex) auto").is_empty());
        assert!(expanded(PaddingBlock, "20% -10px").is_empty());
        assert!(expanded(PaddingInline, "-20% calc(20% + 10px)").is_empty());
        assert!(expanded(Margin, "10px border-box").is_empty());
        assert!(expanded(Inset, "20%, calc(10px - 0.5em)").is_empty());
        assert!(expanded(InsetBlock, "0deg").is_empty());
        // WPT css-borders/parsing/border-radius-invalid.html.
        assert!(expanded(BorderRadius, "1px -2px").is_empty());
        // WPT css-text/parsing/text-wrap-valid.html.
        assert_eq!(values(TextWrap, "nowrap stable"), ["nowrap", "stable"]);
    }

    #[test]
    fn animation_shorthand_resets_range_longhands() {
        let decls = expanded(Animation, "fade 1s");
        assert!(decls.contains(&(AnimationTimeline, "auto".to_owned())));
        assert!(decls.contains(&(AnimationRangeStart, "normal".to_owned())));
        assert!(decls.contains(&(AnimationRangeEnd, "normal".to_owned())));
        let wide = expanded(Animation, "inherit");
        assert!(wide.contains(&(AnimationTimeline, "inherit".to_owned())));
        assert!(wide.contains(&(AnimationRangeStart, "inherit".to_owned())));
        assert!(wide.contains(&(AnimationRangeEnd, "inherit".to_owned())));
    }

    #[test]
    fn animation_range_shorthand_defaults() {
        assert_eq!(values(AnimationRange, "entry"), ["entry", "entry"]);
        assert_eq!(values(AnimationRange, "entry 10%"), ["entry 10%", "entry"]);
        assert_eq!(values(AnimationRange, "20%"), ["20%", "normal"]);
        assert_eq!(
            values(AnimationRange, "normal normal"),
            ["normal", "normal"]
        );
        assert_eq!(
            values(AnimationRange, "entry 0% exit 0%"),
            ["entry 0%", "exit 0%"]
        );
        assert_eq!(
            values(AnimationRange, "entry, exit"),
            ["entry, exit", "entry, exit"]
        );
        assert_eq!(
            values(AnimationRange, "entry calc(10% + 10px) exit 20px"),
            ["entry calc(10% + 10px)", "exit 20px"]
        );
        assert_eq!(values(AnimationRange, "scroll"), ["scroll", "scroll"]);
        assert_eq!(
            values(AnimationRange, "contain scroll"),
            ["contain", "scroll"]
        );
        assert_eq!(
            values(AnimationRange, "scroll 50%"),
            ["scroll 50%", "scroll"]
        );
        assert!(expanded(AnimationRange, "thing").is_empty());
        assert!(expanded(AnimationRange, "entry 10% extra").is_empty());
        assert!(expanded(AnimationRange, "contain revert-rule").is_empty());
        assert!(expanded(TimelineTrigger, "cover revert-rule").is_empty());
    }

    #[test]
    fn timeline_shorthands_expand_like_chrome() {
        assert_eq!(values(ScrollTimeline, "--a block"), ["--a", "block"]);
        assert_eq!(
            values(ScrollTimeline, "--a x, --b"),
            ["--a, --b", "x, block"]
        );
        assert_eq!(
            values(ViewTimeline, "--a 10px inline"),
            ["--a", "inline", "10px"]
        );
        assert_eq!(
            values(ViewTimeline, "--a auto 10px"),
            ["--a", "block", "auto 10px"]
        );
        assert!(expanded(ScrollTimeline, "block --a").is_empty());
        assert!(expanded(ViewTimeline, "--a inline inline").is_empty());
        assert_eq!(values(InterestDelay, "100ms"), ["100ms", "100ms"]);
        assert_eq!(values(InterestDelay, "100ms normal"), ["100ms", "normal"]);
        assert!(expanded(InterestDelay, "-5ms").is_empty());
        assert_eq!(
            values(TimelineTriggerActivationRange, "entry 10%"),
            ["entry 10%", "entry"]
        );
        assert_eq!(
            values(TimelineTriggerActiveRange, "normal"),
            ["normal", "auto"]
        );
        assert_eq!(
            values(TimelineTrigger, "--a scroll() entry exit / entry"),
            ["--a", "scroll()", "entry", "exit", "entry", "entry"]
        );
        assert_eq!(
            values(TimelineTrigger, "--a --b"),
            ["--a", "--b", "normal", "normal", "auto", "auto"]
        );
        assert!(expanded(TimelineTrigger, "--a scroll() entry /").is_empty());
        assert!(expanded(TimelineTrigger, "--a scroll() auto").is_empty());
    }

    #[test]
    fn borrowed_border_shorthands_reuse_tokens() {
        let limits = StyleLimits::default();
        let raw = "1px solid #ccc";
        let decls = expand_borrowed(Border, raw, &limits).expect("borrowed border");
        let entries: Vec<_> = borrowed_iter(&decls).collect();
        assert_eq!(entries.len(), 17);
        assert_eq!(entries[0], (BorderTopWidth, "1px"));
        assert_eq!(entries[1], (BorderTopStyle, "solid"));
        assert_eq!(entries[2], (BorderTopColor, "#ccc"));
        assert_eq!(entries[12], (BorderImageSource, "initial"));
        assert_eq!(entries[16], (BorderImageRepeat, "initial"));
        assert!(std::ptr::eq(entries[0].1.as_ptr(), raw.as_ptr()));
        let missing = expand_borrowed(Border, "1px solid", &limits).expect("borrowed border");
        let missing: Vec<_> = borrowed_iter(&missing).collect();
        assert_eq!(missing[2], (BorderTopColor, "initial"));
        let invalid = expand_borrowed(Border, "bogus(1px) solid", &limits).expect("borrowed");
        assert_eq!(borrowed_iter(&invalid).count(), 0);
        let block = expand_borrowed(BorderBlock, "1px solid red", &limits).expect("borrowed");
        assert_eq!(borrowed_iter(&block).count(), 6);
        let wide = expand_borrowed(Outline, "inherit", &limits).expect("borrowed");
        assert_eq!(
            borrowed_iter(&wide).collect::<Vec<_>>(),
            [
                (OutlineWidth, "inherit"),
                (OutlineStyle, "inherit"),
                (OutlineColor, "inherit"),
            ]
        );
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

    #[test]
    fn border_resets_border_image_only() {
        let resets = [
            BorderImageSource,
            BorderImageSlice,
            BorderImageWidth,
            BorderImageOutset,
            BorderImageRepeat,
        ];
        let border = expanded(Border, "1px solid red");
        assert_eq!(border.len(), 17);
        assert_eq!(
            border.iter().skip(12).map(|(p, _)| *p).collect::<Vec<_>>(),
            resets
        );
        assert!(border.iter().skip(12).all(|(_, value)| value == "initial"));
        let others: &[(ShorthandId, &str)] = &[
            (BorderTop, "1px solid red"),
            (BorderRight, "1px solid red"),
            (BorderBottom, "1px solid red"),
            (BorderLeft, "1px solid red"),
            (BorderWidth, "1px"),
            (BorderStyle, "solid"),
            (BorderColor, "red"),
            (BorderBlock, "1px solid red"),
            (BorderInline, "1px solid red"),
        ];
        for &(shorthand, value) in others {
            let ids = props(shorthand, value);
            assert!(
                !ids.iter().any(|prop| resets.contains(prop)),
                "{shorthand:?}"
            );
        }
        let (_, border_longhands) = shorthand_longhands("border").expect("border shorthand");
        assert!(border_longhands.ends_with(&resets));
        let (_, top_longhands) = shorthand_longhands("border-top").expect("border-top shorthand");
        assert!(!top_longhands.iter().any(|prop| resets.contains(prop)));
        assert_eq!(values(Border, "inherit"), ["inherit"; 17]);
        assert_eq!(values(BorderTop, "inherit"), ["inherit"; 3]);
        assert!(expanded(Border, "bogus(1px) solid").is_empty());
        assert!(expanded(BorderTop, "bogus(1px) solid").is_empty());
    }

    #[test]
    fn marker_and_page_break_shorthands() {
        assert_eq!(
            props(Marker, "url(m.svg)"),
            [MarkerStart, MarkerMid, MarkerEnd]
        );
        assert_eq!(values(Marker, "url(m.svg)"), ["url(m.svg)"; 3]);
        assert_eq!(values(Marker, "inherit"), ["inherit"; 3]);
        assert_eq!(values(Marker, "var(--x)"), ["var(--x)"; 3]);
        assert!(expanded(Marker, "bogus").is_empty());
        let cases: &[(ShorthandId, &str, &str)] = &[
            (PageBreakBefore, "always", "page"),
            (PageBreakBefore, "auto", "auto"),
            (PageBreakBefore, "left", "left"),
            (PageBreakBefore, "right", "right"),
            (PageBreakBefore, "avoid", "avoid"),
            (PageBreakAfter, "always", "page"),
            (PageBreakAfter, "auto", "auto"),
            (PageBreakAfter, "left", "left"),
            (PageBreakAfter, "right", "right"),
            (PageBreakAfter, "avoid", "avoid"),
            (PageBreakInside, "auto", "auto"),
            (PageBreakInside, "avoid", "avoid"),
        ];
        for &(shorthand, input, expected) in cases {
            assert_eq!(
                values(shorthand, input),
                [expected],
                "{shorthand:?} {input}"
            );
            for wide in ["initial", "inherit", "unset", "revert", "revert-layer"] {
                assert_eq!(values(shorthand, wide), [wide], "{shorthand:?} {wide}");
            }
            assert_eq!(values(shorthand, "var(--x)"), ["var(--x)"], "{shorthand:?}");
        }
        let invalid: &[(ShorthandId, &str)] = &[
            (PageBreakBefore, "column"),
            (PageBreakBefore, "page"),
            (PageBreakBefore, "recto"),
            (PageBreakBefore, "verso"),
            (PageBreakBefore, "avoid-page"),
            (PageBreakAfter, "column"),
            (PageBreakAfter, "page"),
            (PageBreakAfter, "recto"),
            (PageBreakAfter, "verso"),
            (PageBreakAfter, "avoid-page"),
            (PageBreakInside, "always"),
            (PageBreakInside, "avoid-page"),
            (PageBreakInside, "column"),
        ];
        for &(shorthand, input) in invalid {
            assert!(
                expanded(shorthand, input).is_empty(),
                "{shorthand:?} {input}"
            );
        }
    }

    #[test]
    fn multi_layer_shorthands_keep_many_layers() {
        let count = 65;
        let over = vec!["add"; count].join(",");
        let mask = values(Mask, &over);
        assert_eq!(mask.len(), 9);
        assert!(mask.iter().all(|value| value.split(", ").count() == count));
        let bg_over = vec!["url(x.png)"; count].join(",");
        let bg = values(Background, &bg_over);
        assert_eq!(bg.len(), 9);
        assert_eq!(bg[0].matches("url(x.png)").count(), count);
    }

    #[test]
    fn comma_list_shorthands_keep_many_layers() {
        let cases: &[(ShorthandId, &str, usize)] = &[
            (Transition, "a", 5),
            (Animation, "a", 11),
            (AnimationRange, "normal", 2),
            (BackgroundPosition, "1px", 2),
            (MaskPosition, "1px", 2),
        ];
        let count = 1025;
        for &(shorthand, layer, longhands) in cases {
            let over = vec![layer; count].join(",");
            let values = values(shorthand, &over);
            assert_eq!(values.len(), longhands, "{shorthand:?}");
            let single = if shorthand == Animation { 3 } else { 0 };
            let (layered, trailing) = values.split_at(values.len() - single);
            assert!(
                layered
                    .iter()
                    .all(|value| value.split(", ").count() == count),
                "{shorthand:?} dropped layers"
            );
            if shorthand == Animation {
                assert_eq!(trailing, ["auto", "normal", "normal"]);
            }
        }
        assert_eq!(values(Transition, "opacity 1s, transform 2s").len(), 5);
    }

    #[test]
    fn gap_rule_shorthands_expand_like_chromium() {
        assert_eq!(
            values(ColumnRule, "1px solid red, 2px dashed blue"),
            ["1px, 2px", "solid, dashed", "red, blue"]
        );
        assert_eq!(
            values(Rule, "solid red"),
            ["medium", "solid", "red", "medium", "solid", "red"]
        );
        assert_eq!(
            values(Rule, "repeat(2, 1px solid red)"),
            [
                "repeat(2, 1px)",
                "repeat(2, solid)",
                "repeat(2, red)",
                "repeat(2, 1px)",
                "repeat(2, solid)",
                "repeat(2, red)"
            ]
        );
        assert_eq!(
            values(ColumnRule, "1px solid red,"),
            ["1px", "solid", "red"]
        );
        assert_eq!(values(RuleColor, "red, blue"), ["red, blue", "red, blue"]);
        assert_eq!(values(RuleBreak, "normal"), ["normal", "normal"]);
        assert_eq!(values(RuleVisibilityItems, "around"), ["around", "around"]);
        assert_eq!(values(ColumnRuleInsetStart, "1px"), ["1px", "1px"]);
        assert_eq!(
            values(RuleInsetCap, "1px 2px"),
            ["1px", "2px", "1px", "2px"]
        );
        assert_eq!(
            values(RuleInset, "1px 2px / 3px"),
            ["1px", "2px", "3px", "3px", "1px", "2px", "3px", "3px"]
        );
        assert!(expanded(ColumnRule, "1px solid red 2px").is_empty());
        assert!(expanded(ColumnRule, "solid solid").is_empty());
        assert!(expanded(RuleBreak, "none intersection").is_empty());
        assert!(expanded(ColumnRuleInsetStart, "1px 2px").is_empty());
        assert!(expanded(ColumnRuleInset, "1px / 2px / 3px").is_empty());
        assert!(expanded(RuleInset, "/ 1px").is_empty());
        assert!(expanded(ColumnRuleInset, "1px / 2px 3px 4px").is_empty());
        assert!(expanded(RuleInsetCap, "1px 2px 3px").is_empty());
        assert!(expanded(ColumnRule, "repeat(auto, 1px) repeat(auto, 2px)").is_empty());
        assert!(expanded(Rule, "repeat(0, 1px solid red)").is_empty());
        assert_eq!(
            values(RowRule, "1px solid red, 2px dashed blue"),
            ["1px, 2px", "solid, dashed", "red, blue"]
        );
        assert_eq!(
            values(Rule, "repeat(2, 1px solid red, 2px dashed blue)"),
            [
                "repeat(2, 1px, 2px)",
                "repeat(2, solid, dashed)",
                "repeat(2, red, blue)",
                "repeat(2, 1px, 2px)",
                "repeat(2, solid, dashed)",
                "repeat(2, red, blue)"
            ]
        );
        assert_eq!(values(RuleStyle, "solid, dashed"), ["solid, dashed"; 2]);
        assert_eq!(values(RuleWidth, "thin, 2px"), ["thin, 2px"; 2]);
        assert_eq!(values(ColumnRuleInsetCap, "1px 2px"), ["1px", "2px"]);
        assert_eq!(values(ColumnRuleInsetEnd, "1px"), ["1px"; 2]);
        assert_eq!(
            values(ColumnRuleInset, "1px / 2px"),
            ["1px", "1px", "2px", "2px"]
        );
        assert_eq!(
            values(RowRuleInset, "1px 2px / 3px 4px"),
            ["1px", "2px", "3px", "4px"]
        );
        assert_eq!(values(RuleInsetStart, "overlap-join"), ["overlap-join"; 4]);
        assert_eq!(values(RuleInsetEnd, "1px"), ["1px"; 4]);
        assert_eq!(
            values(RuleInsetJunction, "overlap-join 1px"),
            ["overlap-join", "1px", "overlap-join", "1px"]
        );
        assert_eq!(
            values(ColumnRule, "repeat(2, 1px solid red,)"),
            ["repeat(2, 1px)", "repeat(2, solid)", "repeat(2, red)"]
        );
        assert!(expanded(Rule, "repeat(2, 1px solid red, , 2px dashed blue)").is_empty());
        assert!(expanded(
            RowRule,
            "repeat(auto, solid red), repeat(auto, dashed blue)"
        )
        .is_empty());
    }
}
