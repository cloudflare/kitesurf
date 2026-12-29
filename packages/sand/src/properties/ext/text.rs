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
    RubyPosition => "alternate", RUBY_POSITION;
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
mod tests {
    use super::ROWS;
    use crate::properties::ext::check_id_cases;
    use crate::properties::PropertyId;

    // Expected texts are Stylo's computed values.
    #[test]
    fn property_values_match_stylo() {
        let cases: &[(PropertyId, &str, Option<&str>)] = &[
            (
                PropertyId::WebkitTextFillColor,
                "currentcolor",
                Some("currentcolor"),
            ),
            (
                PropertyId::WebkitTextFillColor,
                "red",
                Some("rgb(255, 0, 0)"),
            ),
            (
                PropertyId::WebkitTextFillColor,
                "#00ff00",
                Some("rgb(0, 255, 0)"),
            ),
            (PropertyId::WebkitTextFillColor, "1px", None),
            (PropertyId::WebkitTextFillColor, "none", None),
            (PropertyId::WebkitTextSecurity, "none", Some("none")),
            (PropertyId::WebkitTextSecurity, "circle", Some("circle")),
            (PropertyId::WebkitTextSecurity, "square", Some("square")),
            (PropertyId::WebkitTextSecurity, "hidden", None),
            (PropertyId::WebkitTextSecurity, "1px", None),
            (PropertyId::HyphenateCharacter, "auto", Some("auto")),
            (PropertyId::HyphenateCharacter, "\"=\"", Some("\"=\"")),
            (PropertyId::HyphenateCharacter, "\"\"", Some("\"\"")),
            (
                PropertyId::HyphenateCharacter,
                "\"\\1400\"",
                Some("\"\u{1400}\""),
            ),
            (PropertyId::HyphenateCharacter, "1px", None),
            (PropertyId::HyphenateCharacter, "normal", None),
            (PropertyId::HyphenateLimitChars, "5", Some("5")),
            (PropertyId::HyphenateLimitChars, "5 2", Some("5 2")),
            (PropertyId::HyphenateLimitChars, "5 2 2", Some("5 2")),
            (PropertyId::HyphenateLimitChars, "auto 2", Some("auto 2")),
            (
                PropertyId::HyphenateLimitChars,
                "auto 2 auto",
                Some("auto 2 auto"),
            ),
            (
                PropertyId::HyphenateLimitChars,
                "auto auto 2",
                Some("auto auto 2"),
            ),
            (
                PropertyId::HyphenateLimitChars,
                "5 2 calc(3.1)",
                Some("5 2 3"),
            ),
            (PropertyId::HyphenateLimitChars, "-1", None),
            (PropertyId::HyphenateLimitChars, "0", None),
            (PropertyId::HyphenateLimitChars, "5 0", None),
            (PropertyId::HyphenateLimitChars, "1.2", None),
            (PropertyId::HyphenateLimitChars, "normal", None),
            (PropertyId::HyphenateLimitChars, "1 2 3 4", None),
            (PropertyId::RubyAlign, "space-around", Some("space-around")),
            (PropertyId::RubyAlign, "start", Some("start")),
            (PropertyId::RubyAlign, "center", Some("center")),
            (
                PropertyId::RubyAlign,
                "space-between",
                Some("space-between"),
            ),
            (PropertyId::RubyAlign, "auto", None),
            (PropertyId::RubyAlign, "left", None),
            (PropertyId::RubyPosition, "alternate", Some("alternate")),
            (PropertyId::RubyPosition, "over", Some("over")),
            (PropertyId::RubyPosition, "under", Some("under")),
            (
                PropertyId::RubyPosition,
                "alternate under",
                Some("alternate under"),
            ),
            (
                PropertyId::RubyPosition,
                "over alternate",
                Some("alternate"),
            ),
            (
                PropertyId::RubyPosition,
                "under alternate",
                Some("alternate under"),
            ),
            (PropertyId::RubyPosition, "auto", None),
            (PropertyId::RubyPosition, "over under", None),
            (PropertyId::RubyOverhang, "auto", Some("auto")),
            (PropertyId::RubyOverhang, "spaces", Some("spaces")),
            (PropertyId::RubyOverhang, "none", Some("spaces")),
            (PropertyId::RubyOverhang, "simple", None),
            (PropertyId::TextAlignAll, "start", Some("start")),
            (PropertyId::TextAlignAll, "center", Some("center")),
            (PropertyId::TextAlignAll, "justify", Some("justify")),
            (
                PropertyId::TextAlignAll,
                "match-parent",
                Some("match-parent"),
            ),
            (PropertyId::TextAlignAll, "auto", None),
            (PropertyId::TextAlignAll, "10px", None),
            (PropertyId::TextAutospace, "normal", Some("normal")),
            (PropertyId::TextAutospace, "auto", Some("auto")),
            (
                PropertyId::TextAutospace,
                "no-autospace",
                Some("no-autospace"),
            ),
            (
                PropertyId::TextAutospace,
                "punctuation ideograph-alpha",
                Some("ideograph-alpha punctuation"),
            ),
            (
                PropertyId::TextAutospace,
                "insert ideograph-alpha",
                Some("ideograph-alpha insert"),
            ),
            (
                PropertyId::TextAutospace,
                "punctuation insert",
                Some("punctuation insert"),
            ),
            (
                PropertyId::TextAutospace,
                "ideograph-alpha ideograph-numeric replace",
                Some("ideograph-alpha ideograph-numeric replace"),
            ),
            (PropertyId::TextAutospace, "insert punctuation normal", None),
            (PropertyId::TextAutospace, "punctuation punctuation", None),
            (PropertyId::TextAutospace, "insert replace", None),
            (PropertyId::TextBoxEdge, "auto", Some("auto")),
            (PropertyId::TextBoxEdge, "text", Some("text")),
            (PropertyId::TextBoxEdge, "TEXT", Some("text")),
            (
                PropertyId::TextBoxEdge,
                "text alphabetic",
                Some("text alphabetic"),
            ),
            (PropertyId::TextBoxEdge, "text text", Some("text")),
            (
                PropertyId::TextBoxEdge,
                "cap alphabetic",
                Some("cap alphabetic"),
            ),
            (PropertyId::TextBoxEdge, "ex text", Some("ex text")),
            (PropertyId::TextBoxEdge, "ex ex", None),
            (PropertyId::TextBoxEdge, "cap", None),
            (PropertyId::TextBoxEdge, "ex", None),
            (PropertyId::TextBoxEdge, "alphabetic", None),
            (PropertyId::TextBoxEdge, "ideographic", None),
            (PropertyId::TextBoxEdge, "text ideographic", None),
            (PropertyId::TextBoxEdge, "auto text", None),
            (PropertyId::TextBoxEdge, "text alphabetic extra", None),
            (PropertyId::TextCombineUpright, "none", Some("none")),
            (PropertyId::TextCombineUpright, "all", Some("all")),
            (PropertyId::TextCombineUpright, "ALL", Some("all")),
            (PropertyId::TextCombineUpright, "digits 2", None),
            (PropertyId::TextCombineUpright, "auto", None),
            (PropertyId::TextDecorationInset, "auto", Some("auto")),
            (PropertyId::TextDecorationInset, "0px", Some("0px")),
            (PropertyId::TextDecorationInset, "1px 2px", Some("1px 2px")),
            (PropertyId::TextDecorationInset, "0.5em", Some("8px")),
            (PropertyId::TextDecorationInset, "1px 1px", Some("1px")),
            (PropertyId::TextDecorationInset, "10%", Some("10%")),
            (
                PropertyId::TextDecorationInset,
                "calc(1px + 5%)",
                Some("calc(5% + 1px)"),
            ),
            (PropertyId::TextDecorationInset, "10px 5%", Some("10px 5%")),
            (PropertyId::TextDecorationInset, "1px 2px 3px", None),
            (PropertyId::TextDecorationSkipInk, "auto", Some("auto")),
            (PropertyId::TextDecorationSkipInk, "none", Some("none")),
            (PropertyId::TextDecorationSkipInk, "all", Some("all")),
            (PropertyId::TextDecorationSkipInk, "hidden", None),
            (PropertyId::TextDecorationSkipInk, "1px", None),
            (
                PropertyId::TextEmphasisColor,
                "currentcolor",
                Some("currentcolor"),
            ),
            (PropertyId::TextEmphasisColor, "red", Some("rgb(255, 0, 0)")),
            (
                PropertyId::TextEmphasisColor,
                "#00ff00",
                Some("rgb(0, 255, 0)"),
            ),
            (PropertyId::TextEmphasisColor, "1px", None),
            (PropertyId::TextEmphasisColor, "none", None),
            (PropertyId::TextEmphasisPosition, "auto", Some("auto")),
            (PropertyId::TextEmphasisPosition, "over", Some("over")),
            (
                PropertyId::TextEmphasisPosition,
                "under left",
                Some("under left"),
            ),
            (PropertyId::TextEmphasisPosition, "over right", Some("over")),
            (
                PropertyId::TextEmphasisPosition,
                "right under",
                Some("under"),
            ),
            (PropertyId::TextEmphasisPosition, "left", None),
            (PropertyId::TextEmphasisPosition, "over under", None),
            (PropertyId::TextEmphasisStyle, "none", Some("none")),
            (PropertyId::TextEmphasisStyle, "filled", Some("circle")),
            (PropertyId::TextEmphasisStyle, "open", Some("open circle")),
            (PropertyId::TextEmphasisStyle, "dot", Some("dot")),
            (PropertyId::TextEmphasisStyle, "filled dot", Some("dot")),
            (PropertyId::TextEmphasisStyle, "open dot", Some("open dot")),
            (PropertyId::TextEmphasisStyle, "circle", Some("circle")),
            (
                PropertyId::TextEmphasisStyle,
                "double-circle",
                Some("double-circle"),
            ),
            (PropertyId::TextEmphasisStyle, "triangle", Some("triangle")),
            (PropertyId::TextEmphasisStyle, "sesame", Some("sesame")),
            (
                PropertyId::TextEmphasisStyle,
                "open sesame",
                Some("open sesame"),
            ),
            (PropertyId::TextEmphasisStyle, "'*'", Some("\"*\"")),
            (PropertyId::TextEmphasisStyle, "filled open", None),
            (PropertyId::TextEmphasisStyle, "dot circle", None),
            (PropertyId::TextEmphasisStyle, "filled filled", None),
            (PropertyId::TextEmphasisStyle, "open circle extra", None),
            (PropertyId::TextEmphasisStyle, "auto", None),
            (PropertyId::TextGroupAlign, "none", Some("none")),
            (PropertyId::TextGroupAlign, "start", Some("start")),
            (PropertyId::TextGroupAlign, "center", Some("center")),
            (PropertyId::TextGroupAlign, "end", Some("end")),
            (PropertyId::TextGroupAlign, "auto", None),
            (PropertyId::TextGroupAlign, "justify", None),
            (PropertyId::TextJustify, "auto", Some("auto")),
            (PropertyId::TextJustify, "none", Some("none")),
            (PropertyId::TextJustify, "inter-word", Some("inter-word")),
            (
                PropertyId::TextJustify,
                "distribute",
                Some("inter-character"),
            ),
            (
                PropertyId::TextJustify,
                "inter-character",
                Some("inter-character"),
            ),
            (PropertyId::TextJustify, "space-between", None),
            (PropertyId::TextJustify, "1px", None),
            (PropertyId::TextOverflow, "clip", Some("clip")),
            (PropertyId::TextOverflow, "ellipsis", Some("ellipsis")),
            (PropertyId::TextOverflow, "\"\"", Some("\"\"")),
            (
                PropertyId::TextOverflow,
                "\"marker string\"",
                Some("\"marker string\""),
            ),
            (PropertyId::TextOverflow, "clip ellipsis", None),
            (PropertyId::TextOverflow, "ellipsis clip", None),
            (PropertyId::TextOverflow, "auto", None),
            (PropertyId::TextOverflow, "none", None),
            (PropertyId::TextRendering, "auto", Some("auto")),
            (
                PropertyId::TextRendering,
                "optimizespeed",
                Some("optimizespeed"),
            ),
            (
                PropertyId::TextRendering,
                "optimizelegibility",
                Some("optimizelegibility"),
            ),
            (
                PropertyId::TextRendering,
                "geometricprecision",
                Some("geometricprecision"),
            ),
            (PropertyId::TextRendering, "high-quality", None),
            (PropertyId::TextRendering, "1px", None),
            (PropertyId::TextUnderlineOffset, "auto", Some("auto")),
            (PropertyId::TextUnderlineOffset, "4px", Some("4px")),
            (PropertyId::TextUnderlineOffset, "-10px", Some("-10px")),
            (PropertyId::TextUnderlineOffset, "5%", Some("5%")),
            (
                PropertyId::TextUnderlineOffset,
                "calc(1em + 4px)",
                Some("20px"),
            ),
            (PropertyId::TextUnderlineOffset, "normal", None),
            (PropertyId::TextUnderlineOffset, "10", None),
            (PropertyId::TextUnderlinePosition, "auto", Some("auto")),
            (PropertyId::TextUnderlinePosition, "under", Some("under")),
            (PropertyId::TextUnderlinePosition, "left", Some("left")),
            (
                PropertyId::TextUnderlinePosition,
                "right under",
                Some("under right"),
            ),
            (
                PropertyId::TextUnderlinePosition,
                "from-font left",
                Some("from-font left"),
            ),
            (PropertyId::TextUnderlinePosition, "from-font under", None),
            (PropertyId::TextUnderlinePosition, "left right", None),
            (PropertyId::VerticalAlign, "baseline", Some("baseline")),
            (PropertyId::VerticalAlign, "middle", Some("middle")),
            (PropertyId::VerticalAlign, "5px", Some("5px")),
            (PropertyId::VerticalAlign, "10%", Some("10%")),
            (PropertyId::VerticalAlign, "0", Some("0px")),
            (PropertyId::VerticalAlign, "calc(1px + 2px)", Some("3px")),
            (PropertyId::VerticalAlign, "1em", Some("16px")),
            (
                PropertyId::VerticalAlign,
                "-webkit-baseline-middle",
                Some("-webkit-baseline-middle"),
            ),
            (PropertyId::VerticalAlign, "first baseline", None),
            (PropertyId::VerticalAlign, "first", None),
            (PropertyId::VerticalAlign, "central", None),
            (PropertyId::VerticalAlign, "middle 0", None),
            (PropertyId::VerticalAlign, "auto", None),
            (PropertyId::UnicodeBidi, "normal", Some("normal")),
            (PropertyId::UnicodeBidi, "embed", Some("embed")),
            (PropertyId::UnicodeBidi, "-webkit-isolate", Some("isolate")),
            (
                PropertyId::UnicodeBidi,
                "-webkit-isolate-override",
                Some("isolate-override"),
            ),
            (
                PropertyId::UnicodeBidi,
                "-webkit-plaintext",
                Some("plaintext"),
            ),
            (PropertyId::BaselineShift, "center", None),
            (PropertyId::BaselineShift, "baseline", Some("0px")),
            (PropertyId::BaselineShift, "sub", Some("sub")),
            (PropertyId::BaselineShift, "super", Some("super")),
            (PropertyId::BaselineShift, "top", None),
            (PropertyId::BaselineShift, "1", Some("1px")),
            (PropertyId::BaselineShift, "-1", Some("-1px")),
            (PropertyId::BaselineShift, "calc(1 + 1)", Some("calc(2px)")),
            (PropertyId::BaselineShift, "calc(1 + 1%)", None),
            (
                PropertyId::UnicodeBidi,
                "bidi-override",
                Some("bidi-override"),
            ),
            (
                PropertyId::UnicodeBidi,
                "isolate-override",
                Some("isolate-override"),
            ),
            (PropertyId::UnicodeBidi, "plaintext", Some("plaintext")),
            (PropertyId::UnicodeBidi, "auto", None),
            (PropertyId::UnicodeBidi, "1px", None),
        ];
        check_id_cases(ROWS, cases);
    }

    #[test]
    fn emphasis_style_default_shape_follows_writing_mode() {
        use crate::computed::WritingMode;
        use crate::properties::ext::{named_row, render_text_mode};
        let row = named_row(ROWS, "text-emphasis-style");
        let cases: &[(&str, Option<&str>)] = &[
            ("filled", Some("sesame")),
            ("open", Some("open sesame")),
            ("filled circle", Some("circle")),
            ("filled dot", Some("dot")),
            ("open circle", Some("open circle")),
            ("dot", Some("dot")),
            ("none", Some("none")),
            ("\"*\"", Some("\"*\"")),
        ];
        for &(input, expected) in cases {
            assert_eq!(
                render_text_mode(row, input, WritingMode::VerticalLr).as_deref(),
                expected,
                "{input}"
            );
        }
        assert_eq!(
            render_text_mode(row, "filled", WritingMode::HorizontalTb).as_deref(),
            Some("circle")
        );
        assert_eq!(
            render_text_mode(row, "open", WritingMode::HorizontalTb).as_deref(),
            Some("open circle")
        );
    }
}
