// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text family: text decoration, emphasis, box edge, ruby and bidi longhands.

use super::syntax::{
    find_ci, next_ident, pair_dedup, rows, space_repeat, try_part, ComponentKind, ExtCtx,
    FlagOutput, FlagSpec, Input, Syntax,
};
use super::{
    space_list, ExtRow, ExtValue, Sep, AUTO, COLOR, LENGTH_PCT, NONE, NONE_ALL, NORMAL,
    NUMBER_NON_NEGATIVE, STR,
};
use crate::computed::{StylePool, WritingMode};

static ALTERNATE: Syntax = Syntax::Keywords(&["alternate"]);
static OVERSCROLL_BEHAVIOR: Syntax = Syntax::Keywords(&["auto", "contain", "none"]);
static OVER_UNDER: Syntax = Syntax::Keywords(&["over", "under"]);
// Stylo TextAutospace bitflags: mixed keywords in any order, serialized in
// flag order, with insert and replace mutually exclusive.
static TEXT_AUTOSPACE: FlagSpec = FlagSpec::new(
    &[
        "ideograph-alpha",
        "ideograph-numeric",
        "punctuation",
        "insert",
        "replace",
    ],
    FlagOutput::SpaceList,
)
.groups(&[0b11000]);
// Stylo TextEmphasisPosition: exactly one of over or under, optional left;
// right is removed because it is the default horizontal side.
static TEXT_EMPHASIS_POSITION: FlagSpec =
    FlagSpec::new(&["over", "under", "left", "right"], FlagOutput::SpaceList)
        .groups(&[0b0011, 0b1100])
        .required(0b0011)
        .keep(0b0111);
// Stylo TextUnderlinePosition bitflags: at most one of from-font or under and
// at most one of left or right, serialized in flag order.
static TEXT_UNDERLINE_POSITION: FlagSpec = FlagSpec::new(
    &["from-font", "under", "left", "right"],
    FlagOutput::SpaceList,
)
.groups(&[0b0011, 0b1100]);
// Stylo NumberOrAuto<Integer>: positive integer first, then auto.
static HYPHENATE_LIMIT_INTEGER: Syntax = Syntax::Integer {
    min: 1,
    max: i32::MAX,
};
static HYPHENATE_LIMIT: Syntax = Syntax::OneOf(&[AUTO, HYPHENATE_LIMIT_INTEGER]);
// Stylo ToCss for GenericHyphenateLimitChars: drop pre and post when they
// are auto, and drop post when it equals pre.
fn hyphenate_limit_chars(value: ExtValue) -> Option<ExtValue> {
    let items = match value {
        ExtValue::List { items, .. } => items,
        _ => return None,
    };
    let auto = ExtValue::Keyword("auto");
    let total = items.first()?.clone();
    let pre = items.get(1).cloned().unwrap_or_else(|| auto.clone());
    let post = items.get(2).cloned().unwrap_or_else(|| pre.clone());
    if pre == auto && post == pre {
        return Some(total);
    }
    let push_post = post != pre;
    let mut out = vec![total, pre];
    if push_post {
        out.push(post);
    }
    Some(space_list(out))
}
static HYPHENATE_LIMIT_LIST: Syntax = space_repeat(&HYPHENATE_LIMIT, 3);
static HYPHENATE_LIMIT_CHARS: Syntax = Syntax::Map(&HYPHENATE_LIMIT_LIST, hyphenate_limit_chars);

// Stylo RubyPosition: alternate, alternate under, over or under.
fn ruby_position_value(value: ExtValue) -> Option<ExtValue> {
    let (over, alternate) = match &value {
        ExtValue::Keyword("alternate") => (true, true),
        ExtValue::List { items, .. } => match items.as_ref() {
            [ExtValue::Keyword(first), ExtValue::Keyword(second)] => match (*first, *second) {
                ("alternate", "over") | ("over", "alternate") => (true, true),
                ("alternate", "under") | ("under", "alternate") => (false, true),
                _ => return None,
            },
            [ExtValue::Keyword("over")] => (true, false),
            [ExtValue::Keyword("under")] => (false, false),
            _ => return None,
        },
        _ => return None,
    };
    Some(ExtValue::Keyword(match (over, alternate) {
        (true, true) => "alternate",
        (false, true) => "alternate under",
        (true, false) => "over",
        (false, false) => "under",
    }))
}
static RUBY_POSITION: Syntax = Syntax::Map(
    &Syntax::OneOf(&[
        Syntax::Seq(Sep::Space, &[ALTERNATE, OVER_UNDER]),
        Syntax::Seq(Sep::Space, &[OVER_UNDER, Syntax::Opt(&ALTERNATE)]),
        ALTERNATE,
    ]),
    ruby_position_value,
);

// Stylo GenericTextDecorationInset ToCss: one endpoint when both are equal.
// The percentage pref is off in the servo build, so endpoints are lengths only.
static TEXT_DECORATION_INSET: Syntax = Syntax::OneOf(&[AUTO, Syntax::PairDedup(&LENGTH_PCT)]);

// TextOverflow takes one side: clip, ellipsis or a string.
static TEXT_OVERFLOW: Syntax = Syntax::OneOf(&[STR, Syntax::Keywords(&["clip", "ellipsis"])]);

// Stylo TextTransform bitflags; none and math-auto are the single keywords.
static TEXT_TRANSFORM: FlagSpec = FlagSpec::new(
    &[
        "capitalize",
        "uppercase",
        "lowercase",
        "full-width",
        "full-size-kana",
    ],
    FlagOutput::SpaceList,
)
.groups(&[0b00111]);
static TEXT_TRANSFORM_SYNTAX: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["none", "math-auto"]),
    Syntax::FlagSet(&TEXT_TRANSFORM),
]);
static TEXT_BOX_OVER: Syntax = Syntax::Keywords(&["text", "cap", "ex"]);
static TEXT_BOX_UNDER: Syntax = Syntax::Keywords(&["text", "alphabetic"]);

/// TextBoxEdge: only `text` may stand alone; the under edge defaults to alphabetic.
fn text_box_edge_value(value: ExtValue) -> Option<ExtValue> {
    let items = match value {
        ExtValue::List { items, .. } => items,
        _ => return None,
    };
    let (over, under) = match items.as_ref() {
        [ExtValue::Keyword(over)] => {
            return (*over == "text").then_some(ExtValue::Keyword(over));
        }
        [ExtValue::Keyword(over), ExtValue::Keyword(under)] => (*over, *under),
        _ => return None,
    };
    Some(pair_dedup(
        ExtValue::Keyword(over),
        Some(ExtValue::Keyword(under)),
    ))
}
static TEXT_BOX_EDGE: Syntax = Syntax::OneOf(&[
    AUTO,
    Syntax::Map(
        &Syntax::Seq(Sep::Space, &[TEXT_BOX_OVER, Syntax::Opt(&TEXT_BOX_UNDER)]),
        text_box_edge_value,
    ),
]);

const EMPHASIS_FILLS: &[&str] = &["filled", "open"];
const EMPHASIS_SHAPES: &[&str] = &["dot", "circle", "double-circle", "triangle", "sesame"];

/// Parse text-emphasis-style keywords; the default shape follows the element's
/// computed writing mode, as Stylo computes it.
fn emphasis_style(
    input: &mut Input<'_>,
    _pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mut fill: Option<&'static str> = None;
    let mut shape: Option<&'static str> = None;
    while let Some(component) = input.peek() {
        if component.kind() != ComponentKind::Ident {
            break;
        }
        let mark = input.save();
        let ident = next_ident(input)?;
        if let Some(word) = find_ci(EMPHASIS_FILLS, &ident) {
            if fill.replace(word).is_some() {
                return None;
            }
        } else if let Some(word) = find_ci(EMPHASIS_SHAPES, &ident) {
            if shape.replace(word).is_some() {
                return None;
            }
        } else {
            input.restore(mark);
            break;
        }
    }
    if fill.is_none() && shape.is_none() {
        return None;
    }
    let default_shape = if matches!(ctx.writing_mode, WritingMode::HorizontalTb) {
        "circle"
    } else {
        "sesame"
    };
    let shape = shape.unwrap_or(default_shape);
    if fill == Some("open") {
        return Some(space_list(vec![
            ExtValue::Keyword("open"),
            ExtValue::Keyword(shape),
        ]));
    }
    Some(ExtValue::Keyword(shape))
}
static EMPHASIS_STYLE_SYNTAX: Syntax = Syntax::OneOf(&[NONE, STR, Syntax::Custom(emphasis_style)]);

/// `baseline-shift` keywords; `baseline` computes to the initial zero length.
static BASELINE_SHIFT_KEYWORDS: &[(&str, ExtValue)] = &[
    ("baseline", ExtValue::Px(0.0)),
    ("sub", ExtValue::Keyword("sub")),
    ("super", ExtValue::Keyword("super")),
];
static VERTICAL_ALIGN_KEYWORDS: &[&str] = &[
    "baseline",
    "sub",
    "super",
    "text-top",
    "text-bottom",
    "middle",
    "top",
    "bottom",
    "-webkit-baseline-middle",
];

static INITIAL_LETTER_SINK: Syntax = Syntax::Keywords(&["drop", "raise"]);
static INITIAL_LETTER_INTEGER: Syntax = Syntax::Integer {
    min: 1,
    max: i32::MAX,
};
static INITIAL_LETTER: Syntax = Syntax::OneOf(&[NORMAL, Syntax::Custom(parse_initial_letter)]);

fn initial_letter_size(inp: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<f32> {
    let literal = inp.peek()?.kind() == ComponentKind::Number;
    let ExtValue::Number(size) = try_part(&NUMBER_NON_NEGATIVE, inp, pool, ctx)? else {
        return None;
    };
    if literal && size < 1.0 {
        return None;
    }
    Some(size)
}

fn initial_letter_sink(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    match try_part(&INITIAL_LETTER_SINK, inp, pool, ctx)? {
        ExtValue::Keyword(word) => Some(ExtValue::Keyword(word)),
        _ => None,
    }
}

fn parse_initial_letter(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let sink = initial_letter_sink(inp, pool, ctx);
    let size = initial_letter_size(inp, pool, ctx)?;
    let second = match sink {
        Some(sink) => Some(sink),
        None => initial_letter_sink(inp, pool, ctx)
            .or_else(|| try_part(&INITIAL_LETTER_INTEGER, inp, pool, ctx)),
    };
    if size <= 0.0 {
        return Some(ExtValue::Keyword("normal"));
    }
    let mut items = vec![ExtValue::Number(size)];
    if let Some(second) = second {
        items.push(second);
    }
    Some(space_list(items))
}

pub static ROWS: &[ExtRow] = rows! {
    BaselineShift => "0px", Syntax::OneOf(&[
        Syntax::MapTable(BASELINE_SHIFT_KEYWORDS),
        super::svg::LENGTH_PCT_OR_NUMBER,
    ]);
    InitialLetter => "normal", INITIAL_LETTER;
    VerticalAlign => "baseline", Syntax::OneOf(&[
        Syntax::Keywords(VERTICAL_ALIGN_KEYWORDS),
        LENGTH_PCT,
    ]);
    TextEmphasisStyle => "none", EMPHASIS_STYLE_SYNTAX;
    TextBoxEdge => "auto", TEXT_BOX_EDGE;
    TextBoxTrim => "none", Syntax::Keywords(&["none", "trim-start", "trim-end", "trim-both"]);
    TextDecorationStyle => "solid", Syntax::Keywords(&["solid", "double", "dotted", "dashed", "wavy"]);
    TextSpacingTrim => "normal", Syntax::Keywords(&["normal", "space-all", "trim-start", "space-first"]);
    ContentVisibility => "visible", Syntax::Keywords(&["visible", "auto", "hidden"]);
    RubyOverhang => "auto", Syntax::MapTable(&[
        ("auto", ExtValue::Keyword("auto")),
        ("spaces", ExtValue::Keyword("spaces")),
        ("none", ExtValue::Keyword("spaces")),
    ]);
    OverscrollBehaviorBlock => "auto", OVERSCROLL_BEHAVIOR;
    OverscrollBehaviorInline => "auto", OVERSCROLL_BEHAVIOR;
    ListStylePosition => "outside", Syntax::Keywords(&["outside", "inside"]);
    TextDecorationThickness => "auto", Syntax::OneOf(&[
        Syntax::Keywords(&["auto", "from-font"]),
        LENGTH_PCT,
    ]);
    TextTransform => "none", TEXT_TRANSFORM_SYNTAX;
    WebkitTextFillColor => "currentcolor", COLOR;
    WebkitTextSecurity => "none", Syntax::Keywords(&["none", "circle", "disc", "square"]);
    HyphenateCharacter => "auto", Syntax::OneOf(&[AUTO, STR]);
    HyphenateLimitChars => "auto", HYPHENATE_LIMIT_CHARS;
    RubyAlign => "space-around", Syntax::Keywords(&["space-around", "start", "center", "space-between"]);
    RubyPosition => "over", RUBY_POSITION;
    TextAlignAll => "start", Syntax::Keywords(&[
        "start", "end", "left", "right", "center", "justify", "match-parent",
    ]);
    TextAutospace => "normal", Syntax::OneOf(&[
        Syntax::Keywords(&["normal", "auto", "no-autospace"]),
        Syntax::FlagSet(&TEXT_AUTOSPACE),
    ]);
    TextCombineUpright => "none", NONE_ALL;
    TextDecorationInset => "0px", TEXT_DECORATION_INSET;
    TextDecorationSkipInk => "auto", Syntax::Keywords(&["auto", "none", "all"]);
    TextEmphasisColor => "currentcolor", COLOR;
    TextEmphasisPosition => "auto", Syntax::OneOf(&[
        AUTO,
        Syntax::FlagSet(&TEXT_EMPHASIS_POSITION),
    ]);
    TextGroupAlign => "none", Syntax::Keywords(&["none", "start", "end", "left", "right", "center"]);
    TextJustify => "auto", Syntax::OneOf(&[
        Syntax::Alias(&[("distribute", "inter-character")]),
        Syntax::Keywords(&["auto", "none", "inter-word", "inter-character"]),
    ]);
    TextOverflow => "clip", TEXT_OVERFLOW;
    TextRendering => "auto", Syntax::Keywords(&[
        "auto", "optimizespeed", "optimizelegibility", "geometricprecision",
    ]);
    TextUnderlineOffset => "auto", Syntax::OneOf(&[AUTO, LENGTH_PCT]);
    TextUnderlinePosition => "auto", Syntax::OneOf(&[
        AUTO,
        Syntax::FlagSet(&TEXT_UNDERLINE_POSITION),
    ]);
    UnicodeBidi => "normal", Syntax::OneOf(&[
        Syntax::Keywords(&[
            "normal", "embed", "isolate", "bidi-override", "isolate-override", "plaintext",
        ]),
        Syntax::Alias(&[
            ("-webkit-isolate", "isolate"),
            ("-webkit-isolate-override", "isolate-override"),
            ("-webkit-plaintext", "plaintext"),
        ]),
    ]);
};
#[cfg(test)]
mod tests;
