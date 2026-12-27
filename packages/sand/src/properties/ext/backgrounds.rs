// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Background, mask, border-image and object-position longhands.
//! Grammars and computed text follow Stylo's servo build: longhands.toml plus
//! values/specified, values/computed and values/generics.

use super::syntax::{
    comma_repeat, flag_parser, keyword_part, pair_dedup, parse_comma_list, parse_flag_set,
    parse_part, parse_pos_pair, parse_pos_part, rows, try_part, ExtCtx, FlagOutput, FlagSpec,
    Input, PosPart, Side, Syntax,
};
use super::{space_list, ExtRow, ExtValue};
use crate::computed::types::LengthPct;
use crate::computed::StylePool;
use crate::values::calc::CalcNode;

/// Maximum comma-separated layers in one list value.
const MAX_LAYERS: usize = 64;

static POSITION_X: Syntax = Syntax::Custom(position_x);
static POSITION_Y: Syntax = Syntax::Custom(position_y);
static OBJECT_POSITION: Syntax = Syntax::Custom(object_position);

static SIZE_SIDE: Syntax =
    Syntax::OneOf(&[Syntax::Keywords(&["auto"]), Syntax::LengthPct { min: 0.0 }]);
static COVER_CONTAIN: Syntax = Syntax::Keywords(&["cover", "contain"]);
static SIZE: Syntax = Syntax::Custom(background_size);

static REPEAT_KEYWORD: Syntax = Syntax::Keywords(&["repeat", "space", "round", "no-repeat"]);
static REPEAT_FIRST: Syntax = Syntax::Keywords(&[
    "repeat",
    "space",
    "round",
    "no-repeat",
    "repeat-x",
    "repeat-y",
]);
static REPEAT: Syntax = Syntax::Custom(background_repeat);

static BOX_KEYWORD: Syntax = Syntax::Keywords(&["border-box", "padding-box", "content-box"]);
static BOX_LIST: Syntax = comma_repeat(&BOX_KEYWORD, MAX_LAYERS);

static CLIP_KEYWORD: Syntax =
    Syntax::Keywords(&["border-box", "padding-box", "content-box", "text"]);
static BACKGROUND_CLIP: Syntax = comma_repeat(&CLIP_KEYWORD, MAX_LAYERS);

static BLEND_KEYWORD: Syntax = Syntax::Keywords(&[
    "normal",
    "multiply",
    "screen",
    "overlay",
    "darken",
    "lighten",
    "color-dodge",
    "color-burn",
    "hard-light",
    "soft-light",
    "difference",
    "exclusion",
    "hue",
    "saturation",
    "color",
    "luminosity",
    "plus-lighter",
]);
static BACKGROUND_BLEND_MODE: Syntax = comma_repeat(&BLEND_KEYWORD, MAX_LAYERS);

static ATTACHMENT_KEYWORD: Syntax = Syntax::Keywords(&["scroll", "fixed", "local"]);
static BACKGROUND_ATTACHMENT: Syntax = comma_repeat(&ATTACHMENT_KEYWORD, MAX_LAYERS);

static MASK_IMAGE: Syntax = comma_repeat(&Syntax::Image, MAX_LAYERS);
static MASK_MODE: Syntax = comma_repeat(
    &Syntax::Keywords(&["match-source", "alpha", "luminance"]),
    MAX_LAYERS,
);
static MASK_COMPOSITE: Syntax = comma_repeat(
    &Syntax::Keywords(&["add", "subtract", "intersect", "exclude"]),
    MAX_LAYERS,
);
static MASK_TYPE: Syntax = Syntax::Keywords(&["luminance", "alpha"]);

static FILL: Syntax = Syntax::Keywords(&["fill"]);
static LENGTH_OR_NUMBER: Syntax = Syntax::OneOf(&[
    Syntax::Number {
        min: 0.0,
        max: f32::MAX,
    },
    Syntax::Length { min: 0.0 },
]);
static NUMBER_OR_PERCENT: Syntax = Syntax::OneOf(&[
    Syntax::Percent { min: 0.0 },
    Syntax::Number {
        min: 0.0,
        max: f32::MAX,
    },
]);
static WIDTH_SIDE: Syntax = Syntax::OneOf(&[
    Syntax::Number {
        min: 0.0,
        max: f32::MAX,
    },
    Syntax::LengthPct { min: 0.0 },
    Syntax::Keywords(&["auto"]),
]);
static BORDER_IMAGE_SLICE: Syntax = Syntax::Custom(border_image_slice);
static BORDER_IMAGE_WIDTH: Syntax = Syntax::Custom(border_image_width);
static BORDER_IMAGE_OUTSET: Syntax = Syntax::Custom(border_image_outset);
static BORDER_IMAGE_REPEAT_KEYWORD: Syntax =
    Syntax::Keywords(&["stretch", "repeat", "round", "space"]);
static BORDER_IMAGE_REPEAT: Syntax = Syntax::PairDedup(&BORDER_IMAGE_REPEAT_KEYWORD);
static BORDER_IMAGE_SOURCE: Syntax = Syntax::Image;

static BOX_DECORATION_BREAK: Syntax = Syntax::Keywords(&["slice", "clone"]);
static OBJECT_FIT_SPEC: FlagSpec = FlagSpec::new(
    &["fill", "none", "contain", "cover", "scale-down"],
    FlagOutput::Bits(object_fit_value),
)
.groups(&[0b01111, 0b10011]);
static OBJECT_FIT: Syntax = Syntax::Custom(object_fit);
flag_parser!(object_fit, OBJECT_FIT_SPEC);

pub static ROWS: &[ExtRow] = rows! {
    BackgroundAttachment => "scroll", BACKGROUND_ATTACHMENT;
    BackgroundBlendMode => "normal", BACKGROUND_BLEND_MODE;
    BackgroundClip => "border-box", BACKGROUND_CLIP;
    BackgroundOrigin => "padding-box", BOX_LIST;
    BackgroundPositionX => "0%", POSITION_X;
    BackgroundPositionY => "0%", POSITION_Y;
    BackgroundRepeat => "repeat", REPEAT;
    BackgroundSize => "auto", SIZE;
    BorderImageOutset => "0", BORDER_IMAGE_OUTSET;
    BorderImageRepeat => "stretch", BORDER_IMAGE_REPEAT;
    BorderImageSlice => "100%", BORDER_IMAGE_SLICE;
    BorderImageSource => "none", BORDER_IMAGE_SOURCE;
    BorderImageWidth => "1", BORDER_IMAGE_WIDTH;
    BoxDecorationBreak => "slice", BOX_DECORATION_BREAK;
    MaskClip => "border-box", BOX_LIST;
    MaskComposite => "add", MASK_COMPOSITE;
    MaskImage => "none", MASK_IMAGE;
    MaskMode => "match-source", MASK_MODE;
    MaskOrigin => "border-box", BOX_LIST;
    MaskPositionX => "0%", POSITION_X;
    MaskPositionY => "0%", POSITION_Y;
    MaskRepeat => "repeat", REPEAT;
    MaskSize => "auto", SIZE;
    MaskType => "luminance", MASK_TYPE;
    ObjectFit => "fill", OBJECT_FIT;
    ObjectPosition => "50% 50%", OBJECT_POSITION;
};
#[inline(never)]
fn hundred_percent_minus(offset: LengthPct, pool: &mut StylePool) -> LengthPct {
    match offset {
        LengthPct::Px(px) => LengthPct::Calc {
            px: -px,
            pct: 100.0,
        },
        LengthPct::Pct(pct) => LengthPct::Pct(100.0 - pct),
        LengthPct::Calc { px, pct } => {
            if px == 0.0 {
                LengthPct::Pct(100.0 - pct)
            } else {
                LengthPct::Calc {
                    px: -px,
                    pct: 100.0 - pct,
                }
            }
        }
        LengthPct::Expr(id) => {
            let node = pool.calc_expr(id).clone();
            let base = CalcNode::Linear {
                px: 0.0,
                pct: 100.0,
            };
            LengthPct::Expr(pool.intern_calc_expr(CalcNode::Sum(vec![base, node])))
        }
    }
}

fn position_value(part: PosPart, pool: &mut StylePool) -> LengthPct {
    match part {
        PosPart::Center => LengthPct::Pct(50.0),
        PosPart::Length(value) => value,
        PosPart::Side(Side::Start, None) => LengthPct::Pct(0.0),
        PosPart::Side(Side::End, None) => LengthPct::Pct(100.0),
        PosPart::Side(Side::Start, Some(offset)) => offset,
        PosPart::Side(Side::End, Some(offset)) => hundred_percent_minus(offset, pool),
    }
}

fn position_x_item(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let part = parse_pos_part(true, true, input, pool, ctx)?;
    Some(ExtValue::LengthPct(position_value(part, pool)))
}

fn position_y_item(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let part = parse_pos_part(false, true, input, pool, ctx)?;
    Some(ExtValue::LengthPct(position_value(part, pool)))
}

fn position_x(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    parse_comma_list(position_x_item, MAX_LAYERS, false, input, pool, ctx)
}

fn position_y(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    parse_comma_list(position_y_item, MAX_LAYERS, false, input, pool, ctx)
}

fn object_position(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let (x, y) = parse_pos_pair(input, pool, ctx)?;
    let x = position_value(x, pool);
    let y = position_value(y, pool);
    Some(space_list(vec![
        ExtValue::LengthPct(x),
        ExtValue::LengthPct(y),
    ]))
}

fn size_item(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let auto = ExtValue::Keyword("auto");
    if let Some(width) = try_part(&SIZE_SIDE, input, pool, ctx) {
        let height = try_part(&SIZE_SIDE, input, pool, ctx).unwrap_or_else(|| auto.clone());
        if width == auto && height == auto {
            return Some(auto);
        }
        return Some(space_list(vec![width, height]));
    }
    let word = keyword_part(&COVER_CONTAIN, input, pool, ctx)?;
    Some(ExtValue::Keyword(word))
}

fn background_size(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_comma_list(size_item, MAX_LAYERS, true, input, pool, ctx)
}

fn repeat_item(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let first = keyword_part(&REPEAT_FIRST, input, pool, ctx)?;
    let (horizontal, vertical) = match first {
        "repeat-x" => ("repeat", "no-repeat"),
        "repeat-y" => ("no-repeat", "repeat"),
        other => {
            let second = keyword_part(&REPEAT_KEYWORD, input, pool, ctx).unwrap_or(other);
            (other, second)
        }
    };
    match (horizontal, vertical) {
        ("repeat", "no-repeat") => Some(ExtValue::Keyword("repeat-x")),
        ("no-repeat", "repeat") => Some(ExtValue::Keyword("repeat-y")),
        _ => Some(pair_dedup(
            ExtValue::Keyword(horizontal),
            Some(ExtValue::Keyword(vertical)),
        )),
    }
}

fn background_repeat(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_comma_list(repeat_item, MAX_LAYERS, true, input, pool, ctx)
}

/// Parse one to four rect sides and shorten the four-side expansion.
#[inline(never)]
fn parse_rect(
    side: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<Vec<ExtValue>> {
    let mut sides = vec![parse_part(side, input, pool, ctx)?];
    while sides.len() < 4 {
        let Some(next) = try_part(side, input, pool, ctx) else {
            break;
        };
        sides.push(next);
    }
    shorten_rect(expand_rect(sides))
}

/// Expand one to four rect sides to four in CSS order.
fn expand_rect(sides: Vec<ExtValue>) -> Vec<ExtValue> {
    let Some(first) = sides.first() else {
        return Vec::new();
    };
    let second = sides.get(1).unwrap_or(first);
    let third = sides.get(2).unwrap_or(first);
    let fourth = sides.get(3).unwrap_or(second);
    vec![first.clone(), second.clone(), third.clone(), fourth.clone()]
}

fn shorten_rect(sides: Vec<ExtValue>) -> Option<Vec<ExtValue>> {
    let [a, b, c, d]: [ExtValue; 4] = sides.try_into().ok()?;
    if b != d {
        return Some(vec![a, b, c, d]);
    }
    if a != c {
        return Some(vec![a, b, c]);
    }
    if a == b {
        return Some(vec![a]);
    }
    Some(vec![a, b])
}

/// Four-side rect value for the border-image outset and width longhands.
fn rect_value(
    side: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    Some(space_list(parse_rect(side, input, pool, ctx)?))
}

fn border_image_outset(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    rect_value(&LENGTH_OR_NUMBER, input, pool, ctx)
}

fn border_image_width(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    rect_value(&WIDTH_SIDE, input, pool, ctx)
}

#[inline(never)]
fn border_image_slice(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mut fill = keyword_part(&FILL, input, pool, ctx).is_some();
    let mut items = parse_rect(&NUMBER_OR_PERCENT, input, pool, ctx)?;
    if !fill {
        fill = keyword_part(&FILL, input, pool, ctx).is_some();
    }
    if fill {
        items.push(ExtValue::Keyword("fill"));
    }
    Some(space_list(items))
}

/// Canonical object-fit text for its matched flag bits.
fn object_fit_value(bits: u32) -> ExtValue {
    match bits {
        0b00001 => ExtValue::Keyword("fill"),
        0b00010 => ExtValue::Keyword("none"),
        0b00100 => ExtValue::Keyword("contain"),
        0b01000 => ExtValue::Keyword("cover"),
        0b11000 => space_list(vec![
            ExtValue::Keyword("cover"),
            ExtValue::Keyword("scale-down"),
        ]),
        _ => ExtValue::Keyword("scale-down"),
    }
}

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::computed::StylePool;
    use crate::limits::StyleLimits;
    use crate::properties::ext::{parse, ExtCtx};
    use crate::properties::PropertyId;
    use crate::values::calc::EvalContext;

    fn written(id: PropertyId, text: &str) -> Option<String> {
        let row = ROWS.iter().find(|row| row.id == id)?;
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: crate::computed::WritingMode::HorizontalTb,
        };
        let mut pool = StylePool::new();
        let value = parse(row.syntax, text, &mut pool, &ctx)?;
        let mut out = String::new();
        value.write(&pool, &mut out);
        Some(out)
    }

    #[test]
    fn initial_values_write_their_text() {
        for row in ROWS {
            assert_eq!(
                written(row.id, row.initial).as_deref(),
                Some(row.initial),
                "initial for {:?}",
                row.id
            );
        }
    }

    #[test]
    fn computed_text_matches_stylo() {
        // Expected text from Stylo's computed ToCss and the WPT files in /tmp/audit/fails.
        let cases: &[(PropertyId, &str, Option<&str>)] = &[
            // css-backgrounds/parsing/background-attachment-computed.html
            (PropertyId::BackgroundAttachment, "fixed", Some("fixed")),
            (
                PropertyId::BackgroundAttachment,
                "scroll, fixed, local",
                Some("scroll, fixed, local"),
            ),
            (
                PropertyId::BackgroundAttachment,
                "local, fixed, scroll, fixed",
                Some("local, fixed, scroll, fixed"),
            ),
            (PropertyId::BackgroundAttachment, "auto", None),
            (PropertyId::BackgroundAttachment, "local, none", None),
            // compositing/parsing/background-blend-mode-computed.html
            (
                PropertyId::BackgroundBlendMode,
                "multiply",
                Some("multiply"),
            ),
            (
                PropertyId::BackgroundBlendMode,
                "normal, luminosity, color",
                Some("normal, luminosity, color"),
            ),
            (
                PropertyId::BackgroundBlendMode,
                "screen, overlay",
                Some("screen, overlay"),
            ),
            (PropertyId::BackgroundBlendMode, "auto", None),
            (PropertyId::BackgroundBlendMode, "normal luminosity", None),
            // css-backgrounds/parsing/background-clip-computed.html
            (
                PropertyId::BackgroundClip,
                "padding-box",
                Some("padding-box"),
            ),
            (PropertyId::BackgroundClip, "text", Some("text")),
            (
                PropertyId::BackgroundClip,
                "content-box, border-box, padding-box",
                Some("content-box, border-box, padding-box"),
            ),
            (PropertyId::BackgroundClip, "border", None),
            (PropertyId::BackgroundClip, "fill-box", None),
            // css-backgrounds/parsing/background-origin-computed.html
            (
                PropertyId::BackgroundOrigin,
                "border-box",
                Some("border-box"),
            ),
            (
                PropertyId::BackgroundOrigin,
                "content-box, border-box",
                Some("content-box, border-box"),
            ),
            (
                PropertyId::BackgroundOrigin,
                "padding-box",
                Some("padding-box"),
            ),
            (PropertyId::BackgroundOrigin, "fill-box", None),
            (PropertyId::BackgroundOrigin, "margin-box", None),
            // css-backgrounds/parsing/background-position-x-computed.html
            (PropertyId::BackgroundPositionX, "center", Some("50%")),
            (PropertyId::BackgroundPositionX, "right", Some("100%")),
            (
                PropertyId::BackgroundPositionX,
                "-20%, 10px",
                Some("-20%, 10px"),
            ),
            (PropertyId::BackgroundPositionX, "left -20%", Some("-20%")),
            (
                PropertyId::BackgroundPositionX,
                "calc(10px - 0.5em)",
                Some("2px"),
            ),
            (PropertyId::BackgroundPositionX, "bottom", None),
            (PropertyId::BackgroundPositionX, "center 10px", None),
            (PropertyId::BackgroundPositionX, "right left", None),
            // css-backgrounds/parsing/background-position-y-computed.html
            (PropertyId::BackgroundPositionY, "bottom", Some("100%")),
            (
                PropertyId::BackgroundPositionY,
                "center, top",
                Some("50%, 0%"),
            ),
            (PropertyId::BackgroundPositionY, "top -20%", Some("-20%")),
            (
                PropertyId::BackgroundPositionY,
                "calc(10px - 0.5em)",
                Some("2px"),
            ),
            (PropertyId::BackgroundPositionY, "left", None),
            (PropertyId::BackgroundPositionY, "bottom top", None),
            // css-backgrounds/parsing/background-repeat-computed.html
            (PropertyId::BackgroundRepeat, "repeat-x", Some("repeat-x")),
            (
                PropertyId::BackgroundRepeat,
                "round no-repeat",
                Some("round no-repeat"),
            ),
            (
                PropertyId::BackgroundRepeat,
                "repeat repeat",
                Some("repeat"),
            ),
            (
                PropertyId::BackgroundRepeat,
                "repeat space, round no-repeat, repeat-x",
                Some("repeat space, round no-repeat, repeat-x"),
            ),
            (PropertyId::BackgroundRepeat, "45", None),
            (PropertyId::BackgroundRepeat, "repeat-y round", None),
            // css-backgrounds/parsing/background-size-computed.html
            (PropertyId::BackgroundSize, "1px", Some("1px auto")),
            (PropertyId::BackgroundSize, "auto auto", Some("auto")),
            (PropertyId::BackgroundSize, "contain", Some("contain")),
            (
                PropertyId::BackgroundSize,
                "auto 1px, 2% 3%, contain",
                Some("auto 1px, 2% 3%, contain"),
            ),
            (PropertyId::BackgroundSize, "-1px", None),
            (PropertyId::BackgroundSize, "1px 2px 3px", None),
            // css-backgrounds/parsing/border-image-outset-computed.html
            (PropertyId::BorderImageOutset, "2", Some("2")),
            (PropertyId::BorderImageOutset, "1px", Some("1px")),
            (
                PropertyId::BorderImageOutset,
                "1px 2 3px",
                Some("1px 2 3px"),
            ),
            (
                PropertyId::BorderImageOutset,
                "1px 2 3px 4",
                Some("1px 2 3px 4"),
            ),
            (PropertyId::BorderImageOutset, "-1", None),
            (PropertyId::BorderImageOutset, "1%", None),
            // css-backgrounds/parsing/border-image-repeat-computed.html
            (PropertyId::BorderImageRepeat, "round", Some("round")),
            (
                PropertyId::BorderImageRepeat,
                "round space",
                Some("round space"),
            ),
            (PropertyId::BorderImageRepeat, "space space", Some("space")),
            (
                PropertyId::BorderImageRepeat,
                "stretch repeat",
                Some("stretch repeat"),
            ),
            (PropertyId::BorderImageRepeat, "auto", None),
            (PropertyId::BorderImageRepeat, "stretch repeat round", None),
            // css-backgrounds/parsing/border-image-slice-computed.html
            (PropertyId::BorderImageSlice, "1", Some("1")),
            (PropertyId::BorderImageSlice, "1 2% 3", Some("1 2% 3")),
            (
                PropertyId::BorderImageSlice,
                "1% 2 3% 4 fill",
                Some("1% 2 3% 4 fill"),
            ),
            (
                PropertyId::BorderImageSlice,
                "fill 1 2% 3 4%",
                Some("1 2% 3 4% fill"),
            ),
            (PropertyId::BorderImageSlice, "-10", None),
            (PropertyId::BorderImageSlice, "fill", None),
            (PropertyId::BorderImageSlice, "1% fill 2%", None),
            // css-backgrounds/parsing/border-image-source-computed.html
            (PropertyId::BorderImageSource, "none", Some("none")),
            (
                PropertyId::BorderImageSource,
                "url(\"http://www.example.com/\")",
                Some("url(\"http://www.example.com/\")"),
            ),
            (
                PropertyId::BorderImageSource,
                "linear-gradient(-45deg, red, lime)",
                Some("linear-gradient(-45deg, rgb(255, 0, 0), rgb(0, 255, 0))"),
            ),
            (PropertyId::BorderImageSource, "auto", None),
            (
                PropertyId::BorderImageSource,
                "none, url(\"http://www.example.com/\")",
                None,
            ),
            // css-backgrounds/parsing/border-image-width-computed.html
            (PropertyId::BorderImageWidth, "0", Some("0")),
            (PropertyId::BorderImageWidth, "10px", Some("10px")),
            (
                PropertyId::BorderImageWidth,
                "1 auto 10px",
                Some("1 auto 10px"),
            ),
            (
                PropertyId::BorderImageWidth,
                "20% 10px auto 1",
                Some("20% 10px auto 1"),
            ),
            (PropertyId::BorderImageWidth, "-1px", None),
            (PropertyId::BorderImageWidth, "none", None),
            // css-break/parsing/box-decoration-break-computed.html
            (PropertyId::BoxDecorationBreak, "clone", Some("clone")),
            (PropertyId::BoxDecorationBreak, "slice", Some("slice")),
            (PropertyId::BoxDecorationBreak, "CLONE", Some("clone")),
            (PropertyId::BoxDecorationBreak, "auto", None),
            (PropertyId::BoxDecorationBreak, "slice clone", None),
            // css-masking/parsing/mask-clip-computed.html
            (PropertyId::MaskClip, "padding-box", Some("padding-box")),
            (PropertyId::MaskClip, "border-box", Some("border-box")),
            (
                PropertyId::MaskClip,
                "content-box, border-box",
                Some("content-box, border-box"),
            ),
            (PropertyId::MaskClip, "text", None),
            (PropertyId::MaskClip, "margin-box", None),
            // css-masking/parsing/mask-composite-computed.html
            (PropertyId::MaskComposite, "subtract", Some("subtract")),
            (PropertyId::MaskComposite, "intersect", Some("intersect")),
            (
                PropertyId::MaskComposite,
                "add, subtract",
                Some("add, subtract"),
            ),
            (PropertyId::MaskComposite, "xor", None),
            (PropertyId::MaskComposite, "add subtract", None),
            // css-masking/parsing/mask-image-computed.html
            (PropertyId::MaskImage, "none", Some("none")),
            (
                PropertyId::MaskImage,
                "url(\"http://{{host}}/\")",
                Some("url(\"http://{{host}}/\")"),
            ),
            (
                PropertyId::MaskImage,
                "none, url(\"http://{{host}}/\")",
                Some("none, url(\"http://{{host}}/\")"),
            ),
            (PropertyId::MaskImage, "auto", None),
            (PropertyId::MaskImage, "none, auto", None),
            // css-masking/parsing/mask-mode-computed.html
            (PropertyId::MaskMode, "alpha", Some("alpha")),
            (
                PropertyId::MaskMode,
                "luminance, alpha",
                Some("luminance, alpha"),
            ),
            (
                PropertyId::MaskMode,
                "match-source, alpha, luminance, luminance",
                Some("match-source, alpha, luminance, luminance"),
            ),
            (PropertyId::MaskMode, "auto", None),
            (PropertyId::MaskMode, "alpha luminance", None),
            // css-masking/parsing/mask-origin-computed.html
            (PropertyId::MaskOrigin, "border-box", Some("border-box")),
            (PropertyId::MaskOrigin, "padding-box", Some("padding-box")),
            (
                PropertyId::MaskOrigin,
                "content-box, padding-box",
                Some("content-box, padding-box"),
            ),
            (PropertyId::MaskOrigin, "fill-box", None),
            (PropertyId::MaskOrigin, "text", None),
            // css-masking/parsing/mask-position-x-computed.html
            (PropertyId::MaskPositionX, "center", Some("50%")),
            (PropertyId::MaskPositionX, "left -20%", Some("-20%")),
            (PropertyId::MaskPositionX, "10px, 0.5em", Some("10px, 8px")),
            (PropertyId::MaskPositionX, "top", None),
            (PropertyId::MaskPositionX, "right left", None),
            // css-masking/parsing/mask-position-y-computed.html
            (PropertyId::MaskPositionY, "bottom", Some("100%")),
            (PropertyId::MaskPositionY, "top -20%", Some("-20%")),
            (
                PropertyId::MaskPositionY,
                "center, bottom",
                Some("50%, 100%"),
            ),
            (PropertyId::MaskPositionY, "left", None),
            (PropertyId::MaskPositionY, "x-start", None),
            // css-masking/parsing/mask-repeat-computed.html
            (PropertyId::MaskRepeat, "repeat-x", Some("repeat-x")),
            (PropertyId::MaskRepeat, "no-repeat repeat", Some("repeat-y")),
            (PropertyId::MaskRepeat, "space space", Some("space")),
            (
                PropertyId::MaskRepeat,
                "repeat-x, repeat-y",
                Some("repeat-x, repeat-y"),
            ),
            (PropertyId::MaskRepeat, "auto", None),
            (PropertyId::MaskRepeat, "repeat undefined", None),
            // css-masking/parsing/mask-size-computed.html
            (PropertyId::MaskSize, "100%", Some("100% auto")),
            (PropertyId::MaskSize, "cover", Some("cover")),
            (PropertyId::MaskSize, "auto, 100%", Some("auto, 100% auto")),
            (PropertyId::MaskSize, "-1px", None),
            (PropertyId::MaskSize, "1px 2px 3px", None),
            // css-masking/parsing/mask-type-computed.html
            (PropertyId::MaskType, "alpha", Some("alpha")),
            (PropertyId::MaskType, "luminance", Some("luminance")),
            (PropertyId::MaskType, "ALPHA", Some("alpha")),
            (PropertyId::MaskType, "auto", None),
            (PropertyId::MaskType, "alpha, luminance", None),
            // css-images/parsing/object-fit-computed.html
            (PropertyId::ObjectFit, "contain", Some("contain")),
            (PropertyId::ObjectFit, "fill", Some("fill")),
            (
                PropertyId::ObjectFit,
                "cover scale-down",
                Some("cover scale-down"),
            ),
            (
                PropertyId::ObjectFit,
                "contain scale-down",
                Some("scale-down"),
            ),
            (PropertyId::ObjectFit, "auto", None),
            (PropertyId::ObjectFit, "fill scale-down", None),
            (PropertyId::ObjectFit, "contain cover", None),
            // css-images/parsing/object-position-computed.html
            (PropertyId::ObjectPosition, "top", Some("50% 0%")),
            (PropertyId::ObjectPosition, "10% center", Some("10% 50%")),
            (PropertyId::ObjectPosition, "center left", Some("0% 50%")),
            (
                PropertyId::ObjectPosition,
                "center bottom",
                Some("50% 100%"),
            ),
            (
                PropertyId::ObjectPosition,
                "right 30% top 60px",
                Some("70% 60px"),
            ),
            (PropertyId::ObjectPosition, "auto", None),
            (PropertyId::ObjectPosition, "1px 2px 3px", None),
            (PropertyId::ObjectPosition, "left 4px top", None),
        ];
        for &(id, input, expected) in cases {
            assert_eq!(written(id, input).as_deref(), expected, "{:?}: {input}", id);
        }
    }
}
