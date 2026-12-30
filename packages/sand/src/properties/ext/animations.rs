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
mod tests;
