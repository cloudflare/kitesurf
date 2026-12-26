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
use crate::cascade::apply::longhand_accepts;
use crate::computed::grid::{self, GridLine, GridTrackList, TrackListItem};
use crate::limits::StyleLimits;
use crate::values::EvalContext;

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
fn expand_raw_into(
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
            let _ = expand_tokens(shorthand, &simple[..count], limits, out);
            return;
        }
    }
    let Some(tokens) = split_components(raw, limits) else {
        return;
    };
    if tokens.is_empty() {
        return;
    }
    let _ = expand_tokens(shorthand, &tokens, limits, out);
}

pub fn expand_shorthand_into(
    shorthand: ShorthandId,
    raw_value: &str,
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) {
    expand_raw_into(shorthand, raw_value, limits, out);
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

fn plain_px(tok: &str) -> Option<f32> {
    if tok == "0" {
        return Some(0.0);
    }
    let n = tok.strip_suffix("px")?.parse::<f32>().ok()?;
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
    Font "font" => [FontStyle, FontVariantAlternates, FontVariantCaps, FontVariantEastAsian,
        FontVariantLigatures, FontVariantNumeric, FontVariantPosition, FontWeight, FontWidth,
        FontSize, LineHeight, FontFamily, FontOpticalSizing, FontVariationSettings, FontKerning,
        FontFeatureSettings, FontLanguageOverride, FontSizeAdjust, FontVariantEmoji];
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
    BackgroundPosition "background-position" => [BackgroundPositionX, BackgroundPositionY];
    BlockStep "block-step" => [BlockStepSize, BlockStepInsert, BlockStepAlign, BlockStepRound];
    FontSynthesis "font-synthesis" => [FontSynthesisWeight, FontSynthesisStyle, FontSynthesisSmallCaps, FontSynthesisPosition];
    FontVariant "font-variant" => [FontVariantAlternates, FontVariantCaps, FontVariantEastAsian,
        FontVariantLigatures, FontVariantNumeric, FontVariantPosition, FontVariantEmoji];
    Mask "mask" => [MaskMode, MaskRepeat, MaskClip, MaskOrigin, MaskComposite,
        MaskPositionX, MaskPositionY, MaskSize, MaskImage];
    BorderImage "border-image" => [BorderImageOutset, BorderImageRepeat, BorderImageSlice,
        BorderImageSource, BorderImageWidth];
    ColumnRule "column-rule" => [ColumnRuleWidth, ColumnRuleStyle, ColumnRuleColor];
    ContainIntrinsicSize "contain-intrinsic-size" => [ContainIntrinsicWidth, ContainIntrinsicHeight];
    MaskPosition "mask-position" => [MaskPositionX, MaskPositionY];
    OverscrollBehavior "overscroll-behavior" => [OverscrollBehaviorX, OverscrollBehaviorY];
    PositionTry "position-try" => [PositionTryOrder, PositionTryFallbacks];
    Transition "transition" => [TransitionProperty, TransitionDuration, TransitionTimingFunction,
        TransitionDelay, TransitionBehavior];
    Animation "animation" => [AnimationName, AnimationDuration, AnimationTimingFunction,
        AnimationDelay, AnimationIterationCount, AnimationDirection, AnimationFillMode,
        AnimationPlayState];
    Columns "columns" => [ColumnWidth, ColumnCount, ColumnHeight, ColumnWrap];
    BorderTopRadius "border-top-radius" => [BorderTopLeftRadius, BorderTopRightRadius];
    BorderRightRadius "border-right-radius" => [BorderTopRightRadius, BorderBottomRightRadius];
    BorderBottomRadius "border-bottom-radius" => [BorderBottomLeftRadius, BorderBottomRightRadius];
    BorderLeftRadius "border-left-radius" => [BorderTopLeftRadius, BorderBottomLeftRadius];
    BorderBlockStartRadius "border-block-start-radius" => [BorderStartStartRadius, BorderStartEndRadius];
    BorderBlockEndRadius "border-block-end-radius" => [BorderEndStartRadius, BorderEndEndRadius];
    BorderInlineStartRadius "border-inline-start-radius" => [BorderStartStartRadius, BorderEndStartRadius];
    BorderInlineEndRadius "border-inline-end-radius" => [BorderStartEndRadius, BorderEndEndRadius];
    TextBox "text-box" => [TextBoxTrim, TextBoxEdge];
    CornerShape "corner-shape" => [CornerTopLeftShape, CornerTopRightShape,
        CornerBottomRightShape, CornerBottomLeftShape];
    CornerTopShape "corner-top-shape" => [CornerTopLeftShape, CornerTopRightShape];
    CornerRightShape "corner-right-shape" => [CornerTopRightShape, CornerBottomRightShape];
    CornerBottomShape "corner-bottom-shape" => [CornerBottomRightShape, CornerBottomLeftShape];
    CornerLeftShape "corner-left-shape" => [CornerBottomLeftShape, CornerTopLeftShape];
    CornerBlockStartShape "corner-block-start-shape" => [CornerStartStartShape, CornerStartEndShape];
    CornerBlockEndShape "corner-block-end-shape" => [CornerEndStartShape, CornerEndEndShape];
    CornerInlineStartShape "corner-inline-start-shape" => [CornerStartStartShape, CornerEndStartShape];
    CornerInlineEndShape "corner-inline-end-shape" => [CornerStartEndShape, CornerEndEndShape];
    TextEmphasis "text-emphasis" => [TextEmphasisStyle, TextEmphasisColor];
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
        CornerShape => [
            CornerTopLeftShape,
            CornerTopRightShape,
            CornerBottomRightShape,
            CornerBottomLeftShape,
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
        ColumnRule => [ColumnRuleWidth, ColumnRuleStyle, ColumnRuleColor],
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
        OverscrollBehavior => (OverscrollBehaviorX, OverscrollBehaviorY),
        CornerTopShape => (CornerTopLeftShape, CornerTopRightShape),
        CornerRightShape => (CornerTopRightShape, CornerBottomRightShape),
        CornerBottomShape => (CornerBottomRightShape, CornerBottomLeftShape),
        CornerLeftShape => (CornerBottomLeftShape, CornerTopLeftShape),
        CornerBlockStartShape => (CornerStartStartShape, CornerStartEndShape),
        CornerBlockEndShape => (CornerEndStartShape, CornerEndEndShape),
        CornerInlineStartShape => (CornerStartStartShape, CornerEndStartShape),
        CornerInlineEndShape => (CornerStartEndShape, CornerEndEndShape),
        _ => (BorderInlineStartColor, BorderInlineEndColor),
    }
}

fn expand_tokens(
    shorthand: ShorthandId,
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    match shorthand {
        Margin | Padding | Inset | BorderWidth | BorderStyle | BorderColor | CornerShape => {
            box_sides(tokens, box_sides_props(shorthand), out)
        }
        BorderTop | BorderRight | BorderBottom | BorderLeft | Outline | ColumnRule
        | BorderBlockStart | BorderBlockEnd | BorderInlineStart | BorderInlineEnd => {
            expand_border_side(tokens, border_side_props(shorthand), limits, out)
        }
        PlaceContent | PlaceItems | PlaceSelf => {
            let (align, justify) = match shorthand {
                PlaceContent => (AlignContent, JustifyContent),
                PlaceItems => (AlignItems, JustifyItems),
                _ => (AlignSelf, JustifySelf),
            };
            expand_place_align(tokens, align, justify, limits, out)
        }
        MarginBlock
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
        | CornerInlineEndShape => {
            let (start, end) = place_props(shorthand);
            expand_place(tokens, start, end, out)
        }
        BorderBlock => expand_border_sides(tokens, &BLOCK_BORDER_SIDES, limits, out),
        BorderInline => expand_border_sides(tokens, &INLINE_BORDER_SIDES, limits, out),
        GridColumn => expand_grid_line(tokens, [GridColumnStart, GridColumnEnd], out),
        GridRow => expand_grid_line(tokens, [GridRowStart, GridRowEnd], out),
        BorderRadius => expand_radius(tokens, out),
        Border => expand_border_all(tokens, limits, out),
        Background => expand_background(tokens, limits, out),
        Font => expand_font(tokens, limits, out),
        Flex => expand_flex(tokens, limits, out),
        FlexFlow => expand_flex_flow(tokens, limits, out),
        BackgroundPosition => expand_pos_shorthand(
            tokens,
            BackgroundPositionX,
            BackgroundPositionY,
            true,
            limits,
            out,
        ),
        MaskPosition => {
            expand_pos_shorthand(tokens, MaskPositionX, MaskPositionY, false, limits, out)
        }
        BlockStep => expand_block_step(tokens, limits, out),
        FontSynthesis => expand_font_synthesis(tokens, out),
        FontVariant => expand_font_variant(tokens, limits, out),
        Mask => expand_mask(tokens, limits, out),
        BorderImage => expand_border_image(tokens, limits, out),
        ContainIntrinsicSize => expand_contain_intrinsic_size(tokens, limits, out),
        PositionTry => expand_position_try(tokens, limits, out),
        Transition => expand_transition(tokens, limits, out),
        Animation => expand_animation(tokens, limits, out),
        Columns => expand_columns(tokens, limits, out),
        BorderTopRadius => {
            expand_two_corner_radius(tokens, BorderTopLeftRadius, BorderTopRightRadius, out)
        }
        BorderRightRadius => {
            expand_two_corner_radius(tokens, BorderTopRightRadius, BorderBottomRightRadius, out)
        }
        BorderBottomRadius => {
            expand_two_corner_radius(tokens, BorderBottomLeftRadius, BorderBottomRightRadius, out)
        }
        BorderLeftRadius => {
            expand_two_corner_radius(tokens, BorderTopLeftRadius, BorderBottomLeftRadius, out)
        }
        BorderBlockStartRadius => {
            expand_two_corner_radius(tokens, BorderStartStartRadius, BorderStartEndRadius, out)
        }
        BorderBlockEndRadius => {
            expand_two_corner_radius(tokens, BorderEndStartRadius, BorderEndEndRadius, out)
        }
        BorderInlineStartRadius => {
            expand_two_corner_radius(tokens, BorderStartStartRadius, BorderEndStartRadius, out)
        }
        BorderInlineEndRadius => {
            expand_two_corner_radius(tokens, BorderStartEndRadius, BorderEndEndRadius, out)
        }
        TextBox => expand_text_box(tokens, limits, out),
        TextEmphasis => expand_text_emphasis(tokens, limits, out),
        Gap | GridGap => expand_gap(tokens, out),
        Overflow => expand_overflow(tokens, out),
        TextDecoration => expand_text_decoration(tokens, limits, out),
        TextWrap => expand_text_wrap(tokens, out),
        WhiteSpace => expand_white_space(tokens, out),
        ListStyle => expand_list_style(tokens, limits, out),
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
    push_decl(out, props[0], values[0]);
    push_decl(out, props[1], values[1]);
    push_decl(out, props[2], values[2]);
    push_decl(out, props[3], values[3]);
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

#[cold]
#[inline(never)]
fn expand_border_all(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (width, style, color) = classify_border(
        tokens,
        [BorderTopWidth, BorderTopStyle, BorderTopColor],
        limits,
    )?;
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
        push_decl(out, w, width);
        push_decl(out, s, style);
        push_decl(out, c, color);
    }
    Some(())
}

#[cold]
#[inline(never)]
fn expand_border_sides(
    tokens: &[&str],
    sides: &[PropertyId],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (width, style, color) = classify_border(tokens, [sides[0], sides[1], sides[2]], limits)?;
    let values = [
        width.unwrap_or("initial"),
        style.unwrap_or("initial"),
        color.unwrap_or("initial"),
    ];
    for chunk in sides.chunks_exact(3) {
        push_decl(out, chunk[0], values[0]);
        push_decl(out, chunk[1], values[1]);
        push_decl(out, chunk[2], values[2]);
    }
    Some(())
}

#[cold]
#[inline(never)]
fn expand_border_side(
    tokens: &[&str],
    props: [PropertyId; 3],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let outline = props[0] == OutlineWidth;
    let (width, style, color) = if outline {
        let (color, style, width) =
            classify_border(tokens, [OutlineColor, OutlineStyle, OutlineWidth], limits)?;
        (width, style, color)
    } else {
        classify_border(tokens, props, limits)?
    };
    let values = [
        width.unwrap_or("initial"),
        style.unwrap_or("initial"),
        color.unwrap_or("initial"),
    ];
    out.extend(props.into_iter().zip(values).map(|(p, v)| decl(p, v)));
    Some(())
}

#[cold]
#[inline(never)]
fn parse_bg_layer<'a>(
    layer: &'a str,
    allow_color: bool,
    limits: &StyleLimits,
) -> Option<(Option<&'a str>, &'a str)> {
    let ltoks = crate::computed::shapes::split_tokens(
        layer,
        crate::computed::shapes::Sep::Whitespace,
        limits,
        false,
    )?;
    if ltoks.is_empty() {
        return None;
    }
    let (mut color, mut image, mut prev_pos) = (None, None, false);
    for (i, &tok) in ltoks.iter().enumerate() {
        if tok == "/" {
            if !prev_pos || i + 1 >= ltoks.len() {
                return None;
            }
            prev_pos = false;
            continue;
        }
        let is_col = longhand_accepts(BackgroundColor, tok, limits);
        if is_col {
            if !allow_color || color.replace(tok).is_some() {
                return None;
            }
            prev_pos = false;
        } else if longhand_accepts(BackgroundImage, tok, limits) {
            if image.replace(tok).is_some() {
                return None;
            }
            prev_pos = false;
        } else {
            prev_pos = tok.ends_with("px")
                || tok.ends_with('%')
                || tok.ends_with("em")
                || tok == "0"
                || keyword_in(tok, &["left", "right", "top", "bottom", "center"]);
        }
    }
    Some((color, image.unwrap_or("none")))
}

fn is_pos_x_kw(t: &str) -> bool {
    t.eq_ignore_ascii_case("left") || t.eq_ignore_ascii_case("right")
}

fn is_pos_y_kw(t: &str) -> bool {
    t.eq_ignore_ascii_case("top") || t.eq_ignore_ascii_case("bottom")
}

fn is_pos_token(t: &str, limits: &StyleLimits) -> bool {
    is_pos_x_kw(t)
        || is_pos_y_kw(t)
        || t.eq_ignore_ascii_case("center")
        || longhand_accepts(BackgroundPositionX, t, limits)
}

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
            if (is_pos_y_kw(a) && (is_pos_x_kw(b) || b.eq_ignore_ascii_case("center")))
                || (a.eq_ignore_ascii_case("center") && is_pos_x_kw(b))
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
        3 if allow_three => {
            let (a, b, c) = (toks[0], toks[1], toks[2]);
            if is_pos_x_kw(a) && is_pos_y_kw(c) && !is_pos_x_kw(b) && !is_pos_y_kw(b) {
                Some((format!("{a} {b}"), c.to_owned()))
            } else if is_pos_y_kw(a) && is_pos_x_kw(c) && !is_pos_x_kw(b) && !is_pos_y_kw(b) {
                Some((c.to_owned(), format!("{a} {b}")))
            } else if is_pos_x_kw(a) && is_pos_y_kw(b) && !is_pos_x_kw(c) && !is_pos_y_kw(c) {
                Some((a.to_owned(), format!("{b} {c}")))
            } else if is_pos_y_kw(a) && is_pos_x_kw(b) && !is_pos_x_kw(c) && !is_pos_y_kw(c) {
                Some((format!("{b} {c}"), a.to_owned()))
            } else if a.eq_ignore_ascii_case("center")
                && is_pos_x_kw(b)
                && !is_pos_x_kw(c)
                && !is_pos_y_kw(c)
            {
                Some((format!("{b} {c}"), "center".to_owned()))
            } else if a.eq_ignore_ascii_case("center")
                && is_pos_y_kw(b)
                && !is_pos_x_kw(c)
                && !is_pos_y_kw(c)
            {
                Some(("center".to_owned(), format!("{b} {c}")))
            } else if is_pos_x_kw(a)
                && !is_pos_x_kw(b)
                && !is_pos_y_kw(b)
                && c.eq_ignore_ascii_case("center")
            {
                Some((format!("{a} {b}"), "center".to_owned()))
            } else if is_pos_y_kw(a)
                && !is_pos_x_kw(b)
                && !is_pos_y_kw(b)
                && c.eq_ignore_ascii_case("center")
            {
                Some(("center".to_owned(), format!("{a} {b}")))
            } else {
                None
            }
        }
        4 => {
            let (a, b, c, d) = (toks[0], toks[1], toks[2], toks[3]);
            if is_pos_x_kw(a) && is_pos_y_kw(c) {
                Some((format!("{a} {b}"), format!("{c} {d}")))
            } else if is_pos_y_kw(a) && is_pos_x_kw(c) {
                Some((format!("{c} {d}"), format!("{a} {b}")))
            } else {
                None
            }
        }
        _ => None,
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
    let layers = crate::computed::shapes::split_tokens(
        &joined,
        crate::computed::shapes::Sep::Comma,
        limits,
        false,
    )?;
    if layers.is_empty() {
        return None;
    }
    let (mut xs, mut ys) = (
        Vec::with_capacity(layers.len()),
        Vec::with_capacity(layers.len()),
    );
    for layer in layers {
        let toks = crate::computed::shapes::split_tokens(
            layer,
            crate::computed::shapes::Sep::Whitespace,
            limits,
            false,
        )?;
        let (x, y) = split_pos_layer(&toks, allow_three, limits)?;
        if !longhand_accepts(prop_x, &x, limits) || !longhand_accepts(prop_y, &y, limits) {
            return None;
        }
        xs.push(x);
        ys.push(y);
    }
    push_decls(out, &[(prop_x, &xs.join(", ")), (prop_y, &ys.join(", "))]);
    Some(())
}

#[inline(never)]
fn expand_contain_intrinsic_size(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let mut items: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i].eq_ignore_ascii_case("auto") {
            let next = *tokens.get(i + 1)?;
            items.push(format!("auto {next}"));
            i += 2;
        } else {
            items.push(tokens[i].to_owned());
            i += 1;
        }
    }
    if !(1..=2).contains(&items.len()) {
        return None;
    }
    let w = &items[0];
    let h = items.get(1).unwrap_or(w);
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
fn expand_position_try(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.is_empty() {
        return None;
    }
    let (order, rest) = if keyword_in(
        tokens[0],
        &[
            "normal",
            "most-width",
            "most-height",
            "most-block-size",
            "most-inline-size",
        ],
    ) {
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

struct TransLayer<'a> {
    prop: &'a str,
    dur: &'a str,
    timing: &'a str,
    delay: &'a str,
    behavior: &'a str,
}

fn parse_transition_layer<'a>(layer: &'a str, limits: &StyleLimits) -> Option<TransLayer<'a>> {
    let toks = crate::computed::shapes::split_tokens(
        layer,
        crate::computed::shapes::Sep::Whitespace,
        limits,
        false,
    )?;
    if toks.is_empty() || toks.len() > 5 {
        return None;
    }
    let (mut prop, mut dur, mut timing, mut delay, mut behavior) = (None, None, None, None, None);
    for tok in toks {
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
    Some(TransLayer {
        prop: prop.unwrap_or("all"),
        dur: dur.unwrap_or("0s"),
        timing: timing.unwrap_or("ease"),
        delay: delay.unwrap_or("0s"),
        behavior: behavior.unwrap_or("normal"),
    })
}

#[inline(never)]
fn expand_transition(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let joined = tokens.join(" ");
    let raw_layers = crate::computed::shapes::split_tokens(
        &joined,
        crate::computed::shapes::Sep::Comma,
        limits,
        false,
    )?;
    if raw_layers.is_empty() {
        return None;
    }
    let mut layers = Vec::with_capacity(raw_layers.len());
    for raw in raw_layers {
        layers.push(parse_transition_layer(raw, limits)?);
    }
    let join = |f: for<'a> fn(&TransLayer<'a>) -> &'a str| -> String {
        layers.iter().map(f).collect::<Vec<_>>().join(", ")
    };
    push_decls(
        out,
        &[
            (TransitionProperty, &join(|l| l.prop)),
            (TransitionDuration, &join(|l| l.dur)),
            (TransitionTimingFunction, &join(|l| l.timing)),
            (TransitionDelay, &join(|l| l.delay)),
            (TransitionBehavior, &join(|l| l.behavior)),
        ],
    );
    Some(())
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
        && !tokens[*i].eq_ignore_ascii_case("none")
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
    let slash = tokens.iter().position(|&t| t == "/");
    let (h, v) = match slash {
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
    match v {
        None => push_decls(out, &[(first, h1), (second, h2)]),
        Some(vt) => {
            if !(1..=2).contains(&vt.len()) {
                return None;
            }
            let (v1, v2) = (vt[0], *vt.get(1).unwrap_or(&vt[0]));
            let c1 = format!("{h1} {v1}");
            let c2 = format!("{h2} {v2}");
            push_decls(out, &[(first, &c1), (second, &c2)]);
        }
    }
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
    let (head, height, wrap_tail) = if let Some(slash) = tokens.iter().position(|&t| t == "/") {
        let after = &tokens[slash + 1..];
        if slash == 0 || after.is_empty() || after.len() > 2 {
            return None;
        }
        let h = after[0];
        if !longhand_accepts(ColumnHeight, h, limits) {
            return None;
        }
        (&tokens[..slash], h, after.get(1).copied())
    } else {
        (tokens, "auto", None)
    };
    let (mut width, mut count, mut wrap, mut autos) = (None, None, None, 0u8);
    if let Some(w) = wrap_tail {
        if !(w.eq_ignore_ascii_case("wrap") || w.eq_ignore_ascii_case("nowrap")) {
            return None;
        }
        wrap = Some(w);
    }
    for &tok in head {
        if tok.eq_ignore_ascii_case("auto") {
            autos += 1;
        } else if wrap.is_none()
            && (tok.eq_ignore_ascii_case("wrap") || tok.eq_ignore_ascii_case("nowrap"))
        {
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

struct AnimLayer<'a> {
    name: &'a str,
    dur: &'a str,
    timing: &'a str,
    delay: &'a str,
    iter: &'a str,
    dir: &'a str,
    fill: &'a str,
    state: &'a str,
}

fn parse_animation_layer<'a>(layer: &'a str, limits: &StyleLimits) -> Option<AnimLayer<'a>> {
    let toks = crate::computed::shapes::split_tokens(
        layer,
        crate::computed::shapes::Sep::Whitespace,
        limits,
        false,
    )?;
    if toks.is_empty() || toks.len() > 8 {
        return None;
    }
    let (mut name, mut dur, mut timing, mut delay) = (None, None, None, None);
    let (mut iter, mut dir, mut fill, mut state) = (None, None, None, None);
    for tok in toks {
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
    Some(AnimLayer {
        name: name.unwrap_or("none"),
        dur: dur.unwrap_or("0s"),
        timing: timing.unwrap_or("ease"),
        delay: delay.unwrap_or("0s"),
        iter: iter.unwrap_or("1"),
        dir: dir.unwrap_or("normal"),
        fill: fill.unwrap_or("none"),
        state: state.unwrap_or("running"),
    })
}

#[inline(never)]
fn expand_animation(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let joined = tokens.join(" ");
    let raw_layers = crate::computed::shapes::split_tokens(
        &joined,
        crate::computed::shapes::Sep::Comma,
        limits,
        false,
    )?;
    if raw_layers.is_empty() {
        return None;
    }
    let mut layers = Vec::with_capacity(raw_layers.len());
    for raw in raw_layers {
        layers.push(parse_animation_layer(raw, limits)?);
    }
    let join = |f: for<'a> fn(&AnimLayer<'a>) -> &'a str| -> String {
        layers.iter().map(f).collect::<Vec<_>>().join(", ")
    };
    push_decls(
        out,
        &[
            (AnimationName, &join(|l| l.name)),
            (AnimationDuration, &join(|l| l.dur)),
            (AnimationTimingFunction, &join(|l| l.timing)),
            (AnimationDelay, &join(|l| l.delay)),
            (AnimationIterationCount, &join(|l| l.iter)),
            (AnimationDirection, &join(|l| l.dir)),
            (AnimationFillMode, &join(|l| l.fill)),
            (AnimationPlayState, &join(|l| l.state)),
        ],
    );
    Some(())
}

#[inline(never)]
fn expand_text_box(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("normal") {
        push_decls(out, &[(TextBoxTrim, "none"), (TextBoxEdge, "auto")]);
        return Some(());
    }
    if tokens.is_empty() || tokens.len() > 3 {
        return None;
    }
    let is_trim = |t: &str| keyword_in(t, &["none", "trim-start", "trim-end", "trim-both"]);
    let (trim, edge_toks) = if is_trim(tokens[0]) {
        (tokens[0], &tokens[1..])
    } else if is_trim(tokens[tokens.len() - 1]) {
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
    let (mut color, mut style) = (None, Vec::new());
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

#[inline(never)]
fn expand_border_image(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.is_empty() {
        return None;
    }
    let (mut source, mut repeat, mut slice, mut width, mut outset) =
        (None, Vec::new(), Vec::new(), Vec::new(), Vec::new());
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
            && (tok.eq_ignore_ascii_case("none")
                || longhand_accepts(BorderImageSource, tok, limits))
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
        "100%".to_owned()
    } else {
        slice.join(" ")
    };
    let width_s = if width.is_empty() {
        "1".to_owned()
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
    if !longhand_accepts(BorderImageSlice, &slice_s, limits)
        || !longhand_accepts(BorderImageWidth, &width_s, limits)
        || !longhand_accepts(BorderImageOutset, &outset_s, limits)
        || !longhand_accepts(BorderImageRepeat, &repeat_s, limits)
    {
        return None;
    }
    push_decls(
        out,
        &[
            (BorderImageOutset, &outset_s),
            (BorderImageRepeat, &repeat_s),
            (BorderImageSlice, &slice_s),
            (BorderImageSource, source_s),
            (BorderImageWidth, &width_s),
        ],
    );
    Some(())
}

#[inline(never)]
fn expand_block_step(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let (mut size, mut insert, mut align, mut round) = (None, None, None, None);
    for &tok in tokens {
        if size.is_none() && longhand_accepts(BlockStepSize, tok, limits) {
            size = Some(tok);
        } else if insert.is_none() && longhand_accepts(BlockStepInsert, tok, limits) {
            insert = Some(tok);
        } else if align.is_none() && longhand_accepts(BlockStepAlign, tok, limits) {
            align = Some(tok);
        } else if round.is_none() && longhand_accepts(BlockStepRound, tok, limits) {
            round = Some(tok);
        } else {
            return None;
        }
    }
    push_decls(
        out,
        &[
            (BlockStepSize, size.unwrap_or("none")),
            (BlockStepInsert, insert.unwrap_or("margin-box")),
            (BlockStepAlign, align.unwrap_or("auto")),
            (BlockStepRound, round.unwrap_or("up")),
        ],
    );
    Some(())
}

#[inline(never)]
fn expand_font_synthesis(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("none") {
        push_decls(
            out,
            &[
                (FontSynthesisWeight, "none"),
                (FontSynthesisStyle, "none"),
                (FontSynthesisSmallCaps, "none"),
                (FontSynthesisPosition, "none"),
            ],
        );
        return Some(());
    }
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let (mut weight, mut style, mut caps, mut pos) = (None, None, None, None);
    for &tok in tokens {
        if tok.eq_ignore_ascii_case("weight") && weight.is_none() {
            weight = Some("auto");
        } else if tok.eq_ignore_ascii_case("style") && style.is_none() {
            style = Some("auto");
        } else if tok.eq_ignore_ascii_case("oblique-only") && style.is_none() {
            style = Some("oblique-only");
        } else if tok.eq_ignore_ascii_case("small-caps") && caps.is_none() {
            caps = Some("auto");
        } else if tok.eq_ignore_ascii_case("position") && pos.is_none() {
            pos = Some("auto");
        } else {
            return None;
        }
    }
    push_decls(
        out,
        &[
            (FontSynthesisWeight, weight.unwrap_or("none")),
            (FontSynthesisStyle, style.unwrap_or("none")),
            (FontSynthesisSmallCaps, caps.unwrap_or("none")),
            (FontSynthesisPosition, pos.unwrap_or("none")),
        ],
    );
    Some(())
}

#[inline(never)]
fn expand_font_variant(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("normal") {
        for p in longhands_for(FontVariant) {
            push_decl(out, *p, "normal");
        }
        return Some(());
    }
    if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("none") {
        push_decls(
            out,
            &[
                (FontVariantAlternates, "normal"),
                (FontVariantCaps, "normal"),
                (FontVariantEastAsian, "normal"),
                (FontVariantLigatures, "none"),
                (FontVariantNumeric, "normal"),
                (FontVariantPosition, "normal"),
                (FontVariantEmoji, "normal"),
            ],
        );
        return Some(());
    }
    if tokens.is_empty() {
        return None;
    }
    let mut alt: Vec<&str> = Vec::new();
    let mut caps: Option<&str> = None;
    let mut ea: Vec<&str> = Vec::new();
    let mut lig: Vec<&str> = Vec::new();
    let mut num: Vec<&str> = Vec::new();
    let mut pos: Option<&str> = None;
    let mut emoji: Option<&str> = None;
    for &tok in tokens {
        if tok.eq_ignore_ascii_case("normal") || tok.eq_ignore_ascii_case("none") {
            return None;
        }
        if caps.is_none() && longhand_accepts(FontVariantCaps, tok, limits) {
            caps = Some(tok);
        } else if pos.is_none() && longhand_accepts(FontVariantPosition, tok, limits) {
            pos = Some(tok);
        } else if emoji.is_none() && longhand_accepts(FontVariantEmoji, tok, limits) {
            emoji = Some(tok);
        } else if longhand_accepts(FontVariantLigatures, tok, limits) {
            lig.push(tok);
        } else if longhand_accepts(FontVariantNumeric, tok, limits) {
            num.push(tok);
        } else if longhand_accepts(FontVariantEastAsian, tok, limits) {
            ea.push(tok);
        } else if longhand_accepts(FontVariantAlternates, tok, limits) {
            alt.push(tok);
        } else {
            return None;
        }
    }
    let alt_s = if alt.is_empty() {
        "normal".to_owned()
    } else {
        alt.join(" ")
    };
    let ea_s = if ea.is_empty() {
        "normal".to_owned()
    } else {
        ea.join(" ")
    };
    let lig_s = if lig.is_empty() {
        "normal".to_owned()
    } else {
        lig.join(" ")
    };
    let num_s = if num.is_empty() {
        "normal".to_owned()
    } else {
        num.join(" ")
    };
    if !longhand_accepts(FontVariantAlternates, &alt_s, limits)
        || !longhand_accepts(FontVariantEastAsian, &ea_s, limits)
        || !longhand_accepts(FontVariantLigatures, &lig_s, limits)
        || !longhand_accepts(FontVariantNumeric, &num_s, limits)
    {
        return None;
    }
    push_decls(
        out,
        &[
            (FontVariantAlternates, &alt_s),
            (FontVariantCaps, caps.unwrap_or("normal")),
            (FontVariantEastAsian, &ea_s),
            (FontVariantLigatures, &lig_s),
            (FontVariantNumeric, &num_s),
            (FontVariantPosition, pos.unwrap_or("normal")),
            (FontVariantEmoji, emoji.unwrap_or("normal")),
        ],
    );
    Some(())
}

struct MaskLayer {
    mode: String,
    repeat: String,
    clip: String,
    origin: String,
    composite: String,
    pos_x: String,
    pos_y: String,
    size: String,
    image: String,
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
        ],
    )
}

fn parse_mask_layer(layer: &str, limits: &StyleLimits) -> Option<MaskLayer> {
    let toks = crate::computed::shapes::split_tokens(
        layer,
        crate::computed::shapes::Sep::Whitespace,
        limits,
        false,
    )?;
    if toks.is_empty() {
        return None;
    }
    let mut mode: Option<&str> = None;
    let mut repeat: Vec<&str> = Vec::new();
    let mut boxes: Vec<&str> = Vec::new();
    let mut no_clip = false;
    let mut composite: Option<&str> = None;
    let mut pos: Vec<&str> = Vec::new();
    let mut size: Vec<&str> = Vec::new();
    let mut image: Option<&str> = None;
    let mut i = 0;
    while i < toks.len() {
        let tok = toks[i];
        if tok == "/" {
            if pos.is_empty() || !size.is_empty() || i + 1 >= toks.len() {
                return None;
            }
            i += 1;
            let s1 = toks[i];
            if !longhand_accepts(MaskSize, s1, limits) {
                return None;
            }
            size.push(s1);
            if i + 1 < toks.len()
                && !s1.eq_ignore_ascii_case("cover")
                && !s1.eq_ignore_ascii_case("contain")
            {
                let pair = format!("{s1} {}", toks[i + 1]);
                if longhand_accepts(MaskSize, &pair, limits) {
                    size.push(toks[i + 1]);
                    i += 1;
                }
            }
            i += 1;
            continue;
        }
        if mode.is_none() && keyword_in(tok, &["alpha", "luminance", "match-source"]) {
            mode = Some(tok);
        } else if composite.is_none()
            && keyword_in(tok, &["add", "subtract", "intersect", "exclude"])
        {
            composite = Some(tok);
        } else if repeat.is_empty()
            && keyword_in(
                tok,
                &[
                    "repeat-x",
                    "repeat-y",
                    "repeat",
                    "space",
                    "round",
                    "no-repeat",
                ],
            )
        {
            repeat.push(tok);
            if i + 1 < toks.len()
                && !tok.eq_ignore_ascii_case("repeat-x")
                && !tok.eq_ignore_ascii_case("repeat-y")
                && keyword_in(toks[i + 1], &["repeat", "space", "round", "no-repeat"])
            {
                repeat.push(toks[i + 1]);
                i += 1;
            }
        } else if is_mask_box(tok) {
            if boxes.len() >= 2 || (boxes.len() == 1 && no_clip) {
                return None;
            }
            boxes.push(tok);
        } else if tok.eq_ignore_ascii_case("no-clip") {
            if no_clip || boxes.len() >= 2 {
                return None;
            }
            no_clip = true;
        } else if image.is_none() && longhand_accepts(MaskImage, tok, limits) {
            image = Some(tok);
        } else if pos.is_empty() && is_pos_token(tok, limits) {
            pos.push(tok);
            while pos.len() < 4 && i + 1 < toks.len() && is_pos_token(toks[i + 1], limits) {
                if is_mask_box(toks[i + 1]) || toks[i + 1].eq_ignore_ascii_case("none") {
                    break;
                }
                i += 1;
                pos.push(toks[i]);
            }
        } else {
            return None;
        }
        i += 1;
    }
    let (pos_x, pos_y) = if pos.is_empty() {
        ("0%".to_owned(), "0%".to_owned())
    } else {
        split_pos_layer(&pos, true, limits)?
    };
    let (origin, clip) = match (boxes.as_slice(), no_clip) {
        ([], false) => ("border-box", "border-box"),
        ([], true) => ("border-box", "no-clip"),
        ([b], false) => (*b, *b),
        ([b], true) => (*b, "no-clip"),
        ([o, c], false) => (*o, *c),
        _ => return None,
    };
    Some(MaskLayer {
        mode: mode.unwrap_or("match-source").to_owned(),
        repeat: if repeat.is_empty() {
            "repeat".to_owned()
        } else {
            repeat.join(" ")
        },
        clip: clip.to_owned(),
        origin: origin.to_owned(),
        composite: composite.unwrap_or("add").to_owned(),
        pos_x,
        pos_y,
        size: if size.is_empty() {
            "auto".to_owned()
        } else {
            size.join(" ")
        },
        image: image.unwrap_or("none").to_owned(),
    })
}

#[inline(never)]
fn expand_mask(tokens: &[&str], limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let joined = tokens.join(" ");
    let raw_layers = crate::computed::shapes::split_tokens(
        &joined,
        crate::computed::shapes::Sep::Comma,
        limits,
        false,
    )?;
    if raw_layers.is_empty() {
        return None;
    }
    let mut layers = Vec::with_capacity(raw_layers.len());
    for raw in raw_layers {
        layers.push(parse_mask_layer(raw, limits)?);
    }
    let join = |f: fn(&MaskLayer) -> &str| -> String {
        layers.iter().map(f).collect::<Vec<_>>().join(", ")
    };
    push_decls(
        out,
        &[
            (MaskMode, &join(|l| &l.mode)),
            (MaskRepeat, &join(|l| &l.repeat)),
            (MaskClip, &join(|l| &l.clip)),
            (MaskOrigin, &join(|l| &l.origin)),
            (MaskComposite, &join(|l| &l.composite)),
            (MaskPositionX, &join(|l| &l.pos_x)),
            (MaskPositionY, &join(|l| &l.pos_y)),
            (MaskSize, &join(|l| &l.size)),
            (MaskImage, &join(|l| &l.image)),
        ],
    );
    Some(())
}

#[inline(never)]
fn expand_background(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let joined = tokens.join(" ");
    let layers = crate::computed::shapes::split_tokens(
        &joined,
        crate::computed::shapes::Sep::Comma,
        limits,
        false,
    )?;
    if layers.is_empty() {
        return None;
    }
    let mut final_color = None;
    let mut images = Vec::with_capacity(layers.len());
    for (idx, layer) in layers.iter().enumerate() {
        let is_last = idx + 1 == layers.len();
        let (color, image) = parse_bg_layer(layer, is_last, limits)?;
        if is_last {
            final_color = color;
        }
        images.push(image);
    }
    let image_val = images.join(", ");
    push_decls(
        out,
        &[
            (BackgroundColor, final_color.unwrap_or("initial")),
            (BackgroundImage, &image_val),
        ],
    );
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

#[inline(never)]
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
    push_decl(out, ContainerName, names);
    push_decl(out, ContainerType, kind);
    Some(())
}

fn grid_line_text(line: &GridLine) -> String {
    match line {
        GridLine::Auto => "auto".into(),
        GridLine::Number(n) => n.to_string(),
        GridLine::Span(n) => format!("span {n}"),
        GridLine::Named(n, None) => n.clone(),
        GridLine::Named(n, Some(i)) => format!("{i} {n}"),
        GridLine::SpanNamed(n, name) => format!("span {n} {name}"),
    }
}
fn auto_line(line: &GridLine) -> GridLine {
    if let GridLine::Named(name, None) = line {
        GridLine::Named(name.clone(), None)
    } else {
        GridLine::Auto
    }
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
    let start = grid::parse_grid_line(parts.first()?)?;
    let end = match parts.get(1) {
        Some(p) => grid::parse_grid_line(p)?,
        None => auto_line(&start),
    };
    push_decls(
        out,
        &[
            (props[0], &grid_line_text(&start)),
            (props[1], &grid_line_text(&end)),
        ],
    );
    Some(())
}
#[cold]
#[inline(never)]
fn expand_grid_area(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let parts = split_slash_parts(tokens)?;
    if parts.len() > 4 {
        return None;
    }
    let rs = grid::parse_grid_line(parts.first()?)?;
    let (cs, re, ce) = match parts.get(1) {
        Some(p2) => {
            let cs = grid::parse_grid_line(p2)?;
            match parts.get(2) {
                Some(p3) => {
                    let re = grid::parse_grid_line(p3)?;
                    let ce = match parts.get(3) {
                        Some(p4) => grid::parse_grid_line(p4)?,
                        None => auto_line(&cs),
                    };
                    (cs, re, ce)
                }
                None => {
                    let re = auto_line(&rs);
                    let ce = auto_line(&cs);
                    (cs, re, ce)
                }
            }
        }
        None => {
            let line = auto_line(&rs);
            (line.clone(), line.clone(), line)
        }
    };
    let values = [
        grid_line_text(&rs),
        grid_line_text(&cs),
        grid_line_text(&re),
        grid_line_text(&ce),
    ];
    for (p, v) in [GridRowStart, GridColumnStart, GridRowEnd, GridColumnEnd]
        .into_iter()
        .zip(values)
    {
        push_decl(out, p, &v);
    }
    Some(())
}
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
    if let Some(k) = parse_css_wide(raw) {
        let t = css_wide_text(k);
        push_decls(
            out,
            &[
                (GridTemplateRows, t),
                (GridTemplateColumns, t),
                (GridTemplateAreas, t),
            ],
        );
        return Some(());
    }
    let tokens = split_components(raw, limits)?;
    let pieces = flatten_grid_pieces(&tokens, limits)?;
    let parts = parse_grid_template_pieces(&pieces, limits)?;
    grid_template_decls(parts.areas.as_deref(), &parts.rows, &parts.columns, out);
    Some(())
}
#[cold]
#[inline(never)]
fn expand_grid(raw_value: &str, limits: &StyleLimits, out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let raw = raw_value.trim_ascii();
    if raw.is_empty() {
        return None;
    }
    if let Some(k) = parse_css_wide(raw) {
        css_wide_decls(Grid, k, out);
        return Some(());
    }
    let tokens = split_components(raw, limits)?;
    if tokens.is_empty() {
        return None;
    }
    let pieces = flatten_grid_pieces(&tokens, limits)?;
    if let Some(parts) = parse_grid_template_pieces(&pieces, limits) {
        grid_template_decls(parts.areas.as_deref(), &parts.rows, &parts.columns, out);
        push_decls(
            out,
            &[
                (GridAutoFlow, "row"),
                (GridAutoRows, "initial"),
                (GridAutoColumns, "initial"),
            ],
        );
        return Some(());
    }
    expand_grid_auto_flow(&pieces, limits, out)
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

fn parse_auto_flow_tokens(tokens: &[&str], is_row: bool) -> Option<(String, usize)> {
    let (mut track, mut dense, mut used) = (false, false, 0);
    for _ in 0..2 {
        let Some(&t) = tokens.get(used) else {
            break;
        };
        if t.eq_ignore_ascii_case("auto-flow") {
            track = true;
            used += 1;
        } else if t.eq_ignore_ascii_case("dense") {
            dense = true;
            used += 1;
        } else {
            break;
        }
    }
    if !track {
        return None;
    }
    let flow = match (is_row, dense) {
        (true, false) => "row",
        (true, true) => "row dense",
        (false, false) => "column",
        (false, true) => "column dense",
    };
    Some((flow.into(), used))
}
fn implicit_tracks_text(tokens: &[&str], limits: &StyleLimits) -> Option<String> {
    if tokens.is_empty() || (tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("auto")) {
        return Some("initial".into());
    }
    if tokens.iter().any(|t| t.starts_with('[') || *t == "/") {
        return None;
    }
    let text = tokens.join(" ");
    match grid::parse_track_list(&text, &EvalContext::default(), limits)? {
        GridTrackList::Tracks(items)
            if items.iter().all(|i| matches!(i, TrackListItem::Track(_))) =>
        {
            Some(text)
        }
        _ => None,
    }
}
fn expand_grid_auto_flow(
    pieces: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let slash = pieces.iter().position(|p| *p == "/")?;
    let (left, right) = (pieces.get(..slash)?, pieces.get(slash + 1..)?);
    if left.is_empty() || right.is_empty() || right.contains(&"/") {
        return None;
    }
    if let Some(rows) = track_list_text(left, limits, true, false) {
        let (flow, used) = parse_auto_flow_tokens(right, false)?;
        let cols = implicit_tracks_text(right.get(used..)?, limits)?;
        grid_decls("none", &rows, "none", &flow, "initial", &cols, out);
        return Some(());
    }
    let (flow, used) = parse_auto_flow_tokens(left, true)?;
    let rows = implicit_tracks_text(left.get(used..)?, limits)?;
    let cols = track_list_text(right, limits, true, false)?;
    grid_decls("none", "none", &cols, &flow, &rows, "initial", out);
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

fn flatten_grid_pieces<'a>(tokens: &[&'a str], limits: &StyleLimits) -> Option<Vec<&'a str>> {
    let mut out = Vec::new();
    for &t in tokens {
        for p in split_quoted_pieces(t)? {
            if out.len() >= limits.max_tokens {
                return None;
            }
            out.push(p);
        }
    }
    Some(out)
}
fn is_line_piece(p: &str) -> bool {
    p.starts_with('[') && p.ends_with(']')
}
fn is_quoted_piece(p: &str) -> bool {
    p.starts_with('"') || p.starts_with('\'')
}
fn single_track(token: &str, limits: &StyleLimits) -> bool {
    matches!(grid::parse_track_list(token, &EvalContext::default(), limits), Some(GridTrackList::Tracks(v)) if v.len() == 1 && matches!(v[0], TrackListItem::Track(_)))
}
fn track_list_text(
    pieces: &[&str],
    limits: &StyleLimits,
    allow_none: bool,
    explicit: bool,
) -> Option<String> {
    if pieces.is_empty() {
        return None;
    }
    let text = pieces.join(" ");
    if !allow_none && text.eq_ignore_ascii_case("none") {
        return None;
    }
    let list = grid::parse_track_list(&text, &EvalContext::default(), limits)?;
    if explicit
        && matches!(&list, GridTrackList::Tracks(v) if v.iter().any(|i| matches!(i, TrackListItem::Repeat(..))))
    {
        return None;
    }
    Some(text)
}
struct GridTemplateParts {
    areas: Option<String>,
    rows: String,
    columns: String,
}
fn parse_grid_template_pieces(pieces: &[&str], limits: &StyleLimits) -> Option<GridTemplateParts> {
    if pieces.is_empty() {
        return None;
    }
    if pieces.len() == 1 && pieces[0].eq_ignore_ascii_case("none") {
        return Some(GridTemplateParts {
            areas: None,
            rows: "none".into(),
            columns: "none".into(),
        });
    }
    let start = usize::from(pieces.first().is_some_and(|p| is_line_piece(p)));
    if pieces.get(start).is_some_and(|p| is_quoted_piece(p)) {
        let (mut i, mut areas, mut sizes) = (start, Vec::new(), Vec::new());
        loop {
            let s = *pieces.get(i)?;
            if !is_quoted_piece(s) || areas.len() >= limits.max_tokens {
                return None;
            }
            areas.push(s);
            i += 1;
            let mut size = "auto";
            if let Some(p) = pieces
                .get(i)
                .copied()
                .filter(|p| *p != "/" && !is_line_piece(p) && !is_quoted_piece(p))
            {
                if !single_track(p, limits) {
                    return None;
                }
                size = p;
                i += 1;
            }
            sizes.push(size);
            let mut names = 0;
            while names < 2 && pieces.get(i).is_some_and(|p| is_line_piece(p)) {
                i += 1;
                names += 1;
            }
            if pieces.get(i).is_some_and(|p| is_quoted_piece(p)) {
                continue;
            }
            if names == 2 {
                return None;
            }
            break;
        }
        let area_text = areas.join(" ");
        grid::parse_grid_template_areas(&area_text)?;
        let columns = if pieces.get(i) == Some(&"/") {
            i += 1;
            let c = track_list_text(pieces.get(i..)?, limits, false, true)?;
            i = pieces.len();
            c
        } else {
            "none".into()
        };
        if i != pieces.len() {
            return None;
        }
        return Some(GridTemplateParts {
            areas: Some(area_text),
            rows: sizes.join(" "),
            columns,
        });
    }
    let slash = pieces.iter().position(|p| *p == "/")?;
    let (rows, cols) = (pieces.get(..slash)?, pieces.get(slash + 1..)?);
    if cols.contains(&"/") || (rows.len() >= 2 && is_line_piece(rows[0]) && is_line_piece(rows[1]))
    {
        return None;
    }
    Some(GridTemplateParts {
        areas: None,
        rows: track_list_text(rows, limits, true, false)?,
        columns: track_list_text(cols, limits, true, false)?,
    })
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
    let (mut style, mut weight, mut caps, mut width, mut normals, mut i) =
        (None, None, false, None, 0u8, 0);
    loop {
        let tok = *tokens.get(i)?;
        if tok.eq_ignore_ascii_case("normal") {
            normals = normals.saturating_add(1);
            i += 1;
            continue;
        }
        if style.is_none() && longhand_accepts(FontStyle, tok, limits) {
            let angle = tok
                .eq_ignore_ascii_case("oblique")
                .then(|| tokens.get(i + 1).copied())
                .flatten()
                .filter(|next| {
                    let joined = format!("{tok} {next}");
                    longhand_accepts(FontStyle, &joined, limits)
                });
            style = Some((tok, angle));
            i += if angle.is_some() { 2 } else { 1 };
            continue;
        }
        if weight.is_none() && longhand_accepts(FontWeight, tok, limits) {
            weight = Some(tok);
            i += 1;
            continue;
        }
        if !caps && tok.eq_ignore_ascii_case("small-caps") {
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
        Some((tok, Some(angle))) => format!("{tok} {angle}"),
        Some((tok, None)) => tok.to_owned(),
        None => "normal".to_owned(),
    };
    let caps_text = if caps { "small-caps" } else { "normal" };
    push_decls(
        out,
        &[
            (FontStyle, &style_text),
            (FontVariantAlternates, "normal"),
            (FontVariantCaps, caps_text),
            (FontVariantEastAsian, "normal"),
            (FontVariantLigatures, "normal"),
            (FontVariantNumeric, "normal"),
            (FontVariantPosition, "normal"),
            (FontWeight, weight.unwrap_or("normal")),
            (FontWidth, width.unwrap_or("normal")),
            (FontSize, size),
            (LineHeight, line_height),
            (FontFamily, &family_text),
            (FontOpticalSizing, "auto"),
            (FontVariationSettings, "normal"),
            (FontKerning, "auto"),
            (FontFeatureSettings, "normal"),
            (FontLanguageOverride, "normal"),
            (FontSizeAdjust, "none"),
            (FontVariantEmoji, "normal"),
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
        if only.eq_ignore_ascii_case("none") {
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
            continue;
        }
        if basis.is_none() && longhand_accepts(FlexBasis, tokens[i], limits) {
            basis = Some(tokens[i]);
            i += 1;
            continue;
        }
        break;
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
    let (mut wrap, mut balance) = (None, false);
    for &t in tokens {
        if t.eq_ignore_ascii_case("balance") {
            balance = true;
        } else {
            wrap = Some(t);
        }
    }
    match (wrap, balance) {
        (Some(k), true) if k.eq_ignore_ascii_case("wrap-reverse") => "wrap-reverse balance".into(),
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
            let mut found = None;
            for end in (i + 1..=tokens.len().min(i + 2)).rev() {
                let candidate = tokens.get(i..end)?.join(" ");
                if longhand_accepts(FlexWrap, &candidate, limits) {
                    found = Some((flex_wrap_text(tokens.get(i..end)?), end));
                    break;
                }
            }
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

#[inline(never)]
fn expand_gap(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let (row, column) = match tokens {
        [a] => (*a, *a),
        [a, b] => (*a, *b),
        _ => return None,
    };
    push_decls(out, &[(RowGap, row), (ColumnGap, column)]);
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
    push_decls(out, &[(OverflowX, x), (OverflowY, y)]);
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
    push_decls(out, &[(align, a), (justify, j)]);
    Some(())
}

fn normalize_alignment(value: String) -> String {
    if value.eq_ignore_ascii_case("first baseline") {
        return "baseline".into();
    }
    let mut w = value.split_ascii_whitespace();
    if let (Some(pos), Some("legacy"), None) = (w.next(), w.next(), w.next()) {
        if keyword_in(pos, &["left", "right", "center"]) {
            return format!("legacy {pos}");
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
    let (j, end) = match prefix_value(tokens, next, 3, justify, limits) {
        Some((j, end)) => (j, end),
        None => {
            let baseline = a.eq_ignore_ascii_case("baseline")
                || a.eq_ignore_ascii_case("first baseline")
                || a.eq_ignore_ascii_case("last baseline");
            let fallback = if align == AlignContent && baseline {
                "start".into()
            } else {
                a.clone()
            };
            (fallback, next)
        }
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
        if lines.is_none() && longhand_accepts(TextDecorationLine, tokens[i], limits) {
            let mut end = i + 1;
            let mut candidate = tokens[i].to_owned();
            while end < tokens.len() {
                let next = format!("{candidate} {}", tokens[end]);
                if longhand_accepts(TextDecorationLine, &next, limits) {
                    candidate = next;
                    end += 1;
                } else {
                    break;
                }
            }
            lines = Some(candidate);
            i = end;
            continue;
        }
        let tok = tokens[i];
        if style.is_none() && longhand_accepts(TextDecorationStyle, tok, limits) {
            style = Some(tok);
            i += 1;
            continue;
        }
        if color.is_none() && longhand_accepts(TextDecorationColor, tok, limits) {
            color = Some(tok);
            i += 1;
            continue;
        }
        if thickness.is_none() && longhand_accepts(TextDecorationThickness, tok, limits) {
            thickness = Some(tok);
            i += 1;
            continue;
        }
        return None;
    }
    push_decls(
        out,
        &[
            (TextDecorationLine, lines.as_deref().unwrap_or("initial")),
            (TextDecorationStyle, style.unwrap_or("initial")),
            (TextDecorationColor, color.unwrap_or("initial")),
            (TextDecorationThickness, thickness.unwrap_or("initial")),
        ],
    );
    Some(())
}

#[inline(never)]
fn expand_text_wrap(tokens: &[&str], out: &mut Vec<ExpandedDecl>) -> Option<()> {
    let mut mode = None;
    let mut style = None;
    for &tok in tokens {
        if mode.is_none() && keyword_in(tok, &["wrap", "nowrap"]) {
            mode = Some(tok);
        } else if style.is_none() && keyword_in(tok, &["auto", "stable", "balance", "pretty"]) {
            style = Some(tok);
        } else {
            return None;
        }
    }
    (mode.is_some() || style.is_some()).then_some(())?;
    push_decl(out, TextWrapMode, mode.unwrap_or("initial"));
    push_decl(out, TextWrapStyle, style.unwrap_or("initial"));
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

#[inline(never)]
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
        push_decl(out, TextWrapMode, mode);
        push_decl(out, WhiteSpaceCollapse, collapse);
        return Some(());
    }
    let (collapse, mode) = match tokens {
        [only] if is_collapse_keyword(only) => (*only, "wrap"),
        [only] if keyword_in(only, &["wrap", "nowrap"]) => ("collapse", *only),
        [a, b] if is_collapse_keyword(a) && keyword_in(b, &["wrap", "nowrap"]) => (*a, *b),
        [a, b] if keyword_in(a, &["wrap", "nowrap"]) && is_collapse_keyword(b) => (*b, *a),
        _ => return None,
    };
    push_decl(out, TextWrapMode, mode);
    push_decl(out, WhiteSpaceCollapse, collapse);
    Some(())
}

#[cold]
#[inline(never)]
fn expand_list_style(
    tokens: &[&str],
    limits: &StyleLimits,
    out: &mut Vec<ExpandedDecl>,
) -> Option<()> {
    let (mut nones, mut ty, mut pos, mut image, mut parsed) = (0u8, None, None, None, 0);
    for &tok in tokens {
        if tok.eq_ignore_ascii_case("none") {
            nones += 1;
            if nones > 2 {
                return None;
            }
            parsed += 1;
            continue;
        }
        if image.is_none() && longhand_accepts(ListStyleImage, tok, limits) {
            image = Some(tok);
        } else if pos.is_none() && longhand_accepts(ListStylePosition, tok, limits) {
            pos = Some(tok);
        } else if ty.is_none() && longhand_accepts(ListStyleType, tok, limits) {
            ty = Some(tok);
        } else {
            return None;
        }
        parsed += 1;
    }
    if parsed == 0 {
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
            FontStyle,
            FontVariantAlternates,
            FontVariantCaps,
            FontVariantEastAsian,
            FontVariantLigatures,
            FontVariantNumeric,
            FontVariantPosition,
            FontWeight,
            FontWidth,
            FontSize,
            LineHeight,
            FontFamily,
            FontOpticalSizing,
            FontVariationSettings,
            FontKerning,
            FontFeatureSettings,
            FontLanguageOverride,
            FontSizeAdjust,
            FontVariantEmoji,
        ];
        assert_eq!(props(Font, "italic bold 12px/1.5 Arial"), font_props);
        let font_values = [
            "italic", "normal", "normal", "normal", "normal", "normal", "normal", "bold", "normal",
            "12px", "1.5", "Arial", "auto", "normal", "auto", "normal", "normal", "none", "normal",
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
                "initial",
                "initial"
            ]
        );
        assert_eq!(
            values(Grid, "auto-flow dense 20px / 1fr 1fr"),
            ["none", "none", "1fr 1fr", "row dense", "20px", "initial"]
        );
        assert_eq!(
            values(Grid, "1fr / auto-flow dense 20px"),
            ["none", "1fr", "none", "column dense", "initial", "20px"]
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
            expand_tokens(shorthand, &tokens, &limits, &mut slow).expect("slow expand");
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
        // Stylo shorthands.rs font: order of style/weight/small-caps/stretch/normal.
        assert_eq!(
            values(
                Font,
                "normal normal italic small-caps larger/calc(120% + 1.2em) monospace"
            ),
            [
                "italic",
                "normal",
                "small-caps",
                "normal",
                "normal",
                "normal",
                "normal",
                "normal",
                "normal",
                "larger",
                "calc(120% + 1.2em)",
                "monospace",
                "auto",
                "normal",
                "auto",
                "normal",
                "normal",
                "none",
                "normal",
            ]
        );
        assert_eq!(
            values(Font, "small-caps medium/normal FB Armada"),
            [
                "normal",
                "normal",
                "small-caps",
                "normal",
                "normal",
                "normal",
                "normal",
                "normal",
                "normal",
                "medium",
                "normal",
                "FB Armada",
                "auto",
                "normal",
                "auto",
                "normal",
                "normal",
                "none",
                "normal",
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
                "italic", "normal", "normal", "normal", "normal", "normal", "normal", "normal",
                "normal", "12px", "normal", "Arial", "auto", "normal", "auto", "normal", "normal",
                "none", "normal",
            ]
        );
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
                (GridTemplateAreas, "\"a\" \"b\"".to_owned()),
                (GridTemplateRows, "10px 20px".to_owned()),
                (GridTemplateColumns, "30px".to_owned()),
            ]
        );
        assert_eq!(
            template("\"a\" [a] \"b\" [a] / 0"),
            [
                (GridTemplateAreas, "\"a\" \"b\"".to_owned()),
                (GridTemplateRows, "auto auto".to_owned()),
                (GridTemplateColumns, "0".to_owned()),
            ]
        );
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
            ["none", "none", "100px", "row dense", "1fr", "initial"]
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
            values(ListStyle, "square linear-gradient(red,blue) inside"),
            ["square", "inside", "linear-gradient(red,blue)"]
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
            [
                "underline overline line-through blink",
                "initial",
                "red",
                "initial"
            ]
        );
        assert!(expanded(TextDecoration, "overline blue underline").is_empty());
        assert_eq!(
            values(TextDecoration, "from-font"),
            ["initial", "initial", "initial", "from-font"]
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
