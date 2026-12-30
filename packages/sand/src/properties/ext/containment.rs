// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Containment, fragmentation, counters, paged media and reading-order longhands.
//! Grammars and computed text follow Stylo's servo build: longhands.toml plus
//! values/specified, values/computed and values/generics.

use super::syntax::{rows, space_repeat};
use super::{
    ExtRow, ExtValue, Sep, Syntax, AUTO, AUTO_NONE, IDENT_ANY, INTEGER_ANY, LENGTH_ANY,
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
pub(super) static COLUMN_RULE_WIDTH: Syntax = Syntax::Map(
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

/// Counter parts: none, <custom-ident> <integer>?. Chrome has no `reversed()`.
static COUNTER_NAME: Syntax = Syntax::Ident { not: &["none"] };
static COUNTER_NAME_PAIR: Syntax =
    Syntax::Seq(Sep::Space, &[COUNTER_NAME, Syntax::Opt(&INTEGER_ANY)]);
static COUNTER_INCREMENT_PAIR: Syntax = Syntax::Map(&COUNTER_NAME_PAIR, counter_increment_pair);
static COUNTER_SET_PAIR: Syntax = Syntax::Map(&COUNTER_NAME_PAIR, counter_zero_pair);
static COUNTER_RESET_PAIR: Syntax = Syntax::Map(&COUNTER_NAME_PAIR, counter_zero_pair);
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

fn counter_zero_pair(value: ExtValue) -> Option<ExtValue> {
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
mod tests;
