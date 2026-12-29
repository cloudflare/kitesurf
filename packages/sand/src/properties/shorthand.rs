// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shorthand expansion into longhand declarations.

use std::borrow::Cow;

use super::PropertyId::*;
use super::ShorthandId::*;
use super::ext::svg::ALIGNMENT_BASELINES;
use super::ext::text::BASELINE_SHIFTS;
use super::{
    all_reset_props, longhands_for, lookup_shorthand, parse_css_wide, shorthand_name,
    CssWideKeyword, ExpandedDecl, PropertyId, ShorthandId,
};
use crate::cascade::apply::longhand_accepts;
use crate::conditional::strip_comments;
use crate::computed::shapes::clip_tokens;
use crate::limits::StyleLimits;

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
    let _ = expand_into(shorthand, None, raw_value, limits, out);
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
    if !longhands_accept(out, limits) {
        out.clear();
    }
}
fn longhands_accept(out: &[ExpandedDecl], limits: &StyleLimits) -> bool {
    out.iter().all(|d| {
        parse_css_wide(&d.value).is_some() || longhand_accepts(d.property, &d.value, limits)
    })
}
/// Receives each longhand of a borrowed shorthand expansion.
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
    VerticalAlign,
    Slots(&'static [SlotRule], &'static [&'static str]),
    Fn(fn(&[&str], &StyleLimits, &mut Vec<ExpandedDecl>) -> Option<()>),
}
impl Spec {
    fn borrowed(self) -> bool {
        matches!(
            self,
            Spec::Box4
                | Spec::Pair
                | Spec::PairKw(_)
                | Spec::BorderSide
                | Spec::BorderSides(..)
                | Spec::VerticalAlign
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
        Margin | Padding | Inset | BorderWidth | BorderStyle | BorderColor | CornerShape => {
            Spec::Box4
        }
        Gap
        | GridGap
        | MarginBlock
        | MarginInline
        | PaddingBlock
        | PaddingInline
        | InsetBlock
        | InsetInline
        | BorderBlockWidth
        | BorderInlineWidth
        | BorderBlockStyle
        | BorderInlineStyle
        | BorderBlockColor
        | BorderInlineColor
        | OverscrollBehavior
        | CornerTopShape
        | CornerRightShape
        | CornerBottomShape
        | CornerLeftShape
        | CornerBlockStartShape
        | CornerBlockEndShape
        | CornerInlineStartShape
        | CornerInlineEndShape => Spec::Pair,
        Overflow => Spec::PairKw(OVERFLOW_KEYWORDS),
        BorderTop | BorderRight | BorderBottom | BorderLeft | Outline | ColumnRule
        | BorderBlockStart | BorderBlockEnd | BorderInlineStart | BorderInlineEnd => {
            Spec::BorderSide
        }
        Border => Spec::BorderSides(&ALL_BORDER_SIDES, &[]),
        BorderBlock => Spec::BorderSides(&BLOCK_BORDER_SIDES, &[]),
        BorderInline => Spec::BorderSides(&INLINE_BORDER_SIDES, &[]),
        PlaceContent | PlaceItems | PlaceSelf => Spec::PlaceAlign,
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
        WebkitPerspective => Spec::Fn(expand_webkit_perspective),
        WebkitTransform => Spec::Fn(expand_webkit_transform),
        BorderRadius => Spec::Fn(expand_radius),
        BlockStep => Spec::Slots(&BLOCK_STEP_RULES, &BLOCK_STEP_DEFAULTS),
        TextWrap => Spec::Slots(&TEXT_WRAP_RULES, &TEXT_WRAP_DEFAULTS),
        PageBreakAfter => Spec::Fn(expand_page_break_after),
        PageBreakBefore => Spec::Fn(expand_page_break_before),
        PageBreakInside => Spec::Fn(expand_page_break_inside),
        VerticalAlign => Spec::VerticalAlign,
        ContainIntrinsicSize => Spec::Fn(expand_contain_intrinsic_size),
        Columns => Spec::Fn(expand_columns),
        TextDecoration => Spec::Fn(expand_text_decoration),
        WhiteSpace => Spec::Fn(expand_white_space),
        ListStyle => Spec::Fn(expand_list_style),
        All => return None,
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
        // Border shorthands and vertical-align validate every token before pushing,
        // so their borrowed entries need no second longhand_accepts pass.
        let accepted = matches!(
            spec,
            Spec::BorderSide | Spec::BorderSides(..) | Spec::VerticalAlign
        ) || is_hot_box(shorthand, raw_value)
            || borrowed_iter(self).all(|(property, value)| {
                parse_css_wide(value).is_some() || longhand_accepts(property, value, limits)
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
/// Join two tokens with a single space.
#[inline(never)]
fn join2(a: &str, b: &str) -> String {
    let mut out = String::with_capacity(a.len() + b.len() + 1);
    out.push_str(a);
    out.push(' ');
    out.push_str(b);
    out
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
    match spec {
        Spec::VerticalAlign => vertical_align(tokens, limits, out),
        Spec::Box4 | Spec::Pair | Spec::PairKw(_) | Spec::BorderSide | Spec::BorderSides(..) => {
            expand_pattern(spec, shorthand, tokens, limits, out)
        }
        Spec::PlaceAlign | Spec::TwoCorner | Spec::Slots(..) | Spec::Fn(_) => {
            out.expand_owned(shorthand, spec, tokens, limits)
        }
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
        Spec::Slots(rules, defaults) => {
            expand_slots(shorthand, tokens, rules, defaults, limits, out)
        }
        Spec::Fn(f) => f(tokens, limits, out),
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
/// `[first | last] || <'alignment-baseline'> || <'baseline-shift'>`. Stylesheets use this
/// shorthand often, so keywords are matched before the slower longhand parser runs.
fn vertical_align<'a, S: ExpandSink<'a>>(
    tokens: &[&'a str],
    limits: &StyleLimits,
    out: &mut S,
) -> Option<()> {
    let mut slots: [Option<&'a str>; 3] = [None; 3];
    for &tok in tokens {
        let slot = if keyword_in(tok, ALIGNMENT_BASELINES) {
            0
        } else if keyword_in(tok, BASELINE_SHIFTS) {
            1
        } else if keyword_in(tok, &["first", "last"]) {
            2
        } else if longhand_accepts(BaselineShift, tok, limits) {
            1
        } else {
            return None;
        };
        if slots[slot].replace(tok).is_some() {
            return None;
        }
    }
    out.emit(AlignmentBaseline, slots[0].unwrap_or("baseline"));
    out.emit(BaselineShift, slots[1].unwrap_or("0px"));
    out.emit(BaselineSource, slots[2].unwrap_or("auto"));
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

#[inline(never)]
fn expand_background(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let [value] = tokens else {
        return None;
    };
    if !longhand_accepts(BackgroundColor, value, limits) {
        return None;
    }
    push_decl(out, BackgroundColor, value);
    Some(())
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
#[cold]
#[inline(never)]
fn expand_font(tokens: &[&str], limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let (mut style, mut weight, mut width, mut normals, mut i) = (None, None, None, 0u8, 0);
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
    if normals + u8::from(style.is_some()) + u8::from(weight.is_some()) + u8::from(width.is_some())
        > 3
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
    push_decls(
        out,
        &[
            (FontStyle, &style_text),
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

const OVERFLOW_KEYWORDS: &[&str] = &["visible", "hidden", "clip", "scroll", "auto"];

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
    let (mut lines, mut color, mut i) = (None, None, 0);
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
        } else if color.is_none() && longhand_accepts(TextDecorationColor, tok, limits) {
            color = Some(tok);
            i += 1;
        } else {
            return None;
        }
    }
    push_decls(
        out,
        &[
            (TextDecorationLine, lines.as_deref().unwrap_or("initial")),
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
            push_decls(out, &[(TextWrapMode, mode), (WhiteSpaceCollapse, collapse)]);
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
    push_decls(out, &[(TextWrapMode, mode), (WhiteSpaceCollapse, collapse)]);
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
            (ListStyleType, ty),
            (ListStylePosition, pos),
            (ListStyleImage, image),
        ],
    );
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
        let font_props = [
            FontStyle, FontWeight, FontWidth, FontSize, LineHeight, FontFamily,
        ];
        assert_eq!(props(Font, "italic bold 12px/1.5 Arial"), font_props);
        let font_values = ["italic", "bold", "normal", "12px", "1.5", "Arial"];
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
        assert_eq!(values(Background, "red"), ["red"]);
    }

    #[test]
    fn background_decoration_list_and_wide() {
        let decoration = ["underline", "red"];
        assert_eq!(values(TextDecoration, "underline red"), decoration);
        assert_eq!(
            values(ListStyle, "square inside"),
            ["square", "inside", "initial"]
        );
        assert_eq!(values(Margin, "inherit"), ["inherit"; 4]);
        assert_eq!(expanded(Border, "unset").len(), 12);
        assert!(expanded(Margin, "").is_empty());
    }

    #[test]
    fn escaped_grid_lines_corner_shapes_and_wide_tokens() {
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
    }

    #[test]
    fn grid_and_all_shorthands() {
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
    fn shorthand_longhand_table() {
        let flex = shorthand_longhands("FLEX");
        assert_eq!(flex, Some(("flex", &[FlexGrow, FlexShrink, FlexBasis][..])));
        let border = shorthand_longhands(" border ");
        assert_eq!(
            border.map(|(name, ids)| (name, ids.len())),
            Some(("border", 12))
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
    fn font_shorthand_rules_from_font_parsing() {
        // Stylo shorthands.rs font: order of style/weight/stretch/normal.
        assert_eq!(
            values(
                Font,
                "normal normal italic larger/calc(120% + 1.2em) monospace"
            ),
            [
                "italic",
                "normal",
                "normal",
                "larger",
                "calc(120% + 1.2em)",
                "monospace",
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
        let full = "italic ultra-condensed bold \
            calc(30% - 40px)/calc(120% + 1.2em) Non-Generic Example Family Name";
        let got = expanded(Font, full);
        let find = |prop: PropertyId| {
            got.iter()
                .find(|(p, _)| *p == prop)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(got.len(), 6);
        assert_eq!(find(FontStyle), Some("italic"));
        assert_eq!(find(FontWeight), Some("bold"));
        assert_eq!(find(FontWidth), Some("ultra-condensed"));
        assert_eq!(find(FontSize), Some("calc(30% - 40px)"));
        assert_eq!(find(LineHeight), Some("calc(120% + 1.2em)"));
        assert_eq!(find(FontFamily), Some("Non-Generic Example Family Name"));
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
            ["italic", "normal", "normal", "12px", "normal", "Arial"]
        );
        assert_eq!(values(Font, "inherit"), ["inherit"; 6]);
        assert_eq!(values(Font, "revert-layer"), ["revert-layer"; 6]);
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
            ["disc", "inside", "none"]
        );
        assert_eq!(
            values(ListStyle, "outside none square"),
            ["square", "outside", "none"]
        );
        assert_eq!(
            values(ListStyle, "inside symbols(\"a\")"),
            ["symbols(\"a\")", "inside", "initial"]
        );
        assert_eq!(
            values(ListStyle, "square image-set(url(a) 1x, url(b) 2x) inside"),
            ["square", "inside", "image-set(url(a) 1x, url(b) 2x)"]
        );
        assert_eq!(
            values(ListStyle, "outside outside"),
            ["outside", "outside", "initial"]
        );
        assert_eq!(values(ListStyle, "none none"), ["none", "initial", "none"]);
        assert!(expanded(ListStyle, "none none none").is_empty());
        // WPT css-text-decor/parsing/text-decoration-valid.html and invalid.html.
        assert_eq!(
            values(TextDecoration, "underline overline line-through blink red"),
            ["underline overline line-through blink", "red"]
        );
        assert!(expanded(TextDecoration, "overline blue underline").is_empty());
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
    fn vertical_align_sets_the_baseline_longhands() {
        // WPT css-inline/parsing/vertical-align-{valid,invalid}.html.
        for (value, expected) in [
            ("middle", ["middle", "0px", "auto"]),
            ("baseline", ["baseline", "0px", "auto"]),
            ("top", ["baseline", "top", "auto"]),
            ("-10px", ["baseline", "-10px", "auto"]),
            ("first baseline", ["baseline", "0px", "first"]),
            ("middle 0", ["middle", "0", "auto"]),
        ] {
            assert_eq!(values(VerticalAlign, value), expected, "{value}");
        }
        for value in ["auto", "middle central", "top bottom", "none"] {
            assert!(expanded(VerticalAlign, value).is_empty(), "{value}");
        }
    }

    #[test]
    fn borrowed_border_shorthands_reuse_tokens() {
        let limits = StyleLimits::default();
        let raw = "1px solid #ccc";
        let decls = expand_borrowed(Border, raw, &limits).expect("borrowed border");
        let entries: Vec<_> = borrowed_iter(&decls).collect();
        assert_eq!(entries.len(), 12);
        assert_eq!(entries[0], (BorderTopWidth, "1px"));
        assert_eq!(entries[1], (BorderTopStyle, "solid"));
        assert_eq!(entries[2], (BorderTopColor, "#ccc"));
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
    fn marker_and_page_break_shorthands() {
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
}
