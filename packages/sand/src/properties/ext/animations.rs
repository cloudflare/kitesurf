// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Animation, transition, view-transition and will-change longhands.

use std::borrow::Cow;

use crate::computed::types::LengthPct;
use crate::computed::StylePool;
use crate::properties::{lookup_property, property_meta, shorthand_longhands, PropertyId};
use crate::syntax::tokenizer::unescape_css;
use crate::values::calc::{eval_math_number, parse_length_or_pct_tree, CalcLength};

use super::syntax::{
    comma_repeat, find_ci, is_reserved_ident, parse_part, rows, space_repeat, ComponentKind,
    ExtCtx, Input, Syntax,
};
use super::value::{ExtValue, Sep};
use super::{ExtRow, AUTO, IDENT_ANY, NONE, NUMBER_ANY, NUMBER_NON_NEGATIVE, PERCENT_ANY, STR};

const STEP_POSITIONS: &[&str] = &[
    "jump-start",
    "jump-end",
    "jump-none",
    "jump-both",
    "start",
    "end",
];
const TIMING_KEYWORDS: &[&str] = &["linear", "ease", "ease-in", "ease-out", "ease-in-out"];

const fn list(item: &'static Syntax) -> Syntax {
    comma_repeat(item, usize::MAX)
}

const fn space_list(item: &'static Syntax) -> Syntax {
    space_repeat(item, usize::MAX)
}

static TIMING_FUNCTION: Syntax = Syntax::Custom(parse_timing_function);
static KEYFRAMES_NAME: Syntax = Syntax::OneOf(&[
    Syntax::Map(&STR, keyframes_str),
    Syntax::Keywords(&["none"]),
    Syntax::Ident { not: &[] },
]);
static TRANSITION_PROPERTY: Syntax = Syntax::Map(&IDENT_ANY, transition_property);
static WILL_CHANGE_IDENT: Syntax = Syntax::Ident {
    not: &["will-change", "none", "all", "auto"],
};
static CLASS_IDENT: Syntax = Syntax::Ident { not: &["none"] };
static VIEW_TRANSITION_NAME: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["none", "match-element"]),
    Syntax::Ident { not: &["auto"] },
]);

static COMPOSITION: Syntax = list(&Syntax::Keywords(&["replace", "add", "accumulate"]));
static DELAY: Syntax = list(&Syntax::Time { min: f32::MIN });
static DIRECTION: Syntax = list(&Syntax::Keywords(&[
    "normal",
    "reverse",
    "alternate",
    "alternate-reverse",
]));
static DURATION_ITEM: Syntax =
    Syntax::OneOf(&[Syntax::Map(&AUTO, auto_duration), Syntax::Time { min: 0.0 }]);
static DURATION: Syntax = list(&DURATION_ITEM);
static TRANSITION_DURATION_ITEM: Syntax = Syntax::Time { min: 0.0 };
static TRANSITION_DURATION: Syntax = list(&TRANSITION_DURATION_ITEM);
static FILL_MODE: Syntax = list(&Syntax::Keywords(&[
    "none",
    "forwards",
    "backwards",
    "both",
]));
static ITERATION_ITEM: Syntax =
    Syntax::OneOf(&[Syntax::Keywords(&["infinite"]), NUMBER_NON_NEGATIVE]);
static ITERATION: Syntax = list(&ITERATION_ITEM);
static NAME: Syntax = list(&KEYFRAMES_NAME);
static PLAY_STATE: Syntax = list(&Syntax::Keywords(&["running", "paused"]));
static TIMING_FUNCTIONS: Syntax = list(&TIMING_FUNCTION);
static BEHAVIOR: Syntax = list(&Syntax::Keywords(&["normal", "allow-discrete"]));
static PROPERTY: Syntax = Syntax::OneOf(&[NONE, list(&TRANSITION_PROPERTY)]);
static CLASS: Syntax = Syntax::OneOf(&[NONE, space_list(&CLASS_IDENT)]);
static WILL_CHANGE: Syntax = Syntax::OneOf(&[AUTO, list(&WILL_CHANGE_IDENT)]);

static RANGE_LP_VALUE: Syntax = Syntax::LengthPct {
    min: f32::NEG_INFINITY,
};
static RANGE_LP: Syntax = Syntax::Custom(parse_range_lp);
pub(super) static RANGE_ITEM: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["normal"]),
    Syntax::Seq(
        Sep::Space,
        &[
            Syntax::Keywords(&[
                "cover",
                "contain",
                "entry",
                "exit",
                "entry-crossing",
                "exit-crossing",
                "scroll",
            ]),
            Syntax::Opt(&RANGE_LP),
        ],
    ),
    Syntax::Custom(parse_range_lp),
]);
pub(super) static RANGE_START_ITEM: Syntax = Syntax::Map(&RANGE_ITEM, range_start);
pub(super) static RANGE_END_ITEM: Syntax = Syntax::Map(&RANGE_ITEM, range_end);

fn range_value(value: ExtValue, default_pct: f32) -> ExtValue {
    let replacement = match &value {
        ExtValue::List { items, .. } => match &items[..] {
            [ExtValue::Keyword(name)] => Some(ExtValue::Keyword(name)),
            [name, ExtValue::LengthPct(LengthPct::Pct(p))] if (*p - default_pct).abs() < 1e-6 => {
                Some(name.clone())
            }
            _ => None,
        },
        _ => None,
    };
    replacement.unwrap_or(value)
}

pub(super) fn range_start(value: ExtValue) -> Option<ExtValue> {
    Some(range_value(value, 0.0))
}

pub(super) fn range_end(value: ExtValue) -> Option<ExtValue> {
    Some(range_value(value, 100.0))
}

fn parse_range_lp(inp: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let pct_zero = inp.peek().is_some_and(|component| {
        component.kind() == ComponentKind::Function && component.text().contains('%')
    });
    match parse_part(&RANGE_LP_VALUE, inp, pool, ctx)? {
        ExtValue::LengthPct(LengthPct::Px(0.0)) if pct_zero => {
            Some(ExtValue::LengthPct(LengthPct::Pct(0.0)))
        }
        value => Some(value),
    }
}
static RANGE_START: Syntax = list(&RANGE_START_ITEM);
static RANGE_END: Syntax = list(&RANGE_END_ITEM);

pub static ROWS: &[ExtRow] = rows! {
    AnimationRangeEnd => "normal", RANGE_END;
    AnimationRangeStart => "normal", RANGE_START;
    AnimationComposition => "replace", COMPOSITION;
    AnimationDelay => "0s", DELAY;
    AnimationDirection => "normal", DIRECTION;
    AnimationDuration => "0s", DURATION;
    AnimationFillMode => "none", FILL_MODE;
    AnimationIterationCount => "1", ITERATION;
    AnimationName => "none", NAME;
    AnimationPlayState => "running", PLAY_STATE;
    AnimationTimingFunction => "ease", TIMING_FUNCTIONS;
    TransitionBehavior => "normal", BEHAVIOR;
    TransitionDelay => "0s", DELAY;
    TransitionDuration => "0s", TRANSITION_DURATION;
    TransitionProperty => "all", PROPERTY;
    TransitionTimingFunction => "ease", TIMING_FUNCTIONS;
    ViewTransitionClass => "none", CLASS;
    ViewTransitionName => "none", VIEW_TRANSITION_NAME;
    WillChange => "auto", WILL_CHANGE;
};
/// `auto` resolves to 0s while animation-timeline is the initial single auto.
fn auto_duration(value: ExtValue) -> Option<ExtValue> {
    match value {
        ExtValue::Keyword("auto") => Some(ExtValue::Time(0.0)),
        _ => None,
    }
}

fn take_ident<'a>(inp: &mut Input<'a>) -> Option<Cow<'a, str>> {
    let component = inp.peek()?;
    if component.kind() != ComponentKind::Ident {
        return None;
    }
    inp.next_component()?;
    Some(unescape_css(component.text()))
}

fn enter_function<'a>(inp: &mut Input<'a>) -> Option<(Cow<'a, str>, Input<'a>)> {
    let component = inp.peek()?;
    if component.kind() != ComponentKind::Function {
        return None;
    }
    inp.next_component()?;
    let name = unescape_css(component.name());
    Some((name, inp.enter(component)?))
}

#[inline(never)]
fn parse_number(inp: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<f32> {
    match parse_part(&NUMBER_ANY, inp, pool, ctx)? {
        ExtValue::Number(value) => Some(value),
        _ => None,
    }
}

fn try_percent(inp: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<f32> {
    let mark = inp.save();
    match parse_part(&PERCENT_ANY, inp, pool, ctx) {
        Some(ExtValue::Percent(value)) => return Some(value / 100.0),
        _ => inp.restore(mark),
    }
    let component = inp.peek()?;
    if component.kind() != ComponentKind::Function || !component.text().contains('%') {
        return None;
    }
    let pct = match parse_length_or_pct_tree(component.text(), ctx.eval, ctx.limits)? {
        CalcLength::Pct(pct) => pct,
        CalcLength::Px(0.0) => 0.0,
        _ => return None,
    };
    inp.next_component()?;
    Some(pct / 100.0)
}

fn expect_comma(inp: &mut Input<'_>) -> Option<()> {
    if inp.peek()?.kind() != ComponentKind::Delim(',') {
        return None;
    }
    inp.next_component()?;
    Some(())
}

fn keyframes_str(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::Str(text) = value else {
        return None;
    };
    if text.is_empty() {
        return None;
    }
    if is_reserved_ident(&text) || crate::ascii::eq_ci(&text, "none") {
        return Some(ExtValue::Str(text));
    }
    Some(ExtValue::Ident(text))
}

fn transition_property(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::Ident(ident) = &value else {
        return None;
    };
    if ident.starts_with("--") {
        return Some(value);
    }
    if let Some(id) = lookup_property(ident).filter(|id| *id != PropertyId::Custom) {
        return Some(ExtValue::Ident(property_meta(id).name().into()));
    }
    if let Some((name, _)) = shorthand_longhands(ident) {
        return Some(ExtValue::Ident(name.into()));
    }
    if crate::ascii::eq_ci(ident, "none") {
        return None;
    }
    Some(value)
}

fn steps_value(count: i32, position: &'static str) -> ExtValue {
    let args = if position == "end" || position == "jump-end" {
        ExtValue::Integer(count)
    } else {
        ExtValue::List {
            sep: Sep::Comma,
            items: Box::new([ExtValue::Integer(count), ExtValue::Keyword(position)]),
        }
    };
    ExtValue::Func {
        name: "steps",
        args: Box::new(args),
    }
}

fn parse_timing_function(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if inp.peek()?.kind() != ComponentKind::Function {
        let ident = take_ident(inp)?;
        if let Some(keyword) = find_ci(TIMING_KEYWORDS, &ident) {
            return Some(ExtValue::Keyword(keyword));
        }
        if crate::ascii::eq_ci(&ident, "step-start") {
            return Some(steps_value(1, "start"));
        }
        if crate::ascii::eq_ci(&ident, "step-end") {
            return Some(steps_value(1, "end"));
        }
        return None;
    }
    let (name, mut inner) = enter_function(inp)?;
    let value = if crate::ascii::eq_ci(&name, "cubic-bezier") {
        parse_cubic_bezier(&mut inner, pool, ctx)?
    } else if crate::ascii::eq_ci(&name, "steps") {
        parse_steps(&mut inner, ctx)?
    } else if crate::ascii::eq_ci(&name, "linear") {
        parse_linear(&mut inner, pool, ctx)?
    } else {
        return None;
    };
    if inner.peek().is_some() {
        return None;
    }
    Some(value)
}

#[inline(never)]
fn parse_cubic_bezier(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mut nums = [0.0f32; 4];
    for (i, slot) in nums.iter_mut().enumerate() {
        if i > 0 {
            expect_comma(inp)?;
        }
        *slot = parse_number(inp, pool, ctx)?;
    }
    let [x1, _, x2, _] = nums;
    if !(0.0..=1.0).contains(&x1) || !(0.0..=1.0).contains(&x2) {
        return None;
    }
    let items = Box::new(nums.map(ExtValue::Number));
    Some(ExtValue::Func {
        name: "cubic-bezier",
        args: Box::new(ExtValue::List {
            sep: Sep::Comma,
            items,
        }),
    })
}

/// The first `steps()` argument: a literal is range-checked, a math function is clamped.
enum StepCount {
    Literal(i32),
    Math(f32),
}

fn parse_step_count(inp: &mut Input<'_>, ctx: &ExtCtx<'_>) -> Option<StepCount> {
    let component = inp.next_component()?;
    match component.kind() {
        ComponentKind::Number if component.is_int() => {
            component.text().parse().ok().map(StepCount::Literal)
        }
        ComponentKind::Function => {
            let value = eval_math_number(component.text(), ctx.eval, ctx.limits)?;
            Some(StepCount::Math(value as f32))
        }
        _ => None,
    }
}

#[inline(never)]
fn parse_steps(inp: &mut Input<'_>, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let count = parse_step_count(inp, ctx)?;
    let mut position = "end";
    if inp
        .peek()
        .is_some_and(|component| component.kind() == ComponentKind::Delim(','))
    {
        inp.next_component()?;
        let ident = take_ident(inp)?;
        position = find_ci(STEP_POSITIONS, &ident)?;
    }
    let jump_none = position == "jump-none";
    let min = 1 + i32::from(jump_none);
    let count = match count {
        StepCount::Literal(count) if count >= min => count,
        StepCount::Literal(_) => return None,
        // WPT timing-functions-syntax-invalid.html rejects NaN here.
        StepCount::Math(value) if value.is_nan() && jump_none => return None,
        StepCount::Math(value) => ((value + 0.5).floor() as i32).max(min),
    };
    Some(steps_value(count, position))
}

#[derive(Clone, Copy)]
struct LinearStop {
    x: Option<f32>,
    y: f32,
}

fn push_stop(stops: &mut Vec<LinearStop>, largest: &mut Option<f32>, y: f32, x: Option<f32>) {
    let x = match x {
        Some(x) if x.is_finite() => x,
        _ if stops.is_empty() => 0.0,
        _ => {
            stops.push(LinearStop { x: None, y });
            return;
        }
    };
    let x = largest.map_or(x, |previous| x.max(previous));
    *largest = Some(x);
    stops.push(LinearStop { x: Some(x), y });
}

fn parse_linear_stop(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    stops: &mut Vec<LinearStop>,
    largest: &mut Option<f32>,
) -> Option<()> {
    let mut start = try_percent(inp, pool, ctx);
    let mut end = try_percent(inp, pool, ctx);
    let y = parse_number(inp, pool, ctx)?;
    if start.is_none() {
        start = try_percent(inp, pool, ctx);
        end = try_percent(inp, pool, ctx);
    }
    push_stop(stops, largest, y, start);
    if let Some(x) = end {
        push_stop(stops, largest, y, Some(x));
    }
    Some(())
}

fn build_linear(mut stops: Vec<LinearStop>, largest: Option<f32>) -> Option<Vec<(f32, f32)>> {
    let first = *stops.first()?;
    if stops.len() == 1 {
        return Some(vec![(first.y, 0.0)]);
    }
    let last_x = largest.filter(|x| *x > 1.0).unwrap_or(1.0);
    if let Some(last) = stops.last_mut() {
        if last.x.is_none() {
            last.x = Some(last_x);
        }
    }
    let mut result: Vec<(f32, f32)> = Vec::with_capacity(stops.len());
    result.push((first.y, first.x?));
    for (i, stop) in stops.iter().enumerate().skip(1) {
        let Some(x) = stop.x else { continue };
        let divisor = i - result.len() + 1;
        if divisor != 1 {
            let start_x = result.last()?.1;
            let increment = (x - start_x) / divisor as f32;
            let pending: Vec<(f32, f32)> = stops
                .get(result.len()..i)?
                .iter()
                .enumerate()
                .map(|(j, s)| (s.y, increment * (j + 1) as f32 + start_x))
                .collect();
            result.extend(pending);
        }
        result.push((stop.y, x));
    }
    Some(result)
}

#[inline(never)]
fn parse_linear(inp: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let mut stops: Vec<LinearStop> = Vec::new();
    let mut largest: Option<f32> = None;
    let mut count = 0usize;
    loop {
        if inp.is_empty() {
            return None;
        }
        parse_linear_stop(inp, pool, ctx, &mut stops, &mut largest)?;
        count += 1;
        if inp.is_empty() {
            break;
        }
        expect_comma(inp)?;
    }
    if count < 2 {
        return None;
    }
    let entries = build_linear(stops, largest)?;
    Some(ExtValue::Linear(entries.into_boxed_slice()))
}

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::properties::ext::check_id_cases;
    use crate::properties::PropertyId;

    // Expected texts are Stylo's computed values.
    #[test]
    fn animation_values_match_stylo() {
        use PropertyId::*;
        let cases: &[(PropertyId, &str, Option<&str>)] = &[
            (AnimationComposition, "REPLACE", Some("replace")),
            (
                AnimationComposition,
                "add, accumulate, replace",
                Some("add, accumulate, replace"),
            ),
            (AnimationComposition, "accumulate", Some("accumulate")),
            (AnimationComposition, "auto", None),
            (AnimationComposition, "add replace", None),
            (AnimationDelay, "-500ms", Some("-0.5s")),
            (AnimationDelay, "5s, 0.5s", Some("5s, 0.5s")),
            (
                AnimationDelay,
                "calc(10s + (sign(1em - 100px) * 5s))",
                Some("5s"),
            ),
            (AnimationDelay, "0", None),
            (AnimationDelay, "1s 2s 3s", None),
            (
                AnimationDirection,
                "normal, reverse",
                Some("normal, reverse"),
            ),
            (
                AnimationDirection,
                "alternate-reverse",
                Some("alternate-reverse"),
            ),
            (AnimationDirection, "alternate", Some("alternate")),
            (AnimationDirection, "auto", None),
            (AnimationDirection, "normal reverse", None),
            (AnimationDuration, "auto, auto", Some("0s, 0s")),
            (AnimationDuration, "auto", Some("0s")),
            (
                AnimationDuration,
                "calc(10s + (sign(1em - 100px) * 5s))",
                Some("5s"),
            ),
            (AnimationDuration, "-3s", None),
            (AnimationDuration, "infinite", None),
            (AnimationFillMode, "none, forwards", Some("none, forwards")),
            (AnimationFillMode, "both", Some("both")),
            (AnimationFillMode, "backwards", Some("backwards")),
            (AnimationFillMode, "auto", None),
            (AnimationFillMode, "forwards backwards", None),
            (
                AnimationIterationCount,
                "0, infinite, 3",
                Some("0, infinite, 3"),
            ),
            (AnimationIterationCount, "4.5", Some("4.5")),
            (AnimationIterationCount, "infinite", Some("infinite")),
            (AnimationIterationCount, "-2", None),
            (AnimationIterationCount, "3 4", None),
            (AnimationName, "none", Some("none")),
            (AnimationName, "\"revert-layer\"", Some("\"revert-layer\"")),
            (
                AnimationName,
                "\"none\", \"INITIAL\", \"inherit\"",
                Some("\"none\", \"INITIAL\", \"inherit\""),
            ),
            (AnimationName, "Both", Some("Both")),
            (AnimationName, "ease-in", Some("ease-in")),
            (AnimationName, "12", None),
            (AnimationName, "one two", None),
            (AnimationName, "default, two", None),
            (
                AnimationPlayState,
                "running, paused",
                Some("running, paused"),
            ),
            (AnimationPlayState, "paused", Some("paused")),
            (AnimationPlayState, "running", Some("running")),
            (AnimationPlayState, "auto", None),
            (AnimationPlayState, "paused running", None),
            (AnimationTimingFunction, "ease", Some("ease")),
            (
                AnimationTimingFunction,
                "linear, ease-in",
                Some("linear, ease-in"),
            ),
            (
                AnimationTimingFunction,
                "steps(2, start)",
                Some("steps(2, start)"),
            ),
            (
                AnimationTimingFunction,
                "steps(2, jump-end)",
                Some("steps(2)"),
            ),
            (
                AnimationTimingFunction,
                "steps(calc(-10), start)",
                Some("steps(1, start)"),
            ),
            (
                AnimationTimingFunction,
                "steps(calc(1), jump-none)",
                Some("steps(2, jump-none)"),
            ),
            (AnimationTimingFunction, "steps(0, start)", None),
            (AnimationTimingFunction, "steps(calc(0/0), jump-none)", None),
            (
                AnimationTimingFunction,
                "steps(calc(5 / 2), start)",
                Some("steps(3, start)"),
            ),
            (
                AnimationTimingFunction,
                "step-start",
                Some("steps(1, start)"),
            ),
            (AnimationTimingFunction, "step-end", Some("steps(1)")),
            (
                AnimationTimingFunction,
                "cubic-bezier(0.1, 0.2, 0.8, 0.9)",
                Some("cubic-bezier(0.1, 0.2, 0.8, 0.9)"),
            ),
            (
                AnimationTimingFunction,
                "linear(0% 50% 0, 50% 100% 1)",
                Some("linear(0 0%, 0 50%, 1 50%, 1 100%)"),
            ),
            (
                AnimationTimingFunction,
                "linear(0, 0.5 25% 75%, 1 100% 100%)",
                Some("linear(0 0%, 0.5 25%, 0.5 75%, 1 100%, 1 100%)"),
            ),
            (
                AnimationTimingFunction,
                "linear(0 calc(50% - 50%), 0 calc(50% + 50%))",
                Some("linear(0 0%, 0 100%)"),
            ),
            (
                AnimationTimingFunction,
                "linear(0 calc(50%), 0 100%)",
                Some("linear(0 50%, 0 100%)"),
            ),
            (AnimationTimingFunction, "steps(3.3, end)", None),
            (AnimationTimingFunction, "steps(1, jump-none)", None),
            (AnimationTimingFunction, "linear(0%, 100%)", None),
            (AnimationTimingFunction, "linear(0)", None),
            (AnimationTimingFunction, "cubic-bezier(1, 2, 3)", None),
            (AnimationTimingFunction, "cubic-bezier(2, 2, 3, 4)", None),
            (AnimationTimingFunction, "linear(0% 0 50%, 1)", None),
            (TransitionBehavior, "normal", Some("normal")),
            (TransitionBehavior, "allow-discrete", Some("allow-discrete")),
            (
                TransitionBehavior,
                "normal, allow-discrete",
                Some("normal, allow-discrete"),
            ),
            (TransitionBehavior, "auto", None),
            (TransitionBehavior, "normal allow-discrete", None),
            (TransitionDelay, "-500ms", Some("-0.5s")),
            (TransitionDelay, "500ms, 1s", Some("0.5s, 1s")),
            (
                TransitionDelay,
                "calc(10s + (sign(1em - 100px) * 5s))",
                Some("5s"),
            ),
            (TransitionDelay, "0", None),
            (TransitionDelay, "500ms 0.5s", None),
            (TransitionDuration, "500ms", Some("0.5s")),
            (TransitionDuration, "1s, 0s", Some("1s, 0s")),
            (TransitionDuration, "auto", None),
            (TransitionDuration, "-500ms", None),
            (TransitionDuration, "infinite", None),
            (TransitionProperty, "none", Some("none")),
            (TransitionProperty, "one", Some("one")),
            (
                TransitionProperty,
                "one, two, three",
                Some("one, two, three"),
            ),
            (
                TransitionProperty,
                "ALL, INVALID, SYNTAX, SRC",
                Some("all, INVALID, SYNTAX, SRC"),
            ),
            (TransitionProperty, "width, all", Some("width, all")),
            (
                TransitionProperty,
                "left, top, right, bottom",
                Some("left, top, right, bottom"),
            ),
            (TransitionProperty, "none, one", None),
            (TransitionProperty, "one two three", None),
            (TransitionProperty, "1, 2, 3", None),
            (TransitionTimingFunction, "ease", Some("ease")),
            (
                TransitionTimingFunction,
                "steps(2, start)",
                Some("steps(2, start)"),
            ),
            (
                TransitionTimingFunction,
                "linear(0 0% 50%, 1 50% 100%)",
                Some("linear(0 0%, 0 50%, 1 50%, 1 100%)"),
            ),
            (TransitionTimingFunction, "auto", None),
            (TransitionTimingFunction, "ease-in ease-out", None),
            (ViewTransitionClass, "none", Some("none")),
            (ViewTransitionClass, "foo", Some("foo")),
            (ViewTransitionClass, "foo bar", Some("foo bar")),
            (ViewTransitionClass, "foo bar baz", Some("foo bar baz")),
            (ViewTransitionClass, "default", None),
            (ViewTransitionClass, "foo none", None),
            (ViewTransitionClass, "foo 12px", None),
            (ViewTransitionName, "none", Some("none")),
            (ViewTransitionName, "foo", Some("foo")),
            (ViewTransitionName, "maTch-element", Some("match-element")),
            (ViewTransitionName, "auto", None),
            (ViewTransitionName, "default", None),
            (ViewTransitionName, "\"foo\"", None),
            (WillChange, "auto", Some("auto")),
            (WillChange, "transform, opacity", Some("transform, opacity")),
            (WillChange, "--var", Some("--var")),
            (WillChange, "TRANSFORM", Some("TRANSFORM")),
            (WillChange, "auto, transform", None),
            (WillChange, "contents auto", None),
            (WillChange, "will-change", None),
            (WillChange, "default", None),
        ];
        check_id_cases(ROWS, cases);
    }

    #[test]
    fn row_grammar_cases() {
        use PropertyId::*;
        let cases: &[(PropertyId, &str, Option<&str>)] = &[
            (AnimationRangeStart, "normal", Some("normal")),
            (AnimationRangeStart, "Normal", Some("normal")),
            (AnimationRangeStart, "cover", Some("cover")),
            (AnimationRangeStart, "entry 20%", Some("entry 20%")),
            (AnimationRangeStart, "ENTRY 20%", Some("entry 20%")),
            (AnimationRangeStart, "entry 0%", Some("entry")),
            (AnimationRangeStart, "cover 0%", Some("cover")),
            (AnimationRangeStart, "cover 100%", Some("cover 100%")),
            (AnimationRangeStart, "entry 0", Some("entry 0px")),
            (AnimationRangeStart, "entry -10%", Some("entry -10%")),
            (AnimationRangeStart, "entry 10px", Some("entry 10px")),
            (AnimationRangeStart, "entry calc(20%)", Some("entry 20%")),
            (AnimationRangeStart, "entry calc(0%)", Some("entry")),
            (AnimationRangeStart, "entry calc(100%)", Some("entry 100%")),
            (AnimationRangeStart, "entry calc(10% - 10%)", Some("entry")),
            (
                AnimationRangeStart,
                "entry-crossing 20%",
                Some("entry-crossing 20%"),
            ),
            (AnimationRangeStart, "20%", Some("20%")),
            (AnimationRangeStart, "0%", Some("0%")),
            (AnimationRangeStart, "0", Some("0px")),
            (AnimationRangeStart, "10px", Some("10px")),
            (AnimationRangeStart, "cover 50%", Some("cover 50%")),
            (AnimationRangeStart, "scroll", Some("scroll")),
            (AnimationRangeStart, "scroll 20%", Some("scroll 20%")),
            (AnimationRangeStart, "scroll scroll", None),
            (
                AnimationRangeStart,
                "entry-crossing 30%, exit 60%",
                Some("entry-crossing 30%, exit 60%"),
            ),
            (AnimationRangeStart, "normal, entry", Some("normal, entry")),
            (
                AnimationRangeStart,
                "entry 20%, 30%",
                Some("entry 20%, 30%"),
            ),
            (AnimationRangeStart, "entry 20% extra", None),
            (AnimationRangeStart, "entry 20% 30%", None),
            (AnimationRangeStart, "20% 30%", None),
            (AnimationRangeStart, "entry normal", None),
            (AnimationRangeStart, "normal 20%", None),
            (AnimationRangeStart, "entry,", None),
            (AnimationRangeStart, "bogus", None),
            (AnimationRangeStart, "\"entry\"", None),
            (AnimationRangeStart, "inherit", None),
            (AnimationRangeStart, "initial", None),
            (AnimationRangeStart, "default", None),
            (AnimationRangeStart, "revert-layer", None),
            (AnimationRangeStart, "", None),
            (AnimationRangeEnd, "normal", Some("normal")),
            (AnimationRangeEnd, "contain 100%", Some("contain")),
            (AnimationRangeEnd, "exit 100%", Some("exit")),
            (AnimationRangeEnd, "scroll 100%", Some("scroll")),
            (AnimationRangeEnd, "cover 0%", Some("cover 0%")),
            (AnimationRangeEnd, "entry calc(100%)", Some("entry")),
            (AnimationRangeEnd, "entry calc(0%)", Some("entry 0%")),
            (
                AnimationRangeEnd,
                "exit 1%, cover 2%, contain 100%",
                Some("exit 1%, cover 2%, contain"),
            ),
            (AnimationRangeEnd, "100%", Some("100%")),
            (AnimationRangeEnd, "0%", Some("0%")),
            (
                AnimationRangeEnd,
                "exit, entry 50%",
                Some("exit, entry 50%"),
            ),
            (AnimationRangeEnd, "EXIT 50%", Some("exit 50%")),
            (AnimationRangeEnd, "entry 100% extra", None),
            (AnimationRangeEnd, "bogus", None),
            (AnimationRangeEnd, "inherit", None),
            (AnimationName, "none", Some("none")),
            (AnimationName, "NONE", Some("none")),
            (AnimationName, "foo", Some("foo")),
            (AnimationName, "FOO", Some("FOO")),
            (AnimationName, "foo-bar", Some("foo-bar")),
            (AnimationName, "--foo", Some("--foo")),
            (AnimationName, "auto", Some("auto")),
            (AnimationName, "\"none\"", Some("\"none\"")),
            (AnimationName, "\"NONE\"", Some("\"NONE\"")),
            (AnimationName, "\"foo\"", Some("foo")),
            (AnimationName, "\"FOO\"", Some("FOO")),
            (AnimationName, "\"default\"", Some("\"default\"")),
            (AnimationName, "\"\"", None),
            (AnimationName, "none, foo", Some("none, foo")),
            (AnimationName, "\"foo\", bar", Some("foo, bar")),
            (AnimationName, "foo,", None),
            (AnimationName, "none foo", None),
            (AnimationName, "12", None),
            (AnimationName, "1px", None),
            (AnimationName, "default", None),
            (AnimationName, "inherit", None),
            (AnimationName, "initial", None),
            (AnimationName, "unset", None),
            (AnimationName, "revert", None),
            (AnimationName, "revert-layer", None),
            (AnimationName, "", None),
            (TransitionProperty, "none", Some("none")),
            (TransitionProperty, "NONE", Some("none")),
            (TransitionProperty, "all", Some("all")),
            (TransitionProperty, "width", Some("width")),
            (TransitionProperty, "WIDTH", Some("width")),
            (TransitionProperty, "margin", Some("margin")),
            (TransitionProperty, "MARGIN", Some("margin")),
            (TransitionProperty, "border-radius", Some("border-radius")),
            (TransitionProperty, "--foo", Some("--foo")),
            (TransitionProperty, "--Foo", Some("--Foo")),
            (TransitionProperty, "--var, --var2", Some("--var, --var2")),
            (TransitionProperty, "foo", Some("foo")),
            (TransitionProperty, "FOO", Some("FOO")),
            (TransitionProperty, "all, width", Some("all, width")),
            (TransitionProperty, "none, foo", None),
            (TransitionProperty, "none foo", None),
            (TransitionProperty, "none, none", None),
            (TransitionProperty, "\"foo\"", None),
            (TransitionProperty, "12", None),
            (TransitionProperty, "margin,", None),
            (TransitionProperty, "default", None),
            (TransitionProperty, "initial", None),
            (TransitionProperty, "inherit", None),
            (TransitionProperty, "", None),
            (WillChange, "auto", Some("auto")),
            (WillChange, "AUTO", Some("auto")),
            (WillChange, "transform", Some("transform")),
            (WillChange, "--var, --var2", Some("--var, --var2")),
            (WillChange, "none", None),
            (WillChange, "all", None),
            (WillChange, "WILL-CHANGE", None),
            (WillChange, "none, transform", None),
            (WillChange, "auto auto", None),
            (WillChange, "transform 12px", None),
            (WillChange, "transform,", None),
            (WillChange, "\"transform\"", None),
            (WillChange, "inherit", None),
            (WillChange, "default", None),
            (WillChange, "", None),
            (ViewTransitionClass, "none", Some("none")),
            (ViewTransitionClass, "NONE", Some("none")),
            (ViewTransitionClass, "None", Some("none")),
            (ViewTransitionClass, "foo", Some("foo")),
            (ViewTransitionClass, "FOO", Some("FOO")),
            (ViewTransitionClass, "foo bar baz", Some("foo bar baz")),
            (ViewTransitionClass, "--foo", Some("--foo")),
            (ViewTransitionClass, "auto", Some("auto")),
            (ViewTransitionClass, "foo bar 12px", None),
            (ViewTransitionClass, "none foo", None),
            (ViewTransitionClass, "none, foo", None),
            (ViewTransitionClass, "foo, bar", None),
            (ViewTransitionClass, "\"foo\"", None),
            (ViewTransitionClass, "initial", None),
            (ViewTransitionClass, "inherit", None),
            (ViewTransitionClass, "default", None),
            (ViewTransitionClass, "", None),
            (ViewTransitionName, "none", Some("none")),
            (ViewTransitionName, "NONE", Some("none")),
            (ViewTransitionName, "match-element", Some("match-element")),
            (ViewTransitionName, "MATCH-ELEMENT", Some("match-element")),
            (ViewTransitionName, "foo", Some("foo")),
            (ViewTransitionName, "FOO", Some("FOO")),
            (ViewTransitionName, "--foo", Some("--foo")),
            (ViewTransitionName, "auto", None),
            (ViewTransitionName, "AUTO", None),
            (ViewTransitionName, "\"none\"", None),
            (ViewTransitionName, "match-element foo", None),
            (ViewTransitionName, "none, foo", None),
            (ViewTransitionName, "12", None),
            (ViewTransitionName, "1px", None),
            (ViewTransitionName, "initial", None),
            (ViewTransitionName, "inherit", None),
            (ViewTransitionName, "", None),
        ];
        check_id_cases(ROWS, cases);
    }

    #[test]
    fn timing_function_lists_keep_every_stop() {
        use crate::computed::{ExtId, StylePool, WritingMode};
        use crate::limits::StyleLimits;
        use crate::properties::ext::{self, ExtCtx, ExtValue};
        use crate::values::calc::EvalContext;
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: WritingMode::HorizontalTb,
            parent_ext: ExtId(0),
        };
        let mut pool = StylePool::new();
        let row = ext::row(PropertyId::AnimationTimingFunction).unwrap();
        let item = format!("linear({})", vec!["0"; 1024].join(","));
        let over = vec![item.as_str(); 17].join(",");
        let value = ext::parse(row.syntax, &over, &mut pool, &ctx).expect("stops above old cap");
        let ExtValue::List { items, .. } = value else {
            panic!("expected list");
        };
        assert_eq!(items.len(), 17);
        assert!(items
            .iter()
            .all(|item| matches!(item, ExtValue::Linear(stops) if stops.len() == 1024)));
        assert!(ext::parse(row.syntax, &item, &mut pool, &ctx).is_some());
    }

    #[test]
    fn animation_name_strings_serialize_as_escaped_identifiers() {
        use crate::properties::ext::render_text;
        let row = crate::properties::ext::row(PropertyId::AnimationName).unwrap();
        let render = |text| render_text(row, text);
        assert_eq!(
            render("\"multi word string\"").as_deref(),
            Some("multi\\ word\\ string")
        );
        assert_eq!(render("\"foo\"").as_deref(), Some("foo"));
        assert_eq!(render("\"none\"").as_deref(), Some("\"none\""));
        assert_eq!(render("\"\""), None);
    }

    #[test]
    fn linear_stops_are_compact_and_serialize_like_nested_lists() {
        use crate::computed::{ExtId, StylePool, WritingMode};
        use crate::limits::StyleLimits;
        use crate::properties::ext::{self, ExtCtx};
        use crate::values::calc::EvalContext;
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: WritingMode::HorizontalTb,
            parent_ext: ExtId(0),
        };
        let mut pool = StylePool::new();
        let row = ext::row(PropertyId::AnimationTimingFunction).unwrap();
        let item = format!("linear({})", vec!["0"; 1024].join(","));
        let text = vec![item.as_str(); 16].join(",");
        let value = ext::parse(row.syntax, &text, &mut pool, &ctx).expect("16 x 1024 stops");
        let mut out = String::new();
        value.write(&pool, &mut out);
        assert!(
            out.starts_with("linear(") && out.ends_with(')'),
            "{out:.40}"
        );
        let single =
            ext::parse(row.syntax, "linear(0, 0.5 50%, 1)", &mut pool, &ctx).expect("linear");
        let mut out = String::new();
        single.write(&pool, &mut out);
        assert_eq!(out, "linear(0 0%, 0.5 50%, 1 100%)");
    }
}
