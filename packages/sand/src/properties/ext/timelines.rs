// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Scroll, view, trigger and transition timeline longhands.

use crate::computed::StylePool;
use crate::syntax::tokenizer::unescape_css;

use super::animations::{range_end, range_start, RANGE_END_ITEM, RANGE_ITEM, RANGE_START_ITEM};
use super::syntax::{comma_repeat, rows, try_part, ComponentKind, ExtCtx, Input, Syntax};
use super::value::{ExtValue, Sep};
use super::{ExtRow, AUTO, IDENT_ANY, LENGTH_PCT, NONE, NORMAL};

const fn list(item: &'static Syntax) -> Syntax {
    comma_repeat(item, usize::MAX)
}

static DASHED: Syntax = Syntax::Map(&IDENT_ANY, only_dashed);

/// Keep a `<dashed-ident>` (Stylo values/mod.rs DashedIdent::from_ident).
fn only_dashed(value: ExtValue) -> Option<ExtValue> {
    match &value {
        ExtValue::Ident(name) if name.starts_with("--") => Some(value),
        _ => None,
    }
}

static TIMELINE_NAME_ITEM: Syntax = Syntax::OneOf(&[NONE, DASHED]);
static TIMELINE_NAME: Syntax = list(&TIMELINE_NAME_ITEM);
static TIMELINE_AXIS_ITEM: Syntax = Syntax::Keywords(&["block", "inline", "x", "y"]);
static TIMELINE_AXIS: Syntax = list(&TIMELINE_AXIS_ITEM);
static TIMELINE_SCOPE: Syntax = Syntax::OneOf(&[NONE, comma_repeat(&DASHED, usize::MAX)]);
static TRIGGER_SCOPE: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["none", "all"]),
    comma_repeat(&DASHED, usize::MAX),
]);
static TIMELINE_INSET_SIDE: Syntax = Syntax::OneOf(&[AUTO, LENGTH_PCT]);
static TIMELINE_INSET_PAIR: Syntax = Syntax::PairDedup(&TIMELINE_INSET_SIDE);
static TIMELINE_INSET: Syntax = comma_repeat(&TIMELINE_INSET_PAIR, usize::MAX);
static INTEREST_DELAY: Syntax = Syntax::OneOf(&[NORMAL, Syntax::Time { min: 0.0 }]);
static VIEW_TRANSITION_SCOPE: Syntax = Syntax::Keywords(&["none", "all"]);
static VIEW_TRANSITION_GROUP: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["normal", "nearest", "contain"]),
    IDENT_ANY,
]);
static TRIGGER_BEHAVIOR: Syntax = Syntax::Keywords(&[
    "play",
    "pause",
    "reset",
    "play-once",
    "play-forwards",
    "play-backwards",
    "replay",
    "none",
]);
static TRIGGER_ATTACHMENT: Syntax = Syntax::Seq(
    Sep::Space,
    &[DASHED, TRIGGER_BEHAVIOR, Syntax::Opt(&TRIGGER_BEHAVIOR)],
);
static ANIMATION_TRIGGER_ITEM: Syntax = Syntax::OneOf(&[NONE, TRIGGER_ATTACHMENT]);
static ANIMATION_TRIGGER: Syntax = comma_repeat(&ANIMATION_TRIGGER_ITEM, usize::MAX);
static TRIGGER_SOURCE_FUNC: Syntax = Syntax::Custom(parse_scroll_or_view);
static TRIGGER_SOURCE_ITEM: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["none", "auto"]),
    DASHED,
    TRIGGER_SOURCE_FUNC,
]);
static TRIGGER_SOURCE: Syntax = comma_repeat(&TRIGGER_SOURCE_ITEM, usize::MAX);
static ACTIVATION_RANGE_START: Syntax = list(&RANGE_START_ITEM);
static ACTIVATION_RANGE_END: Syntax = list(&RANGE_END_ITEM);
static ACTIVE_RANGE_ITEM: Syntax = Syntax::OneOf(&[AUTO, RANGE_ITEM]);
static ACTIVE_RANGE_START_ITEM: Syntax = Syntax::Map(&ACTIVE_RANGE_ITEM, range_start);
static ACTIVE_RANGE_END_ITEM: Syntax = Syntax::Map(&ACTIVE_RANGE_ITEM, range_end);
static ACTIVE_RANGE_START: Syntax = list(&ACTIVE_RANGE_START_ITEM);
static ACTIVE_RANGE_END: Syntax = list(&ACTIVE_RANGE_END_ITEM);

pub static ROWS: &[ExtRow] = rows! {
    AnimationTimeline => "auto", TRIGGER_SOURCE;
    AnimationTrigger => "none", ANIMATION_TRIGGER;
    InterestDelayEnd => "normal", INTEREST_DELAY;
    InterestDelayStart => "normal", INTEREST_DELAY;
    ScrollTimelineAxis => "block", TIMELINE_AXIS;
    ScrollTimelineName => "none", TIMELINE_NAME;
    TimelineScope => "none", TIMELINE_SCOPE;
    TimelineTriggerActivationRangeEnd => "normal", ACTIVATION_RANGE_END;
    TimelineTriggerActivationRangeStart => "normal", ACTIVATION_RANGE_START;
    TimelineTriggerActiveRangeEnd => "auto", ACTIVE_RANGE_END;
    TimelineTriggerActiveRangeStart => "auto", ACTIVE_RANGE_START;
    TimelineTriggerName => "none", TIMELINE_NAME;
    TimelineTriggerSource => "auto", TRIGGER_SOURCE;
    TriggerScope => "none", TRIGGER_SCOPE;
    ViewTimelineAxis => "block", TIMELINE_AXIS;
    ViewTimelineInset => "auto", TIMELINE_INSET;
    ViewTimelineName => "none", TIMELINE_NAME;
    ViewTransitionGroup => "normal", VIEW_TRANSITION_GROUP;
    ViewTransitionScope => "none", VIEW_TRANSITION_SCOPE;
};

static SCROLLER: Syntax = Syntax::Keywords(&["root", "nearest", "self"]);

fn parse_scroll_or_view(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let component = inp.peek()?;
    if component.kind() != ComponentKind::Function {
        return None;
    }
    let name = unescape_css(component.name());
    let is_scroll = crate::ascii::eq_ci(&name, "scroll");
    if !is_scroll && !crate::ascii::eq_ci(&name, "view") {
        return None;
    }
    inp.next_component()?;
    let mut inner = inp.enter(component)?;
    let args = if is_scroll {
        parse_scroll_args(&mut inner, pool, ctx)?
    } else {
        parse_view_args(&mut inner, pool, ctx)?
    };
    if inner.peek().is_some() {
        return None;
    }
    Some(ExtValue::Func {
        name: if is_scroll { "scroll" } else { "view" },
        args: Box::new(args),
    })
}

fn parse_any_order_args(
    first: &'static Syntax,
    second: &'static Syntax,
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(Option<ExtValue>, Option<ExtValue>)> {
    let (mut left, mut right) = (None, None);
    while !inp.is_empty() {
        if left.is_none() {
            if let Some(value) = try_part(first, inp, pool, ctx) {
                left = Some(value);
                continue;
            }
        }
        if right.is_none() {
            if let Some(value) = try_part(second, inp, pool, ctx) {
                right = Some(value);
                continue;
            }
        }
        return None;
    }
    Some((left, right))
}

fn parse_scroll_args(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let (scroller, axis) = parse_any_order_args(&SCROLLER, &TIMELINE_AXIS_ITEM, inp, pool, ctx)?;
    let mut items = Vec::new();
    for (value, dropped) in [(scroller, "nearest"), (axis, "block")] {
        match value {
            Some(ExtValue::Keyword(word)) if word != dropped => {
                items.push(ExtValue::Keyword(word));
            }
            _ => {}
        }
    }
    Some(super::space_list(items))
}

fn parse_view_args(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let (axis, inset) =
        parse_any_order_args(&TIMELINE_AXIS_ITEM, &TIMELINE_INSET_PAIR, inp, pool, ctx)?;
    let mut items = Vec::new();
    match axis {
        Some(ExtValue::Keyword(word)) if word != "block" => items.push(ExtValue::Keyword(word)),
        _ => {}
    }
    if let Some(value) = inset.filter(|value| value != &ExtValue::Keyword("auto")) {
        items.push(value);
    }
    Some(super::space_list(items))
}
