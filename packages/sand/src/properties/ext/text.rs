// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text family: text decoration, emphasis, box edge, ruby and bidi longhands.

use super::syntax::{
    flag_parser, keyword_part, pair_dedup, parse_flag_set, parse_part, rows, FlagOutput, FlagSpec,
    Input,
};
use super::{space_list, ExtCtx, ExtRow, ExtValue, Syntax};
use crate::computed::StylePool;

static AUTO: Syntax = Syntax::Keywords(&["auto"]);
static ALTERNATE: Syntax = Syntax::Keywords(&["alternate"]);
static OVER_UNDER: Syntax = Syntax::Keywords(&["over", "under"]);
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
static TEXT_EMPHASIS_POSITION: FlagSpec =
    FlagSpec::new(&["over", "under", "left", "right"], FlagOutput::SpaceList)
        .groups(&[0b0011, 0b1100])
        .required(0b0011)
        .keep(0b0111);
static TEXT_UNDERLINE_POSITION: FlagSpec = FlagSpec::new(
    &["from-font", "under", "left", "right"],
    FlagOutput::SpaceList,
)
.groups(&[0b0011, 0b1100]);
// Stylo NumberOrAuto<Integer>: integer first, then the auto keyword.
static HYPHENATE_LIMIT: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["auto"]),
    Syntax::Integer {
        min: i32::MIN,
        max: i32::MAX,
    },
]);
// The percentage pref is off in the servo build, so endpoints are lengths only.
static INSET_LENGTH: Syntax = Syntax::Length {
    min: f32::NEG_INFINITY,
};
static OVERFLOW_SIDE: Syntax =
    Syntax::OneOf(&[Syntax::Str, Syntax::Keywords(&["clip", "ellipsis"])]);
// Stylo ToCss for GenericHyphenateLimitChars: drop pre and post when they
// are auto, and drop post when it equals pre.
fn parse_hyphenate_limit_chars(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let total = parse_part(&HYPHENATE_LIMIT, input, pool, ctx)?;
    let pre = parse_part(&HYPHENATE_LIMIT, input, pool, ctx).unwrap_or(ExtValue::Keyword("auto"));
    let post = parse_part(&HYPHENATE_LIMIT, input, pool, ctx).unwrap_or_else(|| pre.clone());
    if pre == ExtValue::Keyword("auto") && post == pre {
        return Some(total);
    }
    let push_post = post != pre;
    let mut items = vec![total, pre];
    if push_post {
        items.push(post);
    }
    Some(space_list(items))
}

// Stylo RubyPosition: alternate, alternate under, over or under.
fn parse_ruby_position(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let leading = keyword_part(&ALTERNATE, input, pool, ctx).is_some();
    if leading && input.is_empty() {
        return Some(ExtValue::Keyword("alternate"));
    }
    let over = match keyword_part(&OVER_UNDER, input, pool, ctx) {
        Some("over") => true,
        Some("under") => false,
        _ => return None,
    };
    let alternate = leading || keyword_part(&ALTERNATE, input, pool, ctx).is_some();
    Some(ExtValue::Keyword(match (over, alternate) {
        (true, true) => "alternate",
        (false, true) => "alternate under",
        (true, false) => "over",
        (false, false) => "under",
    }))
}

// Stylo TextAutospace bitflags: mixed keywords in any order, serialized in
// flag order, with insert and replace mutually exclusive.
flag_parser!(parse_text_autospace, TEXT_AUTOSPACE);

// Stylo GenericTextDecorationInset ToCss: one endpoint when both are equal.
static TEXT_DECORATION_INSET: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["auto"]),
    Syntax::PairDedup(&INSET_LENGTH),
]);

// Stylo TextEmphasisPosition: exactly one of over or under, optional left;
// right is removed because it is the default horizontal side.
flag_parser!(parse_text_emphasis_position, TEXT_EMPHASIS_POSITION);

// Stylo TextOverflow ToCss: one side is logical and prints as one keyword.
static TEXT_OVERFLOW: Syntax = Syntax::Pair(&OVERFLOW_SIDE);

// Stylo TextUnderlinePosition bitflags: at most one of from-font or under and
// at most one of left or right, serialized in flag order.
flag_parser!(parse_text_underline_position, TEXT_UNDERLINE_POSITION);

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
static TEXT_TRANSFORM_NONE: Syntax = Syntax::Keywords(&["none", "math-auto"]);
static TEXT_BOX_OVER: Syntax = Syntax::Keywords(&["text", "cap", "ex"]);
static TEXT_BOX_UNDER: Syntax = Syntax::Keywords(&["text", "alphabetic"]);

fn parse_text_transform(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if let Some(kw) = keyword_part(&TEXT_TRANSFORM_NONE, input, pool, ctx) {
        return input.is_empty().then_some(ExtValue::Keyword(kw));
    }
    let value = parse_flag_set(&TEXT_TRANSFORM, input, pool, ctx)?;
    input.is_empty().then_some(value)
}

fn parse_text_box_edge(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if keyword_part(&AUTO, input, pool, ctx).is_some() {
        return input.is_empty().then_some(ExtValue::Keyword("auto"));
    }
    let over = keyword_part(&TEXT_BOX_OVER, input, pool, ctx)?;
    if input.is_empty() {
        return matches!(over, "text" | "ideographic" | "ideographic-ink")
            .then_some(ExtValue::Keyword(over));
    }
    let under = keyword_part(&TEXT_BOX_UNDER, input, pool, ctx)?;
    if !input.is_empty() {
        return None;
    }
    Some(pair_dedup(
        ExtValue::Keyword(over),
        Some(ExtValue::Keyword(under)),
    ))
}

const EMPHASIS_STYLE_NAMES: &[&str] = &[
    "filled",
    "open",
    "dot",
    "circle",
    "double-circle",
    "triangle",
    "sesame",
];
static EMPHASIS_STYLE: FlagSpec =
    FlagSpec::new(EMPHASIS_STYLE_NAMES, FlagOutput::Bits(emphasis_style_value))
        .groups(&[0b0000011, 0b1111100])
        .keep(0b1111100);
static NONE: Syntax = Syntax::Keywords(&["none"]);

fn emphasis_style_value(bits: u32) -> ExtValue {
    let shape = EMPHASIS_STYLE_NAMES
        .iter()
        .enumerate()
        .find(|&(i, _)| bits & 0b1111100 & (1 << i) != 0)
        .map_or("circle", |(_, &name)| name);
    if bits & 0b0000010 == 0 {
        return ExtValue::Keyword(shape);
    }
    space_list(vec![ExtValue::Keyword("open"), ExtValue::Keyword(shape)])
}

fn parse_text_emphasis_style(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if keyword_part(&NONE, input, pool, ctx).is_some() {
        return input.is_empty().then_some(ExtValue::Keyword("none"));
    }
    let mark = input.save();
    if let Some(s @ ExtValue::Str(_)) = parse_part(&Syntax::Str, input, pool, ctx) {
        return input.is_empty().then_some(s);
    }
    input.restore(mark);
    parse_flag_set(&EMPHASIS_STYLE, input, pool, ctx)
}

pub static ROWS: &[ExtRow] = rows! {
    BaselineShift => "0px", Syntax::OneOf(&[
        Syntax::Keywords(&["sub", "super", "top", "center", "bottom"]),
        Syntax::LengthPct { min: f32::NEG_INFINITY },
    ]);
    TextEmphasisStyle => "none", Syntax::Custom(parse_text_emphasis_style);
    TextBoxEdge => "auto", Syntax::Custom(parse_text_box_edge);
    TextBoxTrim => "none", Syntax::Keywords(&["none", "trim-start", "trim-end", "trim-both"]);
    TextDecorationStyle => "solid", Syntax::Keywords(&["solid", "double", "dotted", "dashed", "wavy"]);
    TextSpacingTrim => "normal", Syntax::Keywords(&["normal", "space-all", "trim-start", "space-first"]);
    ContentVisibility => "visible", Syntax::Keywords(&["visible", "auto", "hidden"]);
    RubyOverhang => "auto", Syntax::Keywords(&["auto", "spaces", "none"]);
    OverscrollBehaviorBlock => "auto", Syntax::Keywords(&["auto", "contain", "none"]);
    OverscrollBehaviorInline => "auto", Syntax::Keywords(&["auto", "contain", "none"]);
    ListStylePosition => "outside", Syntax::Keywords(&["outside", "inside"]);
    TextDecorationThickness => "auto", Syntax::OneOf(&[
        Syntax::Keywords(&["auto", "from-font"]),
        Syntax::LengthPct { min: f32::NEG_INFINITY },
    ]);
    TextTransform => "none", Syntax::Custom(parse_text_transform);
    WebkitTextFillColor => "currentcolor", Syntax::Color;
    WebkitTextSecurity => "none", Syntax::Keywords(&["none", "circle", "disc", "square"]);
    HyphenateCharacter => "auto", Syntax::OneOf(&[Syntax::Keywords(&["auto"]), Syntax::Str]);
    HyphenateLimitChars => "auto", Syntax::Custom(parse_hyphenate_limit_chars);
    RubyAlign => "space-around", Syntax::Keywords(&["space-around", "start", "center", "space-between"]);
    RubyPosition => "alternate", Syntax::Custom(parse_ruby_position);
    TextAlignAll => "start", Syntax::Keywords(&[
        "start", "end", "left", "right", "center", "justify", "match-parent",
    ]);
    TextAutospace => "normal", Syntax::OneOf(&[
        Syntax::Keywords(&["normal", "auto", "no-autospace"]),
        Syntax::Custom(parse_text_autospace),
    ]);
    TextCombineUpright => "none", Syntax::Keywords(&["none", "all"]);
    TextDecorationInset => "0px", TEXT_DECORATION_INSET;
    TextDecorationSkipInk => "auto", Syntax::Keywords(&["auto", "none", "all"]);
    TextEmphasisColor => "currentcolor", Syntax::Color;
    TextEmphasisPosition => "auto", Syntax::OneOf(&[
        Syntax::Keywords(&["auto"]),
        Syntax::Custom(parse_text_emphasis_position),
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
    TextUnderlineOffset => "auto", Syntax::OneOf(&[
        Syntax::Keywords(&["auto"]),
        Syntax::LengthPct { min: f32::NEG_INFINITY },
    ]);
    TextUnderlinePosition => "auto", Syntax::OneOf(&[
        Syntax::Keywords(&["auto"]),
        Syntax::Custom(parse_text_underline_position),
    ]);
    UnicodeBidi => "normal", Syntax::Keywords(&[
        "normal", "embed", "isolate", "bidi-override", "isolate-override", "plaintext",
    ]);
};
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

    // Values come from /tmp/audit/fails/<property>.tsv and the Stylo types.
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
            (PropertyId::TextDecorationInset, "10%", None),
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
            (
                PropertyId::TextOverflow,
                "clip ellipsis",
                Some("clip ellipsis"),
            ),
            (
                PropertyId::TextOverflow,
                "ellipsis clip",
                Some("ellipsis clip"),
            ),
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
            (PropertyId::UnicodeBidi, "normal", Some("normal")),
            (PropertyId::UnicodeBidi, "embed", Some("embed")),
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
        for &(id, input, expected) in cases {
            assert_eq!(written(id, input).as_deref(), expected, "{:?} {input}", id);
        }
    }
}
