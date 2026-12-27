// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text family: text decoration, emphasis, box edge, ruby and bidi longhands.

use super::syntax::{parse_flag_set, parse_part, FlagOutput, FlagSpec, Input};
use super::{space_list, ExtCtx, ExtRow, ExtValue, Syntax};
use crate::computed::StylePool;
use crate::properties::PropertyId;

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
#[inline(never)]
fn parse_keyword(
    syntax: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<&'static str> {
    let mark = input.save();
    match parse_part(syntax, input, pool, ctx) {
        Some(ExtValue::Keyword(name)) => Some(name),
        _ => {
            input.restore(mark);
            None
        }
    }
}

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
    let leading = parse_keyword(&ALTERNATE, input, pool, ctx).is_some();
    if leading && input.is_empty() {
        return Some(ExtValue::Keyword("alternate"));
    }
    let over = match parse_keyword(&OVER_UNDER, input, pool, ctx) {
        Some("over") => true,
        Some("under") => false,
        _ => return None,
    };
    let alternate = leading || parse_keyword(&ALTERNATE, input, pool, ctx).is_some();
    Some(ExtValue::Keyword(match (over, alternate) {
        (true, true) => "alternate",
        (false, true) => "alternate under",
        (true, false) => "over",
        (false, false) => "under",
    }))
}

// Stylo TextAutospace bitflags: mixed keywords in any order, serialized in
// flag order, with insert and replace mutually exclusive.
fn parse_text_autospace(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_flag_set(&TEXT_AUTOSPACE, input, pool, ctx)
}

// Stylo GenericTextDecorationInset ToCss: one endpoint when both are equal.
fn parse_text_decoration_inset(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if let Some(name) = parse_keyword(&AUTO, input, pool, ctx) {
        return Some(ExtValue::Keyword(name));
    }
    let start = parse_part(&INSET_LENGTH, input, pool, ctx)?;
    let mark = input.save();
    let end = match parse_part(&INSET_LENGTH, input, pool, ctx) {
        Some(end) => end,
        None => {
            input.restore(mark);
            return Some(start);
        }
    };
    if end == start {
        return Some(start);
    }
    Some(space_list(vec![start, end]))
}

// Stylo TextEmphasisPosition: exactly one of over or under, optional left;
// right is removed because it is the default horizontal side.
fn parse_text_emphasis_position(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_flag_set(&TEXT_EMPHASIS_POSITION, input, pool, ctx)
}

// Stylo TextOverflow ToCss: one side is logical and prints as one keyword.
fn parse_text_overflow(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let first = parse_part(&OVERFLOW_SIDE, input, pool, ctx)?;
    let mark = input.save();
    match parse_part(&OVERFLOW_SIDE, input, pool, ctx) {
        Some(second) => Some(space_list(vec![first, second])),
        None => {
            input.restore(mark);
            Some(first)
        }
    }
}

// Stylo TextUnderlinePosition bitflags: at most one of from-font or under and
// at most one of left or right, serialized in flag order.
fn parse_text_underline_position(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_flag_set(&TEXT_UNDERLINE_POSITION, input, pool, ctx)
}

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
    if let Some(kw) = parse_keyword(&TEXT_TRANSFORM_NONE, input, pool, ctx) {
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
    if parse_keyword(&AUTO, input, pool, ctx).is_some() {
        return input.is_empty().then_some(ExtValue::Keyword("auto"));
    }
    let over = parse_keyword(&TEXT_BOX_OVER, input, pool, ctx)?;
    if input.is_empty() {
        return matches!(over, "text" | "ideographic" | "ideographic-ink")
            .then_some(ExtValue::Keyword(over));
    }
    let under = parse_keyword(&TEXT_BOX_UNDER, input, pool, ctx)?;
    if !input.is_empty() {
        return None;
    }
    if over == under && matches!(over, "text" | "ideographic" | "ideographic-ink") {
        return Some(ExtValue::Keyword(over));
    }
    Some(space_list(vec![
        ExtValue::Keyword(over),
        ExtValue::Keyword(under),
    ]))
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
    if parse_keyword(&NONE, input, pool, ctx).is_some() {
        return input.is_empty().then_some(ExtValue::Keyword("none"));
    }
    let mark = input.save();
    if let Some(s @ ExtValue::Str(_)) = parse_part(&Syntax::Str, input, pool, ctx) {
        return input.is_empty().then_some(s);
    }
    input.restore(mark);
    parse_flag_set(&EMPHASIS_STYLE, input, pool, ctx)
}

pub static ROWS: &[ExtRow] = &[
    ExtRow {
        id: PropertyId::BaselineShift,
        initial: "0px",
        syntax: &Syntax::OneOf(&[
            Syntax::Keywords(&["sub", "super", "top", "center", "bottom"]),
            Syntax::LengthPct {
                min: f32::NEG_INFINITY,
            },
        ]),
    },
    ExtRow {
        id: PropertyId::TextEmphasisStyle,
        initial: "none",
        syntax: &Syntax::Custom(parse_text_emphasis_style),
    },
    ExtRow {
        id: PropertyId::TextBoxEdge,
        initial: "auto",
        syntax: &Syntax::Custom(parse_text_box_edge),
    },
    ExtRow {
        id: PropertyId::TextBoxTrim,
        initial: "none",
        syntax: &Syntax::Keywords(&["none", "trim-start", "trim-end", "trim-both"]),
    },
    ExtRow {
        id: PropertyId::TextDecorationStyle,
        initial: "solid",
        syntax: &Syntax::Keywords(&["solid", "double", "dotted", "dashed", "wavy"]),
    },
    ExtRow {
        id: PropertyId::TextSpacingTrim,
        initial: "normal",
        syntax: &Syntax::Keywords(&["normal", "space-all", "trim-start", "space-first"]),
    },
    ExtRow {
        id: PropertyId::ContentVisibility,
        initial: "visible",
        syntax: &Syntax::Keywords(&["visible", "auto", "hidden"]),
    },
    ExtRow {
        id: PropertyId::RubyOverhang,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "spaces", "none"]),
    },
    ExtRow {
        id: PropertyId::OverscrollBehaviorBlock,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "contain", "none"]),
    },
    ExtRow {
        id: PropertyId::OverscrollBehaviorInline,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "contain", "none"]),
    },
    ExtRow {
        id: PropertyId::ListStylePosition,
        initial: "outside",
        syntax: &Syntax::Keywords(&["outside", "inside"]),
    },
    ExtRow {
        id: PropertyId::TextDecorationThickness,
        initial: "auto",
        syntax: &Syntax::OneOf(&[
            Syntax::Keywords(&["auto", "from-font"]),
            Syntax::LengthPct {
                min: f32::NEG_INFINITY,
            },
        ]),
    },
    ExtRow {
        id: PropertyId::TextTransform,
        initial: "none",
        syntax: &Syntax::Custom(parse_text_transform),
    },
    ExtRow {
        id: PropertyId::WebkitTextFillColor,
        initial: "currentcolor",
        syntax: &Syntax::Color,
    },
    ExtRow {
        id: PropertyId::WebkitTextSecurity,
        initial: "none",
        syntax: &Syntax::Keywords(&["none", "circle", "disc", "square"]),
    },
    ExtRow {
        id: PropertyId::HyphenateCharacter,
        initial: "auto",
        syntax: &Syntax::OneOf(&[Syntax::Keywords(&["auto"]), Syntax::Str]),
    },
    ExtRow {
        id: PropertyId::HyphenateLimitChars,
        initial: "auto",
        syntax: &Syntax::Custom(parse_hyphenate_limit_chars),
    },
    ExtRow {
        id: PropertyId::RubyAlign,
        initial: "space-around",
        syntax: &Syntax::Keywords(&["space-around", "start", "center", "space-between"]),
    },
    ExtRow {
        id: PropertyId::RubyPosition,
        initial: "alternate",
        syntax: &Syntax::Custom(parse_ruby_position),
    },
    ExtRow {
        id: PropertyId::TextAlignAll,
        initial: "start",
        syntax: &Syntax::Keywords(&[
            "start",
            "end",
            "left",
            "right",
            "center",
            "justify",
            "match-parent",
        ]),
    },
    ExtRow {
        id: PropertyId::TextAutospace,
        initial: "normal",
        syntax: &Syntax::OneOf(&[
            Syntax::Keywords(&["normal", "auto", "no-autospace"]),
            Syntax::Custom(parse_text_autospace),
        ]),
    },
    ExtRow {
        id: PropertyId::TextCombineUpright,
        initial: "none",
        syntax: &Syntax::Keywords(&["none", "all"]),
    },
    ExtRow {
        id: PropertyId::TextDecorationInset,
        initial: "0px",
        syntax: &Syntax::Custom(parse_text_decoration_inset),
    },
    ExtRow {
        id: PropertyId::TextDecorationSkipInk,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "none", "all"]),
    },
    ExtRow {
        id: PropertyId::TextEmphasisColor,
        initial: "currentcolor",
        syntax: &Syntax::Color,
    },
    ExtRow {
        id: PropertyId::TextEmphasisPosition,
        initial: "auto",
        syntax: &Syntax::OneOf(&[
            Syntax::Keywords(&["auto"]),
            Syntax::Custom(parse_text_emphasis_position),
        ]),
    },
    ExtRow {
        id: PropertyId::TextGroupAlign,
        initial: "none",
        syntax: &Syntax::Keywords(&["none", "start", "end", "left", "right", "center"]),
    },
    ExtRow {
        id: PropertyId::TextJustify,
        initial: "auto",
        syntax: &Syntax::OneOf(&[
            Syntax::Alias(&[("distribute", "inter-character")]),
            Syntax::Keywords(&["auto", "none", "inter-word", "inter-character"]),
        ]),
    },
    ExtRow {
        id: PropertyId::TextOverflow,
        initial: "clip",
        syntax: &Syntax::Custom(parse_text_overflow),
    },
    ExtRow {
        id: PropertyId::TextRendering,
        initial: "auto",
        syntax: &Syntax::Keywords(&[
            "auto",
            "optimizespeed",
            "optimizelegibility",
            "geometricprecision",
        ]),
    },
    ExtRow {
        id: PropertyId::TextUnderlineOffset,
        initial: "auto",
        syntax: &Syntax::OneOf(&[
            Syntax::Keywords(&["auto"]),
            Syntax::LengthPct {
                min: f32::NEG_INFINITY,
            },
        ]),
    },
    ExtRow {
        id: PropertyId::TextUnderlinePosition,
        initial: "auto",
        syntax: &Syntax::OneOf(&[
            Syntax::Keywords(&["auto"]),
            Syntax::Custom(parse_text_underline_position),
        ]),
    },
    ExtRow {
        id: PropertyId::UnicodeBidi,
        initial: "normal",
        syntax: &Syntax::Keywords(&[
            "normal",
            "embed",
            "isolate",
            "bidi-override",
            "isolate-override",
            "plaintext",
        ]),
    },
];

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
