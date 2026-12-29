// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interface, overflow, overscroll and scrollbar longhands.

use super::syntax::{
    comma_repeat, parse_part, rows, ComponentKind, ExtCtx, FlagOutput, FlagSpec, Input,
};
use super::{ExtRow, ExtValue, Sep, Syntax, AUTO, COLOR, NUMBER_ANY, PERCENT_ANY, URL};
use crate::computed::bg_filters::{parse_background_images, BgImage};
use crate::computed::shapes::{clip_tokens, function, split_tokens, Sep as ListSep};
use crate::computed::StylePool;

const CURSOR_KEYWORDS: &[&str] = &[
    "none",
    "default",
    "pointer",
    "context-menu",
    "help",
    "progress",
    "wait",
    "cell",
    "crosshair",
    "text",
    "vertical-text",
    "alias",
    "copy",
    "move",
    "no-drop",
    "not-allowed",
    "grab",
    "grabbing",
    "e-resize",
    "n-resize",
    "ne-resize",
    "nw-resize",
    "s-resize",
    "se-resize",
    "sw-resize",
    "w-resize",
    "ew-resize",
    "ns-resize",
    "nesw-resize",
    "nwse-resize",
    "col-resize",
    "row-resize",
    "all-scroll",
    "zoom-in",
    "zoom-out",
    "auto",
];

const CURSOR_ALIASES: &[(&str, &str)] = &[
    ("-webkit-grab", "grab"),
    ("-webkit-grabbing", "grabbing"),
    ("-webkit-zoom-in", "zoom-in"),
    ("-webkit-zoom-out", "zoom-out"),
];

const CURSOR_KIND: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(CURSOR_KEYWORDS),
    Syntax::Alias(CURSOR_ALIASES),
]);

static CURSOR_HOTSPOT: Syntax = Syntax::Seq(Sep::Space, &[NUMBER_ANY, NUMBER_ANY]);

/// True for an image-set() whose options are all URLs.
fn is_url_image_set(image: &BgImage) -> bool {
    let BgImage::ImageSet(items) = image else {
        return false;
    };
    items
        .iter()
        .all(|item| matches!(item.image, BgImage::Url(_)))
}

/// Stylo's CursorImage accepts only url() and image-set(), never gradients.
fn parse_cursor_image_set(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let component = input.peek()?;
    if component.kind() != ComponentKind::Function {
        return None;
    }
    let images =
        parse_background_images(component.text(), ctx.eval, ctx.dark_mode, ctx.limits, pool)?;
    let mut images = images.into_iter();
    let image = images.next()?;
    if images.next().is_some() || !is_url_image_set(&image) {
        return None;
    }
    input.next_component()?;
    Some(ExtValue::Image(Box::new(image)))
}
static CURSOR_IMAGE_SET: Syntax = Syntax::Custom(parse_cursor_image_set);
static CURSOR_IMAGE_SOURCE: Syntax = Syntax::OneOf(&[URL, CURSOR_IMAGE_SET]);
static CURSOR_IMAGE: Syntax = Syntax::Seq(
    Sep::Space,
    &[CURSOR_IMAGE_SOURCE, Syntax::Opt(&CURSOR_HOTSPOT)],
);
static CURSOR: Syntax = Syntax::OneOf(&[
    CURSOR_KIND,
    Syntax::Seq(
        Sep::Comma,
        &[comma_repeat(&CURSOR_IMAGE, usize::MAX), CURSOR_KIND],
    ),
]);

static AUTO_OR_COLOR: Syntax = Syntax::OneOf(&[AUTO, COLOR]);

const CLIP_MARGIN_BOX: Syntax = Syntax::Keywords(&["content-box", "padding-box", "border-box"]);

/// `<length>` with a unit and no math, which is all Chrome takes here.
fn clip_margin_length(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if inp.peek()?.kind() != ComponentKind::Dimension {
        return None;
    }
    parse_part(&super::LENGTH_ANY, inp, pool, ctx)
}

static CLIP_MARGIN_LENGTH: Syntax = Syntax::Custom(clip_margin_length);
static OVERFLOW_CLIP_MARGIN: Syntax = Syntax::Map(
    &Syntax::AnyOrder(&[CLIP_MARGIN_BOX, CLIP_MARGIN_LENGTH]),
    clip_margin,
);

static OVERSCROLL_BEHAVIOR: Syntax = Syntax::Keywords(&["auto", "contain", "chain", "none"]);

static SCROLLBAR_COLOR: Syntax = Syntax::OneOf(&[AUTO, Syntax::Seq(Sep::Space, &[COLOR, COLOR])]);

// Stylo ScrollbarGutter: both-edges requires stable (specified/ui.rs
// validate_mixed); the list form keeps a one-flag value as a list.
static SCROLLBAR_GUTTER_FLAGS: FlagSpec =
    FlagSpec::new(&["stable", "both-edges"], FlagOutput::List).required(0b01);
static SCROLLBAR_GUTTER: Syntax = Syntax::OneOf(&[AUTO, Syntax::FlagSet(&SCROLLBAR_GUTTER_FLAGS)]);

static APPEARANCE: Syntax = Syntax::Keywords(&[
    "none",
    "auto",
    "searchfield",
    "textarea",
    "checkbox",
    "radio",
    "menulist",
    "listbox",
    "meter",
    "progress-bar",
    "button",
    "textfield",
    "menulist-button",
    "base-select",
    "slider-vertical",
]);

static POINTER_EVENTS: Syntax = Syntax::Keywords(&[
    "auto",
    "none",
    "visiblepainted",
    "visiblefill",
    "visiblestroke",
    "visible",
    "painted",
    "fill",
    "stroke",
    "all",
    "bounding-box",
]);

static TOUCH_ACTION: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["none", "auto", "manipulation"]),
    Syntax::AnyOrder(&[
        Syntax::Keywords(&["pan-x", "pan-left", "pan-right"]),
        Syntax::Keywords(&["pan-y", "pan-up", "pan-down"]),
        Syntax::Keywords(&["pinch-zoom"]),
    ]),
]);

/// Canonical text: padding-box is the default box and omits its keyword.
fn clip_margin(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let mut box_keyword: Option<&'static str> = None;
    let mut offset: Option<f32> = None;
    for item in items.iter() {
        match item {
            ExtValue::Keyword(name) => box_keyword = Some(*name),
            ExtValue::Px(px) => offset = Some(*px),
            _ => return None,
        }
    }
    match (box_keyword, offset) {
        (Some(name), Some(px)) if name != "padding-box" => {
            if px == 0.0 {
                Some(ExtValue::Keyword(name))
            } else {
                Some(ExtValue::List {
                    sep: Sep::Space,
                    items: vec![ExtValue::Keyword(name), ExtValue::Px(px)].into_boxed_slice(),
                })
            }
        }
        (_, Some(px)) => Some(ExtValue::Px(px)),
        (Some("padding-box"), None) => Some(ExtValue::Px(0.0)),
        (Some(name), None) => Some(ExtValue::Keyword(name)),
        (None, None) => None,
    }
}

static MARGIN_TRIM_PAIR: Syntax = Syntax::AnyOrder(&[
    Syntax::Keywords(&["block-start"]),
    Syntax::Keywords(&["block-end"]),
]);
static MARGIN_TRIM: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["none", "block"]),
    Syntax::Map(&MARGIN_TRIM_PAIR, margin_trim_block),
]);

/// `block-start block-end` in either order computes to `block`.
fn margin_trim_block(value: ExtValue) -> Option<ExtValue> {
    match value {
        ExtValue::List { items, .. } if items.len() == 2 => Some(ExtValue::Keyword("block")),
        other => Some(other),
    }
}

static DYNAMIC_RANGE_LIMIT_KEYWORDS: Syntax =
    Syntax::Keywords(&["standard", "no-limit", "constrained"]);
static DYNAMIC_RANGE_LIMIT: Syntax = Syntax::OneOf(&[
    DYNAMIC_RANGE_LIMIT_KEYWORDS,
    Syntax::Custom(parse_range_limit_mix),
]);
// Chrome only computes `auto` for an element in the top layer; Sand has no
// top layer, so an author value always computes to `none`.
static OVERLAY: Syntax = Syntax::MapTable(&[
    ("none", ExtValue::Keyword("none")),
    ("auto", ExtValue::Keyword("none")),
]);

/// `dynamic-range-limit-mix()` weights: standard and constrained shares.
fn parse_mix_weights(
    text: &str,
    ctx: &ExtCtx<'_>,
    pool: &mut StylePool,
    depth: u16,
) -> Option<(f32, f32)> {
    if depth >= ctx.limits.max_nesting_depth {
        return None;
    }
    let (name, args) = function(text)?;
    if !crate::ascii::eq_ci(name, "dynamic-range-limit-mix") {
        return None;
    }
    let entries = split_tokens(args, ListSep::Comma, ctx.limits, false)?;
    if entries.is_empty() {
        return None;
    }
    let (mut standard, mut constrained, mut total) = (0.0f32, 0.0f32, 0.0f32);
    let mut all_zero = true;
    for entry in entries {
        let tokens = clip_tokens(entry.trim_ascii(), ctx.limits)?;
        let [limit, percent] = tokens.as_slice() else {
            return None;
        };
        let (limit, percent) = (*limit, *percent);
        let (ls, lc) = if crate::ascii::eq_ci(limit, "standard") {
            (1.0, 0.0)
        } else if crate::ascii::eq_ci(limit, "constrained") {
            (0.0, 1.0)
        } else if crate::ascii::eq_ci(limit, "no-limit") {
            (0.0, 0.0)
        } else {
            parse_mix_weights(limit, ctx, pool, depth + 1)?
        };
        let pct = mix_percent(percent, ctx, pool)?;
        if percent.contains('(') {
            all_zero = false;
        } else {
            if !(0.0..=100.0).contains(&pct) {
                return None;
            }
            all_zero &= pct == 0.0;
        }
        let fraction = 0.01f32 * pct.clamp(0.0, 100.0);
        total += fraction;
        standard += fraction * ls;
        constrained += fraction * lc;
    }
    if all_zero {
        return None;
    }
    if total == 0.0 {
        return Some((0.0, 0.0));
    }
    Some((standard / total, constrained / total))
}

/// One `<percentage>` argument of the mix, as a computed percentage.
fn mix_percent(text: &str, ctx: &ExtCtx<'_>, pool: &mut StylePool) -> Option<f32> {
    let mut input = Input::new(text, ctx.limits)?;
    let ExtValue::Percent(pct) = parse_part(&PERCENT_ANY, &mut input, pool, ctx)? else {
        return None;
    };
    input.peek().is_none().then_some(pct)
}

fn parse_range_limit_mix(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let component = input.peek()?;
    if component.kind() != ComponentKind::Function {
        return None;
    }
    let (standard, constrained) = parse_mix_weights(component.text(), ctx, pool, 0)?;
    input.next_component()?;
    Some(range_limit_value(standard, constrained))
}

/// Chrome serializes the normalized mix as a keyword or its non-zero shares.
fn range_limit_value(standard: f32, constrained: f32) -> ExtValue {
    let high = 1.0 - standard - constrained;
    if standard == 1.0 {
        return ExtValue::Keyword("standard");
    }
    if constrained == 1.0 {
        return ExtValue::Keyword("constrained");
    }
    if high == 1.0 {
        return ExtValue::Keyword("no-limit");
    }
    let shares = [
        ("standard", standard),
        ("constrained", constrained),
        ("no-limit", high),
    ];
    let items: Vec<ExtValue> = shares
        .into_iter()
        .filter(|(_, weight)| *weight != 0.0)
        .map(|(name, weight)| ExtValue::List {
            sep: Sep::Space,
            items: vec![ExtValue::Keyword(name), ExtValue::Percent(weight * 100.0)]
                .into_boxed_slice(),
        })
        .collect();
    ExtValue::Func {
        name: "dynamic-range-limit-mix",
        args: Box::new(ExtValue::List {
            sep: Sep::Comma,
            items: items.into_boxed_slice(),
        }),
    }
}

pub static ROWS: &[ExtRow] = rows! {
    AccentColor => "auto", AUTO_OR_COLOR;
    Appearance => "none", APPEARANCE;
    CaretAnimation => "auto", Syntax::Keywords(&["auto", "manual"]);
    CaretColor => "auto", AUTO_OR_COLOR;
    CaretShape => "auto", Syntax::Keywords(&["auto", "bar", "block", "underscore"]);
    Cursor => "auto", CURSOR;
    DynamicRangeLimit => "no-limit", DYNAMIC_RANGE_LIMIT;
    FieldSizing => "fixed", Syntax::Keywords(&["fixed", "content"]);
    ForcedColorAdjust => "auto", Syntax::Keywords(&["auto", "none", "preserve-parent-color"]);
    FrameSizing => "auto", Syntax::Keywords(&[
        "auto", "content-width", "content-height", "content-block-size", "content-inline-size",
    ]);
    Interactivity => "auto", Syntax::Keywords(&["auto", "inert"]);
    InterpolateSize => "numeric-only", Syntax::Keywords(&["numeric-only", "allow-keywords"]);
    MarginTrim => "none", MARGIN_TRIM;
    MathShift => "normal", Syntax::Keywords(&["normal", "compact"]);
    OverflowClipMargin => "0px", OVERFLOW_CLIP_MARGIN;
    Overlay => "none", OVERLAY;
    OverscrollBehaviorX => "auto", OVERSCROLL_BEHAVIOR;
    OverscrollBehaviorY => "auto", OVERSCROLL_BEHAVIOR;
    PageMarginSafety => "none", Syntax::Keywords(&["none", "clamp", "add"]);
    PointerEvents => "auto", POINTER_EVENTS;
    ScrollbarColor => "auto", SCROLLBAR_COLOR;
    ScrollbarGutter => "auto", SCROLLBAR_GUTTER;
    ScrollbarWidth => "auto", Syntax::Keywords(&["auto", "thin", "none"]);
    Speak => "normal", Syntax::Keywords(&[
        "none", "normal", "spell-out", "digits", "literal-punctuation", "no-punctuation",
    ]);
    TextFit => "none", Syntax::Keywords(&["none", "shrink", "grow"]);
    TouchAction => "auto", TOUCH_ACTION;
    WindowDrag => "none", Syntax::Keywords(&["none", "move"]);
};

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::properties::ext::check_id_cases;
    use crate::properties::PropertyId;

    #[test]
    fn computed_text_matches_stylo() {
        let cases: &[(PropertyId, &str, Option<&str>)] = &[
            (PropertyId::AccentColor, "red", Some("rgb(255, 0, 0)")),
            (PropertyId::AccentColor, "blue", Some("rgb(0, 0, 255)")),
            (PropertyId::AccentColor, "#fff", Some("rgb(255, 255, 255)")),
            (PropertyId::AccentColor, "auto", Some("auto")),
            (PropertyId::AccentColor, "auto auto", None),
            (PropertyId::AccentColor, "red blue", None),
            (PropertyId::AccentColor, "12px", None),
            (PropertyId::Appearance, "auto", Some("auto")),
            (PropertyId::Appearance, "none", Some("none")),
            (
                PropertyId::Appearance,
                "menulist-button",
                Some("menulist-button"),
            ),
            (PropertyId::Appearance, "progress-bar", Some("progress-bar")),
            (PropertyId::Appearance, "base-select", Some("base-select")),
            (
                PropertyId::Appearance,
                "slider-vertical",
                Some("slider-vertical"),
            ),
            (PropertyId::Appearance, "base", None),
            (PropertyId::Appearance, "menupopup", None),
            (PropertyId::Appearance, "auto none", None),
            (PropertyId::Appearance, "bogus", None),
            (PropertyId::CaretColor, "red", Some("rgb(255, 0, 0)")),
            (
                PropertyId::CaretColor,
                "transparent",
                Some("rgba(0, 0, 0, 0)"),
            ),
            (
                PropertyId::CaretColor,
                "rgba(10, 20, 30, 0.4)",
                Some("rgba(10, 20, 30, 0.4)"),
            ),
            (PropertyId::CaretColor, "auto", Some("auto")),
            (PropertyId::CaretColor, "red blue", None),
            (PropertyId::CaretColor, "12px", None),
            (PropertyId::Cursor, "default", Some("default")),
            (PropertyId::Cursor, "auto", Some("auto")),
            (PropertyId::Cursor, "-webkit-grab", Some("grab")),
            (PropertyId::Cursor, "-webkit-zoom-out", Some("zoom-out")),
            (PropertyId::Cursor, "-moz-grab", None),
            (
                PropertyId::Cursor,
                "url(\"https://example.com/\"), alias",
                Some("url(\"https://example.com/\"), alias"),
            ),
            (
                PropertyId::Cursor,
                "url(\"https://example.com/\") 1 calc(2 + 0), copy",
                Some("url(\"https://example.com/\") 1 2, copy"),
            ),
            (
                PropertyId::Cursor,
                "url(\"https://example.com/\") 3 -4, move",
                Some("url(\"https://example.com/\") 3 -4, move"),
            ),
            (PropertyId::Cursor, "en-resize", None),
            (
                PropertyId::Cursor,
                "url(\"https://example.com/\") alias",
                None,
            ),
            (
                PropertyId::Cursor,
                "url(\"https://example.com/\") 1, pointer",
                None,
            ),
            (PropertyId::Cursor, "linear-gradient(red), pointer", None),
            (
                PropertyId::Cursor,
                "image-set(url(\"https://example.com/\") 1x), grab",
                Some("image-set(url(\"https://example.com/\") 1dppx), grab"),
            ),
            (
                PropertyId::Cursor,
                "image-set(\"https://example.com/\" 1x) 5 6, grab",
                Some("image-set(url(\"https://example.com/\") 1dppx) 5 6, grab"),
            ),
            (
                PropertyId::Cursor,
                "image-set(linear-gradient(red) 1x), pointer",
                None,
            ),
            (PropertyId::FieldSizing, "fixed", Some("fixed")),
            (PropertyId::FieldSizing, "content", Some("content")),
            (PropertyId::FieldSizing, "CONTENT", Some("content")),
            (PropertyId::FieldSizing, "none", None),
            (PropertyId::FieldSizing, "auto", None),
            (PropertyId::FieldSizing, "100%", None),
            (PropertyId::ForcedColorAdjust, "auto", Some("auto")),
            (PropertyId::ForcedColorAdjust, "none", Some("none")),
            (PropertyId::ForcedColorAdjust, "NONE", Some("none")),
            (
                PropertyId::ForcedColorAdjust,
                "preserve-parent-color",
                Some("preserve-parent-color"),
            ),
            (PropertyId::ForcedColorAdjust, "normal", None),
            (PropertyId::Interactivity, "auto", Some("auto")),
            (PropertyId::Interactivity, "inert", Some("inert")),
            (PropertyId::Interactivity, "INERT", Some("inert")),
            (PropertyId::Interactivity, "none", None),
            (PropertyId::Interactivity, "auto inert", None),
            (PropertyId::OverflowClipMargin, "10px", Some("10px")),
            (
                PropertyId::OverflowClipMargin,
                "content-box",
                Some("content-box"),
            ),
            (
                PropertyId::OverflowClipMargin,
                "content-box 0px",
                Some("content-box"),
            ),
            (
                PropertyId::OverflowClipMargin,
                "10px content-box",
                Some("content-box 10px"),
            ),
            (
                PropertyId::OverflowClipMargin,
                "padding-box 10px",
                Some("10px"),
            ),
            (PropertyId::OverflowClipMargin, "-5px", Some("-5px")),
            (
                PropertyId::OverflowClipMargin,
                "content-box -5px",
                Some("content-box -5px"),
            ),
            (PropertyId::OverflowClipMargin, "calc(0.5em + 100px)", None),
            (PropertyId::OverflowClipMargin, "0", None),
            (PropertyId::OverflowClipMargin, "10", None),
            (
                PropertyId::OverflowClipMargin,
                "content-box border-box",
                None,
            ),
            (PropertyId::OverflowClipMargin, "10px 20px", None),
            (PropertyId::OverscrollBehaviorX, "auto", Some("auto")),
            (PropertyId::OverscrollBehaviorX, "contain", Some("contain")),
            (PropertyId::OverscrollBehaviorX, "chain", Some("chain")),
            (PropertyId::OverscrollBehaviorX, "none", Some("none")),
            (PropertyId::OverscrollBehaviorX, "contain none", None),
            (PropertyId::OverscrollBehaviorX, "bogus", None),
            (PropertyId::OverscrollBehaviorY, "auto", Some("auto")),
            (PropertyId::OverscrollBehaviorY, "contain", Some("contain")),
            (PropertyId::OverscrollBehaviorY, "chain", Some("chain")),
            (PropertyId::OverscrollBehaviorY, "none", Some("none")),
            (PropertyId::OverscrollBehaviorY, "contain none", None),
            (PropertyId::OverscrollBehaviorY, "bogus", None),
            (PropertyId::PointerEvents, "auto", Some("auto")),
            (PropertyId::PointerEvents, "none", Some("none")),
            (
                PropertyId::PointerEvents,
                "visiblepainted",
                Some("visiblepainted"),
            ),
            (PropertyId::PointerEvents, "visible", Some("visible")),
            (PropertyId::PointerEvents, "all", Some("all")),
            (
                PropertyId::PointerEvents,
                "bounding-box",
                Some("bounding-box"),
            ),
            (PropertyId::PointerEvents, "auto none", None),
            (PropertyId::PointerEvents, "bogus", None),
            (PropertyId::ScrollbarColor, "auto", Some("auto")),
            (
                PropertyId::ScrollbarColor,
                "red green",
                Some("rgb(255, 0, 0) rgb(0, 128, 0)"),
            ),
            (
                PropertyId::ScrollbarColor,
                "#FF0000 #00FF00",
                Some("rgb(255, 0, 0) rgb(0, 255, 0)"),
            ),
            (
                PropertyId::ScrollbarColor,
                "rgba(10, 20, 30, 0.4) blue",
                Some("rgba(10, 20, 30, 0.4) rgb(0, 0, 255)"),
            ),
            (PropertyId::ScrollbarColor, "red", None),
            (PropertyId::ScrollbarColor, "auto auto", None),
            (PropertyId::ScrollbarColor, "auto currentcolor", None),
            (PropertyId::ScrollbarColor, "red green blue", None),
            (PropertyId::ScrollbarGutter, "auto", Some("auto")),
            (PropertyId::ScrollbarGutter, "stable", Some("stable")),
            (
                PropertyId::ScrollbarGutter,
                "stable both-edges",
                Some("stable both-edges"),
            ),
            (
                PropertyId::ScrollbarGutter,
                "both-edges stable",
                Some("stable both-edges"),
            ),
            (PropertyId::ScrollbarGutter, "both-edges", None),
            (PropertyId::ScrollbarGutter, "auto stable", None),
            (PropertyId::ScrollbarGutter, "stable stable", None),
            (PropertyId::ScrollbarWidth, "auto", Some("auto")),
            (PropertyId::ScrollbarWidth, "thin", Some("thin")),
            (PropertyId::ScrollbarWidth, "none", Some("none")),
            (PropertyId::ScrollbarWidth, "THIN", Some("thin")),
            (PropertyId::ScrollbarWidth, "bogus", None),
            (PropertyId::ScrollbarWidth, "auto thin", None),
            (PropertyId::TouchAction, "auto", Some("auto")),
            (PropertyId::TouchAction, "none", Some("none")),
            (
                PropertyId::TouchAction,
                "pan-left pan-up",
                Some("pan-left pan-up"),
            ),
            (
                PropertyId::TouchAction,
                "pan-down pinch-zoom pan-left",
                Some("pan-left pan-down pinch-zoom"),
            ),
            (PropertyId::TouchAction, "pan-left pan-right", None),
            (
                PropertyId::TouchAction,
                "manipulation",
                Some("manipulation"),
            ),
            (PropertyId::TouchAction, "pan-x pan-y", Some("pan-x pan-y")),
            (PropertyId::TouchAction, "pan-y pan-x", Some("pan-x pan-y")),
            (
                PropertyId::TouchAction,
                "pinch-zoom pan-x",
                Some("pan-x pinch-zoom"),
            ),
            (
                PropertyId::TouchAction,
                "pan-x pan-y pinch-zoom",
                Some("pan-x pan-y pinch-zoom"),
            ),
            (PropertyId::TouchAction, "auto pan-x", None),
            (PropertyId::TouchAction, "pan-x pan-x", None),
            (PropertyId::TouchAction, "manipulation pan-x", None),
            (PropertyId::CaretAnimation, "auto", Some("auto")),
            (PropertyId::CaretAnimation, "manual", Some("manual")),
            (PropertyId::CaretAnimation, "none", None),
            (PropertyId::CaretShape, "bar", Some("bar")),
            (PropertyId::CaretShape, "UNDERSCORE", Some("underscore")),
            (PropertyId::CaretShape, "none", None),
            (PropertyId::DynamicRangeLimit, "no-limit", Some("no-limit")),
            (
                PropertyId::DynamicRangeLimit,
                "constrained",
                Some("constrained"),
            ),
            (PropertyId::DynamicRangeLimit, "constrained-high", None),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(standard 100%)",
                Some("standard"),
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(no-limit 50%, standard 50%)",
                Some("dynamic-range-limit-mix(standard 50%, no-limit 50%)"),
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(standard 1%, no-limit 2%)",
                Some("dynamic-range-limit-mix(standard 33.3333%, no-limit 66.6667%)"),
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(standard 30%, no-limit 20%)",
                Some("dynamic-range-limit-mix(standard 60%, no-limit 40%)"),
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(standard 50%, constrained 50%)",
                Some("dynamic-range-limit-mix(standard 50%, constrained 50%)"),
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(standard 50%, \
                 dynamic-range-limit-mix(no-limit 50%, constrained 50%) 50%)",
                Some("dynamic-range-limit-mix(standard 50%, constrained 25%, no-limit 25%)"),
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(standard calc(150%), no-limit 0%)",
                Some("standard"),
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(standard 0%, no-limit 0%)",
                None,
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(standard 150%)",
                None,
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(standard -10%)",
                None,
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix(standard 50% no-limit 50%)",
                None,
            ),
            (
                PropertyId::DynamicRangeLimit,
                "dynamic-range-limit-mix()",
                None,
            ),
            (PropertyId::FrameSizing, "auto", Some("auto")),
            (
                PropertyId::FrameSizing,
                "content-inline-size",
                Some("content-inline-size"),
            ),
            (PropertyId::FrameSizing, "none", None),
            (
                PropertyId::InterpolateSize,
                "numeric-only",
                Some("numeric-only"),
            ),
            (
                PropertyId::InterpolateSize,
                "allow-keywords",
                Some("allow-keywords"),
            ),
            (PropertyId::InterpolateSize, "auto", None),
            (PropertyId::MarginTrim, "block", Some("block")),
            (PropertyId::MarginTrim, "block-start", Some("block-start")),
            (
                PropertyId::MarginTrim,
                "block-end block-start",
                Some("block"),
            ),
            (PropertyId::MarginTrim, "inline", None),
            (PropertyId::MarginTrim, "block block-start", None),
            (PropertyId::MathShift, "compact", Some("compact")),
            (PropertyId::MathShift, "auto", None),
            (PropertyId::Overlay, "none", Some("none")),
            (PropertyId::Overlay, "auto", Some("none")),
            (PropertyId::Overlay, "AUTO", Some("none")),
            (PropertyId::Overlay, "top-layer", None),
            (PropertyId::PageMarginSafety, "clamp", Some("clamp")),
            (PropertyId::PageMarginSafety, "add", Some("add")),
            (PropertyId::PageMarginSafety, "auto", None),
            (PropertyId::Speak, "spell-out", Some("spell-out")),
            (
                PropertyId::Speak,
                "literal-punctuation",
                Some("literal-punctuation"),
            ),
            (PropertyId::Speak, "auto", None),
            (PropertyId::TextFit, "none", Some("none")),
            (PropertyId::TextFit, "shrink", Some("shrink")),
            (PropertyId::TextFit, "grow", Some("grow")),
            (PropertyId::TextFit, "auto", None),
            (PropertyId::WindowDrag, "move", Some("move")),
            (PropertyId::WindowDrag, "no-drag", None),
        ];
        check_id_cases(ROWS, cases);
    }
}
