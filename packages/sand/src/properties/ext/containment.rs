// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Containment, fragmentation, counters, paged media and reading-order longhands.
//! Grammars and computed text follow Stylo's servo build: longhands.toml plus
//! values/specified, values/computed and values/generics.

use super::syntax::Input;
use super::{parse_part, ExtCtx, ExtRow, ExtValue, Sep, Syntax};
use crate::computed::StylePool;
use crate::properties::PropertyId;

/// Maximum items in one space-separated list value.
const MAX_ITEMS: usize = 64;

/// PaperSize names and edges from values/generics/page.rs.
const PAPER_NAMES: &[&str] = &[
    "a5", "a4", "a3", "b5", "b4", "jis-b5", "jis-b4", "letter", "legal", "ledger",
];
const ORIENTATION_NAMES: &[&str] = &["portrait", "landscape"];
const PX_PER_IN: f32 = 96.0;
const PX_PER_MM: f32 = PX_PER_IN / 25.4;
const PAPER_EDGES: &[(&str, f32, f32)] = &[
    ("a5", 210.0 * PX_PER_MM, 148.0 * PX_PER_MM),
    ("a4", 297.0 * PX_PER_MM, 210.0 * PX_PER_MM),
    ("a3", 420.0 * PX_PER_MM, 297.0 * PX_PER_MM),
    ("b5", 250.0 * PX_PER_MM, 176.0 * PX_PER_MM),
    ("b4", 353.0 * PX_PER_MM, 250.0 * PX_PER_MM),
    ("jis-b5", 257.0 * PX_PER_MM, 182.0 * PX_PER_MM),
    ("jis-b4", 364.0 * PX_PER_MM, 257.0 * PX_PER_MM),
    ("letter", 11.0 * PX_PER_IN, 8.5 * PX_PER_IN),
    ("legal", 14.0 * PX_PER_IN, 8.5 * PX_PER_IN),
    ("ledger", 17.0 * PX_PER_IN, 11.0 * PX_PER_IN),
];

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
const CLIP_ARG: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["auto"]),
    Syntax::Length {
        min: f32::NEG_INFINITY,
    },
]);
static CLIP: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["auto"]),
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

/// BorderSideWidth: thin/medium/thick or a non-negative length.
static COLUMN_RULE_WIDTH: Syntax = Syntax::Map(
    &Syntax::OneOf(&[
        Syntax::Keywords(&["thin", "medium", "thick"]),
        Syntax::Length { min: 0.0 },
    ]),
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
        &[
            Syntax::Keywords(&["auto"]),
            Syntax::OneOf(&[Syntax::Keywords(&["none"]), Syntax::Length { min: 0.0 }]),
        ],
    ),
    Syntax::Keywords(&["none"]),
    Syntax::Length { min: 0.0 },
]);

/// Counter parts: none, <custom-ident> <integer>?, reversed(<custom-ident>).
static COUNTER_NONE: Syntax = Syntax::Keywords(&["none"]);
static COUNTER_NAME: Syntax = Syntax::Ident { not: &["none"] };
static COUNTER_REVERSED: Syntax = Syntax::Func("reversed", &Syntax::Ident { not: &["none"] });
static COUNTER_INTEGER: Syntax = Syntax::Integer {
    min: i32::MIN,
    max: i32::MAX,
};

/// PageName: auto or a custom ident.
static PAGE: Syntax = Syntax::OneOf(&[Syntax::Keywords(&["auto"]), Syntax::Ident { not: &[] }]);

/// Quotes: auto, none, or space-separated string pairs.
static QUOTE_PAIR: Syntax = Syntax::Seq(Sep::Space, &[Syntax::Str, Syntax::Str]);
static QUOTES: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["auto", "none"]),
    Syntax::Repeat {
        item: &QUOTE_PAIR,
        sep: Sep::Space,
        min: 1,
        max: MAX_ITEMS,
    },
]);

/// PageSize lengths: one or two non-negative lengths.
static PAGE_SIZE_LENGTHS: Syntax = Syntax::Repeat {
    item: &Syntax::Length { min: 0.0 },
    sep: Sep::Space,
    min: 1,
    max: 2,
};
static PAGE_SIZE: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["auto"]),
    Syntax::Map(
        &Syntax::Seq(
            Sep::Space,
            &[
                Syntax::Keywords(PAPER_NAMES),
                Syntax::Opt(&Syntax::Keywords(ORIENTATION_NAMES)),
            ],
        ),
        paper_px,
    ),
    Syntax::Map(
        &Syntax::Seq(
            Sep::Space,
            &[
                Syntax::Keywords(ORIENTATION_NAMES),
                Syntax::Keywords(PAPER_NAMES),
            ],
        ),
        paper_px,
    ),
    Syntax::Keywords(ORIENTATION_NAMES),
    Syntax::Map(&PAGE_SIZE_LENGTHS, size_2d),
]);

pub static ROWS: &[ExtRow] = &[
    ExtRow {
        id: PropertyId::BlockStepAlign,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "center", "start", "end"]),
    },
    ExtRow {
        id: PropertyId::BlockStepInsert,
        initial: "margin-box",
        syntax: &Syntax::Keywords(&["margin-box", "padding-box", "content-box"]),
    },
    ExtRow {
        id: PropertyId::BlockStepRound,
        initial: "up",
        syntax: &Syntax::Keywords(&["up", "down", "nearest"]),
    },
    ExtRow {
        id: PropertyId::BlockStepSize,
        initial: "none",
        syntax: &Syntax::OneOf(&[Syntax::Keywords(&["none"]), Syntax::Length { min: 0.0 }]),
    },
    ExtRow {
        id: PropertyId::BreakAfter,
        initial: "auto",
        syntax: &BREAK_BETWEEN,
    },
    ExtRow {
        id: PropertyId::BreakBefore,
        initial: "auto",
        syntax: &BREAK_BETWEEN,
    },
    ExtRow {
        id: PropertyId::BreakInside,
        initial: "auto",
        syntax: &BREAK_WITHIN,
    },
    ExtRow {
        id: PropertyId::Clip,
        initial: "auto",
        syntax: &CLIP,
    },
    ExtRow {
        id: PropertyId::ColumnRuleColor,
        initial: "currentcolor",
        syntax: &Syntax::Color,
    },
    ExtRow {
        id: PropertyId::ColumnRuleStyle,
        initial: "none",
        syntax: &Syntax::Keywords(&[
            "hidden", "none", "inset", "groove", "outset", "ridge", "dotted", "dashed", "solid",
            "double",
        ]),
    },
    ExtRow {
        id: PropertyId::ColumnRuleWidth,
        initial: "3px",
        syntax: &COLUMN_RULE_WIDTH,
    },
    ExtRow {
        id: PropertyId::Contain,
        initial: "none",
        syntax: &CONTAIN,
    },
    ExtRow {
        id: PropertyId::ContainIntrinsicHeight,
        initial: "none",
        syntax: &CONTAIN_INTRINSIC,
    },
    ExtRow {
        id: PropertyId::ContainIntrinsicWidth,
        initial: "none",
        syntax: &CONTAIN_INTRINSIC,
    },
    ExtRow {
        id: PropertyId::CounterIncrement,
        initial: "none",
        syntax: &Syntax::Custom(counter_increment),
    },
    ExtRow {
        id: PropertyId::CounterReset,
        initial: "none",
        syntax: &Syntax::Custom(counter_reset),
    },
    ExtRow {
        id: PropertyId::CounterSet,
        initial: "none",
        syntax: &Syntax::Custom(counter_set),
    },
    ExtRow {
        id: PropertyId::FlexLineCount,
        initial: "1",
        syntax: &Syntax::Integer {
            min: 1,
            max: i32::MAX,
        },
    },
    ExtRow {
        id: PropertyId::Page,
        initial: "auto",
        syntax: &PAGE,
    },
    ExtRow {
        id: PropertyId::PageOrientation,
        initial: "upright",
        syntax: &Syntax::Keywords(&["upright", "rotate-left", "rotate-right"]),
    },
    ExtRow {
        id: PropertyId::Quotes,
        initial: "auto",
        syntax: &QUOTES,
    },
    ExtRow {
        id: PropertyId::ReadingFlow,
        initial: "normal",
        syntax: &Syntax::Keywords(&[
            "normal",
            "flex-visual",
            "flex-flow",
            "grid-rows",
            "grid-columns",
            "grid-order",
            "source-order",
        ]),
    },
    ExtRow {
        id: PropertyId::ReadingOrder,
        initial: "0",
        syntax: &Syntax::Integer {
            min: i32::MIN,
            max: i32::MAX,
        },
    },
    ExtRow {
        id: PropertyId::Size,
        initial: "auto",
        syntax: &PAGE_SIZE,
    },
];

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

/// Map a BorderSideWidth keyword or length to its snapped px value.
fn border_width(value: ExtValue) -> Option<ExtValue> {
    let px = match value {
        ExtValue::Keyword("thin") => 1.0,
        ExtValue::Keyword("medium") => 3.0,
        ExtValue::Keyword("thick") => 5.0,
        ExtValue::Px(px) => snap_border_width(px),
        _ => return None,
    };
    Some(ExtValue::Px(px))
}

/// Round down to device pixels at dpr 1, as snap_as_border_width does.
fn snap_border_width(px: f32) -> f32 {
    if px == 0.0 {
        return 0.0;
    }
    let au = (px * 60.0).round();
    ((au / 60.0).floor() * 60.0).max(60.0) / 60.0
}

#[derive(Clone, Copy)]
enum CounterKind {
    Increment,
    Reset,
    Set,
}

impl CounterKind {
    fn default_value(self) -> i32 {
        match self {
            Self::Increment => 1,
            Self::Reset | Self::Set => 0,
        }
    }

    fn allows_reversed(self) -> bool {
        matches!(self, Self::Reset)
    }
}

fn counter_increment(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_counters(input, pool, ctx, CounterKind::Increment)
}

fn counter_reset(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_counters(input, pool, ctx, CounterKind::Reset)
}

fn counter_set(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    parse_counters(input, pool, ctx, CounterKind::Set)
}

/// Parse a counter list into the flat space-separated text of CounterPair ToCss.
fn parse_counters(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    kind: CounterKind,
) -> Option<ExtValue> {
    let start = input.save();
    if parse_part(&COUNTER_NONE, input, pool, ctx).is_some() {
        return Some(ExtValue::Keyword("none"));
    }
    input.restore(start);
    let mut items: Vec<ExtValue> = Vec::new();
    let mut pairs = 0usize;
    while pairs < MAX_ITEMS {
        let Some((name, reversed)) = next_counter_name(kind, input, pool, ctx) else {
            break;
        };
        let value = next_counter_value(input, pool, ctx, kind, reversed);
        items.push(name);
        if !(reversed && value == i32::MIN) {
            items.push(ExtValue::Integer(value));
        }
        pairs += 1;
    }
    if pairs == 0 {
        return None;
    }
    Some(ExtValue::List {
        sep: Sep::Space,
        items: items.into_boxed_slice(),
    })
}

fn next_counter_name(
    kind: CounterKind,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(ExtValue, bool)> {
    let mark = input.save();
    if kind.allows_reversed() {
        if let Some(value) = parse_part(&COUNTER_REVERSED, input, pool, ctx) {
            return Some((value, true));
        }
        input.restore(mark);
    }
    if let Some(value) = parse_part(&COUNTER_NAME, input, pool, ctx) {
        return Some((value, false));
    }
    input.restore(mark);
    None
}

fn next_counter_value(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    kind: CounterKind,
    reversed: bool,
) -> i32 {
    let mark = input.save();
    if let Some(ExtValue::Integer(value)) = parse_part(&COUNTER_INTEGER, input, pool, ctx) {
        if value == i32::MIN {
            return i32::MIN + 1;
        }
        return value;
    }
    input.restore(mark);
    if reversed {
        return i32::MIN;
    }
    kind.default_value()
}

/// Map a paper size and optional orientation to its two px edges.
fn paper_px(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let mut paper = None;
    let mut landscape = false;
    for item in items.iter() {
        let ExtValue::Keyword(name) = item else {
            continue;
        };
        if *name == "landscape" {
            landscape = true;
            continue;
        }
        if let Some(&(_, long, short)) = PAPER_EDGES.iter().find(|row| row.0 == *name) {
            paper = Some((long, short));
        }
    }
    let (long, short) = paper?;
    let (width, height) = if landscape {
        (long, short)
    } else {
        (short, long)
    };
    Some(space_px(width, height))
}

/// Map one or two lengths to a Size2D text, dropping an equal height.
fn size_2d(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    match items.as_ref() {
        [ExtValue::Px(width), ExtValue::Px(height)] => Some(space_px(*width, *height)),
        [ExtValue::Px(width)] => Some(space_px(*width, *width)),
        _ => None,
    }
}

fn space_px(width: f32, height: f32) -> ExtValue {
    let mut items = vec![ExtValue::Px(width)];
    if width != height {
        items.push(ExtValue::Px(height));
    }
    ExtValue::List {
        sep: Sep::Space,
        items: items.into_boxed_slice(),
    }
}

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::computed::StylePool;
    use crate::limits::StyleLimits;
    use crate::properties::ext::{parse, ExtCtx};
    use crate::properties::property_meta;
    use crate::values::calc::EvalContext;

    fn text(property: &str, input: &str) -> Option<String> {
        let row = ROWS
            .iter()
            .find(|row| property_meta(row.id).name == property)?;
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: crate::computed::WritingMode::HorizontalTb,
        };
        let mut pool = StylePool::new();
        let value = parse(row.syntax, input, &mut pool, &ctx)?;
        let mut out = String::new();
        value.write(&pool, &mut out);
        Some(out)
    }

    #[test]
    fn computed_values_match_stylo() {
        // Inputs and expected texts from /tmp/audit/fails/<property>.tsv and Stylo's ToCss.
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
            ("page-orientation", "upright", Some("upright")),
            ("page-orientation", "rotate-left", Some("rotate-left")),
            ("page-orientation", "rotate-right", Some("rotate-right")),
            ("page-orientation", "landscape", None),
            ("page-orientation", "upright rotate-left", None),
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
            ("size", "auto", Some("auto")),
            ("size", "portrait", Some("portrait")),
            ("size", "landscape", Some("landscape")),
            ("size", "a4", Some("793.7008px 1122.5198px")),
            ("size", "a4 landscape", Some("1122.5198px 793.7008px")),
            ("size", "portrait letter", Some("816px 1056px")),
            ("size", "10px", Some("10px")),
            ("size", "10px 20px", Some("10px 20px")),
            ("size", "10px 10px", Some("10px")),
            ("size", "20em", Some("320px")),
            ("size", "-5px", None),
            ("size", "10px 20px 30px", None),
        ];
        for (property, input, expected) in cases {
            assert_eq!(
                text(property, input).as_deref(),
                *expected,
                "{property}: {input}"
            );
        }
    }
}
