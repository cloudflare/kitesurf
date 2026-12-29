// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Containment, fragmentation, counters, paged media and reading-order longhands.
//! Grammars and computed text follow Stylo's servo build: longhands.toml plus
//! values/specified, values/computed and values/generics.

use super::syntax::{rows, space_repeat};
use super::{
    ExtRow, ExtValue, Sep, Syntax, AUTO, AUTO_NONE, COLOR, IDENT_ANY, INTEGER_ANY, LENGTH_ANY,
    LENGTH_NON_NEGATIVE, NONE, STR,
};
use crate::computed::types::finite;

/// BreakBetween and BreakWithin keywords (values/specified/box.rs).
static BREAK_BETWEEN: Syntax = Syntax::Keywords(&[
    "always",
    "auto",
    "page",
    "avoid",
    "left",
    "right",
    "recto",
    "verso",
    "column",
    "avoid-page",
    "avoid-column",
    "avoid-region",
    "region",
]);
static BREAK_WITHIN: Syntax = Syntax::Keywords(&[
    "auto",
    "avoid",
    "avoid-page",
    "avoid-column",
    "avoid-region",
]);

/// rect(<length>|auto, ...) arguments, also space separated (ClipRect::parse_quirky).
const CLIP_ARG: Syntax = Syntax::OneOf(&[AUTO, LENGTH_ANY]);
static CLIP: Syntax = Syntax::OneOf(&[
    AUTO,
    Syntax::Func(
        "rect",
        &Syntax::Map(
            &Syntax::OneOf(&[
                Syntax::Seq(Sep::Comma, &[CLIP_ARG, CLIP_ARG, CLIP_ARG, CLIP_ARG]),
                Syntax::Seq(Sep::Space, &[CLIP_ARG, CLIP_ARG, CLIP_ARG, CLIP_ARG]),
            ]),
            comma_list,
        ),
    ),
]);

/// BorderSideWidth keywords and the px each computes to.
static BORDER_WIDTH_KEYWORDS: &[(&str, ExtValue)] = &[
    ("thin", ExtValue::Px(1.0)),
    ("medium", ExtValue::Px(3.0)),
    ("thick", ExtValue::Px(5.0)),
];

/// BorderSideWidth: thin/medium/thick or a non-negative length.
static COLUMN_RULE_WIDTH: Syntax = Syntax::Map(
    &Syntax::OneOf(&[Syntax::MapTable(BORDER_WIDTH_KEYWORDS), LENGTH_NON_NEGATIVE]),
    border_width,
);

/// Contain bitflags: single keywords, else the mixed keywords in flag order.
static CONTAIN: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["none", "strict", "content"]),
    Syntax::AnyOrder(&[
        Syntax::OneOf(&[
            Syntax::Keywords(&["size"]),
            Syntax::Keywords(&["inline-size"]),
        ]),
        Syntax::Keywords(&["layout"]),
        Syntax::Keywords(&["style"]),
        Syntax::Keywords(&["paint"]),
    ]),
]);

/// ContainIntrinsicSize: none | auto none | <length> | auto <length>.
static CONTAIN_INTRINSIC: Syntax = Syntax::OneOf(&[
    Syntax::Seq(
        Sep::Space,
        &[AUTO, Syntax::OneOf(&[NONE, LENGTH_NON_NEGATIVE])],
    ),
    NONE,
    LENGTH_NON_NEGATIVE,
]);

/// Counter parts: none, <custom-ident> <integer>?, reversed(<custom-ident>).
static COUNTER_NAME: Syntax = Syntax::Ident { not: &["none"] };
static COUNTER_REVERSED: Syntax = Syntax::Func("reversed", &COUNTER_NAME);
static COUNTER_NAME_PAIR: Syntax =
    Syntax::Seq(Sep::Space, &[COUNTER_NAME, Syntax::Opt(&INTEGER_ANY)]);
static COUNTER_REVERSED_PAIR: Syntax = Syntax::Seq(
    Sep::Space,
    &[
        Syntax::OneOf(&[COUNTER_REVERSED, COUNTER_NAME]),
        Syntax::Opt(&INTEGER_ANY),
    ],
);
static COUNTER_INCREMENT_PAIR: Syntax = Syntax::Map(&COUNTER_NAME_PAIR, counter_increment_pair);
static COUNTER_SET_PAIR: Syntax = Syntax::Map(&COUNTER_NAME_PAIR, counter_set_pair);
static COUNTER_RESET_PAIR: Syntax = Syntax::Map(&COUNTER_REVERSED_PAIR, counter_reset_pair);
static COUNTER_INCREMENT_LIST: Syntax = space_repeat(&COUNTER_INCREMENT_PAIR, usize::MAX);
static COUNTER_RESET_LIST: Syntax = space_repeat(&COUNTER_RESET_PAIR, usize::MAX);
static COUNTER_SET_LIST: Syntax = space_repeat(&COUNTER_SET_PAIR, usize::MAX);
static COUNTER_INCREMENT: Syntax =
    Syntax::OneOf(&[NONE, Syntax::Map(&COUNTER_INCREMENT_LIST, counter_list)]);
static COUNTER_RESET: Syntax =
    Syntax::OneOf(&[NONE, Syntax::Map(&COUNTER_RESET_LIST, counter_list)]);
static COUNTER_SET: Syntax = Syntax::OneOf(&[NONE, Syntax::Map(&COUNTER_SET_LIST, counter_list)]);

/// PageName: auto or a custom ident.
static PAGE: Syntax = Syntax::OneOf(&[AUTO, IDENT_ANY]);

/// Quotes: auto, none, or space-separated string pairs.
static QUOTE_PAIR: Syntax = Syntax::Seq(Sep::Space, &[STR, STR]);
static QUOTES: Syntax = Syntax::OneOf(&[AUTO_NONE, space_repeat(&QUOTE_PAIR, usize::MAX)]);

pub static ROWS: &[ExtRow] = rows! {
    BlockStepAlign => "auto", Syntax::Keywords(&["auto", "center", "start", "end"]);
    BlockStepInsert => "margin-box", Syntax::Keywords(&["margin-box", "padding-box", "content-box"]);
    BlockStepRound => "up", Syntax::Keywords(&["up", "down", "nearest"]);
    BlockStepSize => "none", Syntax::OneOf(&[NONE, LENGTH_NON_NEGATIVE]);
    BreakAfter => "auto", BREAK_BETWEEN;
    BreakBefore => "auto", BREAK_BETWEEN;
    BreakInside => "auto", BREAK_WITHIN;
    Clip => "auto", CLIP;
    ColumnRuleColor => "currentcolor", COLOR;
    ColumnRuleStyle => "none", Syntax::Keywords(&[
        "hidden", "none", "inset", "groove", "outset", "ridge", "dotted", "dashed", "solid", "double",
    ]);
    ColumnRuleWidth => "3px", COLUMN_RULE_WIDTH;
    Contain => "none", CONTAIN;
    ContainIntrinsicBlockSize => "none", CONTAIN_INTRINSIC;
    ContainIntrinsicHeight => "none", CONTAIN_INTRINSIC;
    ContainIntrinsicInlineSize => "none", CONTAIN_INTRINSIC;
    ContainIntrinsicWidth => "none", CONTAIN_INTRINSIC;
    CounterIncrement => "none", COUNTER_INCREMENT;
    CounterReset => "none", COUNTER_RESET;
    CounterSet => "none", COUNTER_SET;
    FlexLineCount => "1", Syntax::Integer { min: 1, max: i32::MAX };
    Page => "auto", PAGE;
    Quotes => "auto", QUOTES;
    ReadingFlow => "normal", Syntax::Keywords(&[
        "normal", "flex-visual", "flex-flow", "grid-rows", "grid-columns", "grid-order", "source-order",
    ]);
    ReadingOrder => "0", INTEGER_ANY;
};

/// Write a space-separated rect argument list with commas, as ClipRect ToCss does.
fn comma_list(value: ExtValue) -> Option<ExtValue> {
    match value {
        ExtValue::List {
            sep: Sep::Space,
            items,
        } => Some(ExtValue::List {
            sep: Sep::Comma,
            items,
        }),
        other => Some(other),
    }
}

/// Snap a BorderSideWidth length down to device pixels at dpr 1, as
/// snap_as_border_width does.
fn border_width(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::Px(px) = value else {
        return None;
    };
    if px == 0.0 {
        return Some(ExtValue::Px(0.0));
    }
    let au = finite(px * 60.0).round();
    let snapped = finite((au / 60.0).floor() * 60.0).max(60.0);
    Some(ExtValue::Px(finite(snapped / 60.0)))
}

/// One counter pair: the name and its integer, defaulting to `default`.
fn counter_pair(value: ExtValue, default: i32) -> Option<ExtValue> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let name = items.first()?.clone();
    let value = match items.get(1) {
        Some(ExtValue::Integer(i32::MIN)) => i32::MIN + 1,
        Some(ExtValue::Integer(value)) => *value,
        Some(_) => return None,
        None => default,
    };
    let pair = vec![name, ExtValue::Integer(value)];
    Some(ExtValue::List {
        sep: Sep::Space,
        items: pair.into_boxed_slice(),
    })
}

fn counter_increment_pair(value: ExtValue) -> Option<ExtValue> {
    counter_pair(value, 1)
}

fn counter_set_pair(value: ExtValue) -> Option<ExtValue> {
    counter_pair(value, 0)
}

/// `reversed(<custom-ident>)` without a value keeps no integer.
fn counter_reset_pair(value: ExtValue) -> Option<ExtValue> {
    let reversed_alone = match &value {
        ExtValue::List { items, .. } => {
            items.len() == 1 && matches!(items.first(), Some(ExtValue::Func { .. }))
        }
        _ => false,
    };
    if reversed_alone {
        return Some(value);
    }
    counter_pair(value, 0)
}

/// Flatten the space-separated pair lists into one flat counter list.
fn counter_list(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let mut flat = Vec::with_capacity(items.len() * 2);
    for item in items.iter() {
        match item {
            ExtValue::List { items: pair, .. } => flat.extend(pair.iter().cloned()),
            other => flat.push(other.clone()),
        }
    }
    Some(ExtValue::List {
        sep: Sep::Space,
        items: flat.into_boxed_slice(),
    })
}

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::properties::ext::check_cases;

    #[test]
    fn computed_values_match_stylo() {
        // Expected texts come from Stylo's ToCss.
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("block-step-align", "center", Some("center")),
            ("block-step-align", "start", Some("start")),
            ("block-step-align", "end", Some("end")),
            ("block-step-align", "auto", Some("auto")),
            ("block-step-align", "auto center", None),
            ("block-step-align", "10px", None),
            ("block-step-insert", "padding-box", Some("padding-box")),
            ("block-step-insert", "content-box", Some("content-box")),
            ("block-step-insert", "margin-box", Some("margin-box")),
            ("block-step-insert", "margin box", None),
            ("block-step-insert", "border-box", None),
            ("block-step-round", "down", Some("down")),
            ("block-step-round", "nearest", Some("nearest")),
            ("block-step-round", "up", Some("up")),
            ("block-step-round", "nearest up", None),
            ("block-step-round", "upwards", None),
            ("block-step-size", "0", Some("0px")),
            ("block-step-size", "1px", Some("1px")),
            ("block-step-size", "2em", Some("32px")),
            ("block-step-size", "calc(10px - 20px)", Some("0px")),
            ("block-step-size", "none", Some("none")),
            ("block-step-size", "-1px", None),
            ("block-step-size", "10", None),
            ("break-after", "avoid", Some("avoid")),
            ("break-after", "avoid-page", Some("avoid-page")),
            ("break-after", "page", Some("page")),
            ("break-after", "recto", Some("recto")),
            ("break-after", "column", Some("column")),
            ("break-after", "region", Some("region")),
            ("break-after", "auto", Some("auto")),
            ("break-after", "avoid all", None),
            ("break-after", "none", None),
            ("break-before", "avoid", Some("avoid")),
            ("break-before", "avoid-column", Some("avoid-column")),
            ("break-before", "left", Some("left")),
            ("break-before", "verso", Some("verso")),
            ("break-before", "always", Some("always")),
            ("break-before", "page break", None),
            ("break-before", "column", Some("column")),
            ("break-inside", "avoid", Some("avoid")),
            ("break-inside", "avoid-page", Some("avoid-page")),
            ("break-inside", "avoid-column", Some("avoid-column")),
            ("break-inside", "avoid-region", Some("avoid-region")),
            ("break-inside", "page", None),
            ("break-inside", "column", None),
            ("clip", "auto", Some("auto")),
            (
                "clip",
                "rect(10px, 20px, -30px, 40px)",
                Some("rect(10px, 20px, -30px, 40px)"),
            ),
            (
                "clip",
                "rect(10px, -20px, auto, auto)",
                Some("rect(10px, -20px, auto, auto)"),
            ),
            (
                "clip",
                "rect(10px, 20px, calc(-1em + 10px), 1em)",
                Some("rect(10px, 20px, -6px, 16px)"),
            ),
            (
                "clip",
                "rect(10px 20px 30px 40px)",
                Some("rect(10px, 20px, 30px, 40px)"),
            ),
            ("clip", "rect(10px, 20px)", None),
            ("clip", "rect(10px, 20%, 30px, 40px)", None),
            ("clip", "inset(10px)", None),
            ("column-rule-color", "red", Some("rgb(255, 0, 0)")),
            ("column-rule-color", "blue", Some("rgb(0, 0, 255)")),
            ("column-rule-color", "rgb(1, 2, 3)", Some("rgb(1, 2, 3)")),
            ("column-rule-color", "currentColor", Some("currentcolor")),
            ("column-rule-color", "notacolor", None),
            ("column-rule-color", "10px", None),
            ("column-rule-style", "hidden", Some("hidden")),
            ("column-rule-style", "dashed", Some("dashed")),
            ("column-rule-style", "double", Some("double")),
            ("column-rule-style", "inset", Some("inset")),
            ("column-rule-style", "solid dotted", None),
            ("column-rule-style", "bold", None),
            ("column-rule-width", "thin", Some("1px")),
            ("column-rule-width", "medium", Some("3px")),
            ("column-rule-width", "thick", Some("5px")),
            ("column-rule-width", "0", Some("0px")),
            ("column-rule-width", "10px", Some("10px")),
            ("column-rule-width", "2em", Some("32px")),
            ("column-rule-width", "calc(10px - 20px)", Some("0px")),
            ("column-rule-width", "0.5px", Some("1px")),
            ("column-rule-width", "10.5px", Some("10px")),
            ("column-rule-width", "-1px", None),
            ("column-rule-width", "10", None),
            ("contain", "strict", Some("strict")),
            ("contain", "content", Some("content")),
            ("contain", "size", Some("size")),
            ("contain", "inline-size", Some("inline-size")),
            ("contain", "size layout", Some("size layout")),
            ("contain", "style paint", Some("style paint")),
            ("contain", "style layout paint", Some("layout style paint")),
            (
                "contain",
                "size style layout paint",
                Some("size layout style paint"),
            ),
            ("contain", "layout size", Some("size layout")),
            ("contain", "paint style", Some("style paint")),
            ("contain", "layout inline-size", Some("inline-size layout")),
            (
                "contain",
                "layout paint style size",
                Some("size layout style paint"),
            ),
            ("contain", "none", Some("none")),
            ("contain", "none layout", None),
            ("contain", "strict layout", None),
            ("contain", "size size", None),
            ("contain-intrinsic-height", "1px", Some("1px")),
            ("contain-intrinsic-height", "auto 1px", Some("auto 1px")),
            ("contain-intrinsic-height", "auto none", Some("auto none")),
            ("contain-intrinsic-height", "calc(10px - 20px)", Some("0px")),
            ("contain-intrinsic-height", "auto", None),
            ("contain-intrinsic-height", "-2px", None),
            ("contain-intrinsic-width", "1px", Some("1px")),
            ("contain-intrinsic-width", "auto 1px", Some("auto 1px")),
            ("contain-intrinsic-width", "auto none", Some("auto none")),
            ("contain-intrinsic-width", "none", Some("none")),
            ("contain-intrinsic-width", "0", Some("0px")),
            ("contain-intrinsic-width", "auto", None),
            ("contain-intrinsic-width", "auto 1px 2px", None),
            ("counter-increment", "myCounter", Some("myCounter 1")),
            ("counter-increment", "myCounter 5", Some("myCounter 5")),
            (
                "counter-increment",
                "myCounter otherCounter -8",
                Some("myCounter 1 otherCounter -8"),
            ),
            (
                "counter-increment",
                "a 1 b 2 c 3 d 4 e 5",
                Some("a 1 b 2 c 3 d 4 e 5"),
            ),
            ("counter-increment", "section calc(1)", Some("section 1")),
            ("counter-increment", "a\\ 8 9", Some("a\\ 8 9")),
            ("counter-increment", "none", Some("none")),
            ("counter-increment", "5", None),
            ("counter-increment", "a 1, b 2", None),
            ("counter-increment", "none a", None),
            ("counter-increment", "a b", Some("a 1 b 1")),
            ("counter-increment", "a -2147483648", Some("a -2147483647")),
            ("counter-increment", "reversed(a)", None),
            ("counter-reset", "myCounter", Some("myCounter 0")),
            ("counter-reset", "myCounter 5", Some("myCounter 5")),
            (
                "counter-reset",
                "first -1 second third 99",
                Some("first -1 second 0 third 99"),
            ),
            (
                "counter-reset",
                "chapter chapter 9",
                Some("chapter 0 chapter 9"),
            ),
            ("counter-reset", "reversed(a)", Some("reversed(a)")),
            ("counter-reset", "reversed(a) 5", Some("reversed(a) 5")),
            ("counter-reset", "reversed(a) 0", Some("reversed(a) 0")),
            (
                "counter-reset",
                "reversed(a) -2147483648",
                Some("reversed(a) -2147483647"),
            ),
            ("counter-reset", "reversed(a) b", Some("reversed(a) b 0")),
            ("counter-reset", "none", Some("none")),
            ("counter-reset", "5", None),
            ("counter-reset", "reversed(none)", None),
            ("counter-reset", "a 1, b", None),
            ("counter-set", "myCounter", Some("myCounter 0")),
            (
                "counter-set",
                "myCounter otherCounter 8",
                Some("myCounter 0 otherCounter 8"),
            ),
            ("counter-set", "a 1 b 2", Some("a 1 b 2")),
            ("counter-set", "a b", Some("a 0 b 0")),
            ("counter-set", "none", Some("none")),
            ("counter-set", "5", None),
            ("counter-set", "reversed(a)", None),
            ("flex-line-count", "2", Some("2")),
            ("flex-line-count", "1", Some("1")),
            ("flex-line-count", "calc(4)", Some("4")),
            ("flex-line-count", "round(up, calc(7/2))", Some("4")),
            ("flex-line-count", "0", None),
            ("flex-line-count", "-1", None),
            ("flex-line-count", "1.5", None),
            ("page", "small_page", Some("small_page")),
            ("page", "BLABLABLA", Some("BLABLABLA")),
            ("page", "table", Some("table")),
            ("page", "auto", Some("auto")),
            ("page", "AUTO", Some("auto")),
            ("page", "initial", None),
            ("page", "10px", None),
            ("page", "auto table", None),
            ("quotes", "auto", Some("auto")),
            ("quotes", "none", Some("none")),
            ("quotes", "NONE", Some("none")),
            (
                "quotes",
                "\"“\" \"”\" \"‘\" \"’\"",
                Some("\"“\" \"”\" \"‘\" \"’\""),
            ),
            ("quotes", "\"»\" \"\"", Some("\"»\" \"\"")),
            ("quotes", "\"a\"", None),
            ("quotes", "\"a\" b", None),
            ("reading-flow", "flex-visual", Some("flex-visual")),
            ("reading-flow", "flex-flow", Some("flex-flow")),
            ("reading-flow", "grid-rows", Some("grid-rows")),
            ("reading-flow", "grid-columns", Some("grid-columns")),
            ("reading-flow", "grid-order", Some("grid-order")),
            ("reading-flow", "source-order", Some("source-order")),
            ("reading-flow", "normal", Some("normal")),
            ("reading-flow", "block", None),
            ("reading-flow", "normal flex-flow", None),
            ("reading-order", "-1", Some("-1")),
            ("reading-order", "34", Some("34")),
            ("reading-order", "calc(34.1)", Some("34")),
            ("reading-order", "123", Some("123")),
            ("reading-order", "-45", Some("-45")),
            ("reading-order", "1.5", None),
            ("reading-order", "auto", None),
        ];
        check_cases(ROWS, cases);
    }

    #[test]
    fn column_rule_width_snapping_stays_finite() {
        use crate::properties::ext::{render_text, row};
        use crate::properties::PropertyId;
        let row = row(PropertyId::ColumnRuleWidth).expect("row");
        let text = render_text(row, "1e38px").expect("finite width");
        let value = text
            .strip_suffix("px")
            .and_then(crate::ascii::parse_css_f32)
            .unwrap_or_else(|| panic!("not a px length: {text}"));
        assert!(value.is_finite() && value > 0.0, "{text}");
        assert_eq!(render_text(row, "3px").as_deref(), Some("3px"));
    }

    #[test]
    fn counter_pairs_keep_items_above_the_old_cap() {
        use crate::properties::ext::{render_text, row};
        use crate::properties::PropertyId;
        let row = row(PropertyId::CounterIncrement).expect("row");
        let accepted = vec!["a 1"; 65].join(" ");
        assert_eq!(
            render_text(row, &accepted).as_deref(),
            Some(accepted.as_str())
        );
    }
}
