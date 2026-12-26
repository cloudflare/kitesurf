// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Background, mask, border-image and object-position longhands.
//! Grammars and computed text follow Stylo's servo build: longhands.toml plus
//! values/specified, values/computed and values/generics.

use super::syntax::{ComponentKind, Input};
use super::{parse_part, space_list, ExtCtx, ExtRow, ExtValue, Sep, Syntax, LENGTH_PCT};
use crate::computed::types::LengthPct;
use crate::computed::StylePool;
use crate::properties::PropertyId;
use crate::syntax::tokenizer::unescape_css;
use crate::values::calc::CalcNode;

/// Maximum comma-separated layers in one list value.
const MAX_LAYERS: usize = 64;

static CENTER: Syntax = Syntax::Keywords(&["center"]);
static X_SIDE: Syntax = Syntax::Keywords(&["left", "right"]);
static Y_SIDE: Syntax = Syntax::Keywords(&["top", "bottom"]);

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
static BOX_LIST: Syntax = Syntax::Repeat {
    item: &BOX_KEYWORD,
    sep: Sep::Comma,
    min: 1,
    max: MAX_LAYERS,
};

static CLIP_KEYWORD: Syntax =
    Syntax::Keywords(&["border-box", "padding-box", "content-box", "text"]);
static BACKGROUND_CLIP: Syntax = Syntax::Repeat {
    item: &CLIP_KEYWORD,
    sep: Sep::Comma,
    min: 1,
    max: MAX_LAYERS,
};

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
static BACKGROUND_BLEND_MODE: Syntax = Syntax::Repeat {
    item: &BLEND_KEYWORD,
    sep: Sep::Comma,
    min: 1,
    max: MAX_LAYERS,
};

static ATTACHMENT_KEYWORD: Syntax = Syntax::Keywords(&["scroll", "fixed", "local"]);
static BACKGROUND_ATTACHMENT: Syntax = Syntax::Repeat {
    item: &ATTACHMENT_KEYWORD,
    sep: Sep::Comma,
    min: 1,
    max: MAX_LAYERS,
};

static MASK_IMAGE: Syntax = Syntax::Repeat {
    item: &Syntax::Image,
    sep: Sep::Comma,
    min: 1,
    max: MAX_LAYERS,
};
static MASK_MODE: Syntax = Syntax::Repeat {
    item: &Syntax::Keywords(&["match-source", "alpha", "luminance"]),
    sep: Sep::Comma,
    min: 1,
    max: MAX_LAYERS,
};
static MASK_COMPOSITE: Syntax = Syntax::Repeat {
    item: &Syntax::Keywords(&["add", "subtract", "intersect", "exclude"]),
    sep: Sep::Comma,
    min: 1,
    max: MAX_LAYERS,
};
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
static BORDER_IMAGE_REPEAT: Syntax = Syntax::Custom(border_image_repeat);
static BORDER_IMAGE_SOURCE: Syntax = Syntax::Image;

static BOX_DECORATION_BREAK: Syntax = Syntax::Keywords(&["slice", "clone"]);
static OBJECT_FIT: Syntax = Syntax::Custom(object_fit);

pub static ROWS: &[ExtRow] = &[
    ExtRow {
        id: PropertyId::BackgroundAttachment,
        initial: "scroll",
        syntax: &BACKGROUND_ATTACHMENT,
    },
    ExtRow {
        id: PropertyId::BackgroundBlendMode,
        initial: "normal",
        syntax: &BACKGROUND_BLEND_MODE,
    },
    ExtRow {
        id: PropertyId::BackgroundClip,
        initial: "border-box",
        syntax: &BACKGROUND_CLIP,
    },
    ExtRow {
        id: PropertyId::BackgroundOrigin,
        initial: "padding-box",
        syntax: &BOX_LIST,
    },
    ExtRow {
        id: PropertyId::BackgroundPositionX,
        initial: "0%",
        syntax: &POSITION_X,
    },
    ExtRow {
        id: PropertyId::BackgroundPositionY,
        initial: "0%",
        syntax: &POSITION_Y,
    },
    ExtRow {
        id: PropertyId::BackgroundRepeat,
        initial: "repeat",
        syntax: &REPEAT,
    },
    ExtRow {
        id: PropertyId::BackgroundSize,
        initial: "auto",
        syntax: &SIZE,
    },
    ExtRow {
        id: PropertyId::BorderImageOutset,
        initial: "0",
        syntax: &BORDER_IMAGE_OUTSET,
    },
    ExtRow {
        id: PropertyId::BorderImageRepeat,
        initial: "stretch",
        syntax: &BORDER_IMAGE_REPEAT,
    },
    ExtRow {
        id: PropertyId::BorderImageSlice,
        initial: "100%",
        syntax: &BORDER_IMAGE_SLICE,
    },
    ExtRow {
        id: PropertyId::BorderImageSource,
        initial: "none",
        syntax: &BORDER_IMAGE_SOURCE,
    },
    ExtRow {
        id: PropertyId::BorderImageWidth,
        initial: "1",
        syntax: &BORDER_IMAGE_WIDTH,
    },
    ExtRow {
        id: PropertyId::BoxDecorationBreak,
        initial: "slice",
        syntax: &BOX_DECORATION_BREAK,
    },
    ExtRow {
        id: PropertyId::MaskClip,
        initial: "border-box",
        syntax: &BOX_LIST,
    },
    ExtRow {
        id: PropertyId::MaskComposite,
        initial: "add",
        syntax: &MASK_COMPOSITE,
    },
    ExtRow {
        id: PropertyId::MaskImage,
        initial: "none",
        syntax: &MASK_IMAGE,
    },
    ExtRow {
        id: PropertyId::MaskMode,
        initial: "match-source",
        syntax: &MASK_MODE,
    },
    ExtRow {
        id: PropertyId::MaskOrigin,
        initial: "border-box",
        syntax: &BOX_LIST,
    },
    ExtRow {
        id: PropertyId::MaskPositionX,
        initial: "0%",
        syntax: &POSITION_X,
    },
    ExtRow {
        id: PropertyId::MaskPositionY,
        initial: "0%",
        syntax: &POSITION_Y,
    },
    ExtRow {
        id: PropertyId::MaskRepeat,
        initial: "repeat",
        syntax: &REPEAT,
    },
    ExtRow {
        id: PropertyId::MaskSize,
        initial: "auto",
        syntax: &SIZE,
    },
    ExtRow {
        id: PropertyId::MaskType,
        initial: "luminance",
        syntax: &MASK_TYPE,
    },
    ExtRow {
        id: PropertyId::ObjectFit,
        initial: "fill",
        syntax: &OBJECT_FIT,
    },
    ExtRow {
        id: PropertyId::ObjectPosition,
        initial: "50% 50%",
        syntax: &OBJECT_POSITION,
    },
];

fn try_part(
    syntax: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mark = input.save();
    match parse_part(syntax, input, pool, ctx) {
        Some(value) => Some(value),
        None => {
            input.restore(mark);
            None
        }
    }
}

fn keyword_part(
    syntax: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<&'static str> {
    match try_part(syntax, input, pool, ctx)? {
        ExtValue::Keyword(word) => Some(word),
        _ => None,
    }
}

fn length_pct_part(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<LengthPct> {
    match try_part(&LENGTH_PCT, input, pool, ctx)? {
        ExtValue::LengthPct(value) => Some(value),
        _ => None,
    }
}

fn comma_follows(input: &mut Input<'_>) -> bool {
    if input.peek().map(|c| c.kind()) != Some(ComponentKind::Delim(',')) {
        return false;
    }
    input.next_component().is_some()
}

enum PositionPart {
    Center,
    Length(LengthPct),
    Side(&'static str, Option<LengthPct>),
}

fn is_start(word: &str) -> bool {
    matches!(word, "left" | "top")
}

fn position_part(
    side: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<PositionPart> {
    if keyword_part(&CENTER, input, pool, ctx).is_some() {
        return Some(PositionPart::Center);
    }
    if let Some(value) = length_pct_part(input, pool, ctx) {
        return Some(PositionPart::Length(value));
    }
    let word = keyword_part(side, input, pool, ctx)?;
    let offset = length_pct_part(input, pool, ctx);
    Some(PositionPart::Side(word, offset))
}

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

fn position_value(part: PositionPart, pool: &mut StylePool) -> LengthPct {
    match part {
        PositionPart::Center => LengthPct::Pct(50.0),
        PositionPart::Length(value) => value,
        PositionPart::Side(word, None) => {
            let pct = if is_start(word) { 0.0 } else { 100.0 };
            LengthPct::Pct(pct)
        }
        PositionPart::Side(word, Some(offset)) if is_start(word) => offset,
        PositionPart::Side(_, Some(offset)) => hundred_percent_minus(offset, pool),
    }
}

fn position_component(
    side: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<LengthPct> {
    let part = position_part(side, input, pool, ctx)?;
    Some(position_value(part, pool))
}

fn position_list(
    side: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mut items = Vec::new();
    loop {
        if items.len() >= MAX_LAYERS {
            return None;
        }
        let value = position_component(side, input, pool, ctx)?;
        items.push(ExtValue::LengthPct(value));
        if !comma_follows(input) {
            break;
        }
    }
    Some(ExtValue::List {
        sep: Sep::Comma,
        items: items.into_boxed_slice(),
    })
}

fn position_x(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    position_list(&X_SIDE, input, pool, ctx)
}

fn position_y(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    position_list(&Y_SIDE, input, pool, ctx)
}

fn object_position(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let (x, y) = position_pair(input, pool, ctx)?;
    Some(space_list(vec![
        ExtValue::LengthPct(x),
        ExtValue::LengthPct(y),
    ]))
}

fn component_count(part: &PositionPart) -> usize {
    match part {
        PositionPart::Side(_, Some(_)) => 2,
        _ => 1,
    }
}

fn position_pair(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(LengthPct, LengthPct)> {
    let (x, y) = match position_part(&X_SIDE, input, pool, ctx) {
        Some(PositionPart::Center) => center_first(input, pool, ctx),
        Some(PositionPart::Side(word, offset)) => side_first(word, offset, input, pool, ctx),
        Some(PositionPart::Length(value)) => length_first(value, input, pool, ctx),
        None => y_keyword_first(input, pool, ctx)?,
    };
    if component_count(&x) != component_count(&y) {
        return None;
    }
    Some((position_value(x, pool), position_value(y, pool)))
}

fn center_first(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> (PositionPart, PositionPart) {
    if let Some(y) = position_part(&Y_SIDE, input, pool, ctx) {
        return (PositionPart::Center, y);
    }
    let x = position_part(&X_SIDE, input, pool, ctx).unwrap_or(PositionPart::Center);
    (x, PositionPart::Center)
}

fn side_first(
    word: &'static str,
    offset: Option<LengthPct>,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> (PositionPart, PositionPart) {
    if keyword_part(&CENTER, input, pool, ctx).is_some() {
        return (PositionPart::Side(word, offset), PositionPart::Center);
    }
    if let Some(y_word) = keyword_part(&Y_SIDE, input, pool, ctx) {
        let y_offset = length_pct_part(input, pool, ctx);
        let y = PositionPart::Side(y_word, y_offset);
        return (PositionPart::Side(word, offset), y);
    }
    let y = match offset {
        Some(value) => PositionPart::Length(value),
        None => PositionPart::Center,
    };
    (PositionPart::Side(word, None), y)
}

fn length_first(
    value: LengthPct,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> (PositionPart, PositionPart) {
    if let Some(y_word) = keyword_part(&Y_SIDE, input, pool, ctx) {
        let y = PositionPart::Side(y_word, None);
        return (PositionPart::Length(value), y);
    }
    if let Some(y_value) = length_pct_part(input, pool, ctx) {
        return (PositionPart::Length(value), PositionPart::Length(y_value));
    }
    let _ = keyword_part(&CENTER, input, pool, ctx);
    (PositionPart::Length(value), PositionPart::Center)
}

fn y_keyword_first(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(PositionPart, PositionPart)> {
    let y_word = keyword_part(&Y_SIDE, input, pool, ctx)?;
    let mark = input.save();
    if let Some((y_offset, x)) = x_after_y_keyword(input, pool, ctx) {
        return Some((x, PositionPart::Side(y_word, y_offset)));
    }
    input.restore(mark);
    Some((PositionPart::Center, PositionPart::Side(y_word, None)))
}

fn x_after_y_keyword(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(Option<LengthPct>, PositionPart)> {
    let y_offset = length_pct_part(input, pool, ctx);
    if let Some(x_word) = keyword_part(&X_SIDE, input, pool, ctx) {
        let x_offset = length_pct_part(input, pool, ctx);
        let x = PositionPart::Side(x_word, x_offset);
        return Some((y_offset, x));
    }
    keyword_part(&CENTER, input, pool, ctx)?;
    Some((y_offset, PositionPart::Center))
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
    let mut items = Vec::new();
    loop {
        if items.len() >= MAX_LAYERS {
            return None;
        }
        items.push(size_item(input, pool, ctx)?);
        if !comma_follows(input) {
            break;
        }
    }
    if items.len() == 1 {
        return items.pop();
    }
    Some(ExtValue::List {
        sep: Sep::Comma,
        items: items.into_boxed_slice(),
    })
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
    if horizontal == "repeat" && vertical == "no-repeat" {
        return Some(ExtValue::Keyword("repeat-x"));
    }
    if horizontal == "no-repeat" && vertical == "repeat" {
        return Some(ExtValue::Keyword("repeat-y"));
    }
    if horizontal == vertical {
        return Some(ExtValue::Keyword(horizontal));
    }
    Some(space_list(vec![
        ExtValue::Keyword(horizontal),
        ExtValue::Keyword(vertical),
    ]))
}

fn background_repeat(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mut items = Vec::new();
    loop {
        if items.len() >= MAX_LAYERS {
            return None;
        }
        items.push(repeat_item(input, pool, ctx)?);
        if !comma_follows(input) {
            break;
        }
    }
    if items.len() == 1 {
        return items.pop();
    }
    Some(ExtValue::List {
        sep: Sep::Comma,
        items: items.into_boxed_slice(),
    })
}

fn border_image_repeat(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let first = keyword_part(&BORDER_IMAGE_REPEAT_KEYWORD, input, pool, ctx)?;
    let second = keyword_part(&BORDER_IMAGE_REPEAT_KEYWORD, input, pool, ctx).unwrap_or(first);
    if first == second {
        return Some(ExtValue::Keyword(first));
    }
    Some(space_list(vec![
        ExtValue::Keyword(first),
        ExtValue::Keyword(second),
    ]))
}

fn parse_rect(
    side: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<Vec<ExtValue>> {
    let first = parse_part(side, input, pool, ctx)?;
    let second = try_part(side, input, pool, ctx);
    let third = if second.is_some() {
        try_part(side, input, pool, ctx)
    } else {
        None
    };
    let fourth = if third.is_some() {
        try_part(side, input, pool, ctx)
    } else {
        None
    };
    let sides = expand_rect(first, second, third, fourth);
    shorten_rect(sides)
}

fn expand_rect(
    first: ExtValue,
    second: Option<ExtValue>,
    third: Option<ExtValue>,
    fourth: Option<ExtValue>,
) -> Vec<ExtValue> {
    match (second, third, fourth) {
        (Some(b), Some(c), Some(d)) => vec![first, b, c, d],
        (Some(b), Some(c), None) => vec![first, b.clone(), c, b],
        (Some(b), None, _) => vec![first.clone(), b.clone(), first, b],
        (None, _, _) => vec![first.clone(), first.clone(), first.clone(), first],
    }
}

fn shorten_rect(sides: Vec<ExtValue>) -> Option<Vec<ExtValue>> {
    let [a, b, c, d]: [ExtValue; 4] = sides.try_into().ok()?;
    let same_vertical = a == c;
    let same_horizontal = b == d;
    if same_vertical && same_horizontal && a == b {
        return Some(vec![a]);
    }
    if same_vertical && same_horizontal {
        return Some(vec![a, b]);
    }
    if same_horizontal {
        return Some(vec![a, b, c]);
    }
    Some(vec![a, b, c, d])
}

fn border_image_outset(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let items = parse_rect(&LENGTH_OR_NUMBER, input, pool, ctx)?;
    Some(space_list(items))
}

fn border_image_width(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let items = parse_rect(&WIDTH_SIDE, input, pool, ctx)?;
    Some(space_list(items))
}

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

fn object_fit(input: &mut Input<'_>, _pool: &mut StylePool, _ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let mut fit: Option<&'static str> = None;
    let mut scale_down = false;
    while let Some(component) = input.peek() {
        if component.kind() != ComponentKind::Ident {
            break;
        }
        let component = input.next_component()?;
        let ident = unescape_css(component.text());
        let word = ident.as_ref();
        if word.eq_ignore_ascii_case("scale-down") && !scale_down {
            scale_down = true;
        } else if fit.is_none() && !scale_down && word.eq_ignore_ascii_case("fill") {
            fit = Some("fill");
        } else if fit.is_none() && !scale_down && word.eq_ignore_ascii_case("none") {
            fit = Some("none");
        } else if fit.is_none() && word.eq_ignore_ascii_case("contain") {
            fit = Some("contain");
        } else if fit.is_none() && word.eq_ignore_ascii_case("cover") {
            fit = Some("cover");
        } else {
            return None;
        }
    }
    match (fit, scale_down) {
        (Some(word), false) => Some(ExtValue::Keyword(word)),
        (Some("cover"), true) => Some(space_list(vec![
            ExtValue::Keyword("cover"),
            ExtValue::Keyword("scale-down"),
        ])),
        (Some("contain") | None, true) => Some(ExtValue::Keyword("scale-down")),
        _ => None,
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
