// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Legacy `-webkit-` longhands and properties that Chrome still exposes.

use super::backgrounds::{
    BORDER_IMAGE_OUTSET, BORDER_IMAGE_REPEAT, BORDER_IMAGE_SLICE, BORDER_IMAGE_WIDTH,
};
use super::syntax::{parse_part, rows, ExtCtx, FlagOutput, FlagSpec, Input, Syntax};
use super::{
    ExtRow, ExtValue, Sep, AUTO, COLOR, IMAGE, LENGTH_NON_NEGATIVE, LENGTH_PCT, NUMBER_ANY, NONE,
    STR,
};
use crate::computed::StylePool;
use crate::properties::{expand_shorthand, ExpandedDecl, PropertyId, ShorthandId};

static TEXT_STROKE_WIDTH: Syntax = Syntax::OneOf(&[
    Syntax::MapTable(&[
        ("thin", ExtValue::Px(0.333333)),
        ("medium", ExtValue::Px(1.0)),
        ("thick", ExtValue::Px(1.66667)),
    ]),
    LENGTH_NON_NEGATIVE,
]);

static TEXT_SIZE_ADJUST: Syntax = Syntax::OneOf(&[
    AUTO,
    Syntax::MapTable(&[("none", ExtValue::Percent(100.0))]),
    Syntax::Percent { min: 0.0 },
]);

static TEXT_DECORATION_FLAGS: FlagSpec = FlagSpec::new(
    &[
        "underline",
        "overline",
        "line-through",
        "blink",
        "spelling-error",
        "grammar-error",
    ],
    FlagOutput::SpaceList,
);

fn decorations_in_effect(value: ExtValue) -> Option<ExtValue> {
    match &value {
        ExtValue::Keyword(_) => Some(ExtValue::Keyword("none")),
        ExtValue::List { items, .. }
            if !items.iter().any(|item| {
                matches!(item, ExtValue::Keyword("spelling-error" | "grammar-error"))
            }) =>
        {
            Some(ExtValue::Keyword("none"))
        }
        _ => None,
    }
}

static TEXT_DECORATIONS_IN_EFFECT: Syntax = Syntax::Map(
    &Syntax::OneOf(&[NONE, Syntax::FlagSet(&TEXT_DECORATION_FLAGS)]),
    decorations_in_effect,
);

static REFLECT_DIRECTION: Syntax = Syntax::Keywords(&["above", "below", "left", "right"]);
static WEBKIT_TEXT_ORIENTATION: Syntax = Syntax::OneOf(&[
    Syntax::Alias(&[("sideways-right", "sideways")]),
    Syntax::Keywords(&["upright", "sideways", "vertical-right"]),
]);

fn mask_longhand(
    decls: &[ExpandedDecl],
    id: PropertyId,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let decl = decls.iter().find(|decl| decl.property == id)?;
    let row = super::row(id)?;
    super::parse(row.syntax, &decl.value, pool, ctx)
}
fn ext_list(sep: Sep, items: Vec<ExtValue>) -> ExtValue {
    ExtValue::List {
        sep,
        items: items.into_boxed_slice(),
    }
}

fn origin_axis(h: bool, i: &mut Input<'_>, p: &mut StylePool, c: &ExtCtx<'_>) -> Option<ExtValue> {
    let part = super::syntax::parse_pos_part(h, false, i, p, c)?;
    Some(ExtValue::LengthPct(super::syntax::position_value(part, p)))
}
fn parse_origin_x(i: &mut Input<'_>, p: &mut StylePool, c: &ExtCtx<'_>) -> Option<ExtValue> {
    origin_axis(true, i, p, c)
}
fn parse_origin_y(i: &mut Input<'_>, p: &mut StylePool, c: &ExtCtx<'_>) -> Option<ExtValue> {
    origin_axis(false, i, p, c)
}
static ORIGIN_X_AXIS: Syntax = Syntax::Custom(parse_origin_x);
static ORIGIN_Y_AXIS: Syntax = Syntax::Custom(parse_origin_y);

/// `-webkit-box-reflect`: direction, offset, and an optional mask nine-piece image.
fn parse_box_reflect(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let direction = parse_part(&REFLECT_DIRECTION, input, pool, ctx)?;
    let mark = input.save();
    let offset = match parse_part(&LENGTH_PCT, input, pool, ctx) {
        Some(value) => value,
        None => {
            input.restore(mark);
            if input.peek().is_some() {
                return None;
            }
            ExtValue::Px(0.0)
        }
    };
    let mask = if input.peek().is_some() {
        let text = input.remaining_text()?;
        let decls = expand_shorthand(ShorthandId::WebkitMaskBoxImage, text, ctx.limits)?;
        input.consume_all();
        let source = decls
            .iter()
            .find(|decl| decl.property == PropertyId::WebkitMaskBoxImageSource)?;
        if crate::ascii::eq_ci(&source.value, "none") {
            ExtValue::Keyword("none")
        } else {
            use PropertyId::*;
            let source = mask_longhand(&decls, WebkitMaskBoxImageSource, pool, ctx)?;
            let slice = mask_longhand(&decls, WebkitMaskBoxImageSlice, pool, ctx)?;
            let width = mask_longhand(&decls, WebkitMaskBoxImageWidth, pool, ctx)?;
            let outset = mask_longhand(&decls, WebkitMaskBoxImageOutset, pool, ctx)?;
            let repeat = mask_longhand(&decls, WebkitMaskBoxImageRepeat, pool, ctx)?;
            let tail = ext_list(Sep::Space, vec![outset, repeat]);
            let second = ext_list(Sep::Slash, vec![width, tail]);
            let first = ext_list(Sep::Slash, vec![slice, second]);
            ext_list(Sep::Space, vec![source, first])
        }
    } else {
        ExtValue::Keyword("none")
    };
    Some(ext_list(Sep::Space, vec![direction, offset, mask]))
}

static BOX_REFLECT: Syntax = Syntax::Custom(parse_box_reflect);

pub static ROWS: &[ExtRow] = rows! {
    AppRegion => "none", Syntax::Keywords(&["none", "drag", "no-drag"]);
    PrintColorAdjust => "economy", Syntax::Keywords(&["economy", "exact"]);
    TextSizeAdjust => "auto", TEXT_SIZE_ADJUST;
    WebkitBorderHorizontalSpacing => "0px", LENGTH_NON_NEGATIVE;
    WebkitBorderVerticalSpacing => "0px", LENGTH_NON_NEGATIVE;
    WebkitBoxAlign => "stretch", Syntax::Keywords(&["stretch", "start", "center", "end", "baseline"]);
    WebkitBoxDirection => "normal", Syntax::Keywords(&["normal", "reverse"]);
    WebkitBoxFlex => "0", NUMBER_ANY;
    WebkitBoxOrdinalGroup => "1", Syntax::Integer { min: 1, max: i32::MAX };
    WebkitBoxPack => "start", Syntax::Keywords(&["start", "center", "end", "justify"]);
    WebkitBoxReflect => "none", BOX_REFLECT, NONE;
    WebkitFontSmoothing => "auto", Syntax::Keywords(&["auto", "none", "antialiased", "subpixel-antialiased"]);
    WebkitLocale => "auto", Syntax::OneOf(&[AUTO, STR]);
    WebkitMaskBoxImageOutset => "0", BORDER_IMAGE_OUTSET;
    WebkitMaskBoxImageRepeat => "stretch", BORDER_IMAGE_REPEAT;
    WebkitMaskBoxImageSlice => "0 fill", BORDER_IMAGE_SLICE;
    WebkitMaskBoxImageSource => "none", IMAGE;
    WebkitMaskBoxImageWidth => "auto", BORDER_IMAGE_WIDTH;
    PerspectiveOriginXAxis => "50%", ORIGIN_X_AXIS;
    PerspectiveOriginYAxis => "50%", ORIGIN_Y_AXIS;
    WebkitRtlOrdering => "logical", Syntax::Keywords(&["logical", "visual"]);
    WebkitRubyPosition => "before", Syntax::Keywords(&["before", "after"]);
    WebkitTapHighlightColor => "rgba(0, 0, 0, 0.18)", COLOR;
    WebkitTextCombine => "none", Syntax::Keywords(&["none", "horizontal"]);
    WebkitTextDecorationsInEffect => "none", TEXT_DECORATIONS_IN_EFFECT;
    WebkitTextOrientation => "vertical-right", WEBKIT_TEXT_ORIENTATION;
    WebkitTextStrokeColor => "currentcolor", COLOR;
    WebkitTextStrokeWidth => "0px", TEXT_STROKE_WIDTH;
    TransformOriginXAxis => "50%", ORIGIN_X_AXIS;
    TransformOriginYAxis => "50%", ORIGIN_Y_AXIS;
    TransformOriginZAxis => "0px", super::LENGTH_ANY;
    WebkitUserDrag => "auto", Syntax::Keywords(&["auto", "none", "element"]);
    WebkitUserModify => "read-only", Syntax::Keywords(&["read-only", "read-write", "read-write-plaintext-only"]);
};
