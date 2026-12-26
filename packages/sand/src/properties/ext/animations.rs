// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Animation, transition, view-transition and will-change longhands.

use std::borrow::Cow;

use crate::computed::StylePool;
use crate::properties::{lookup_property, property_meta, shorthand_longhands, PropertyId};
use crate::syntax::tokenizer::unescape_css;
use crate::values::calc::eval_number;

use super::syntax::{is_reserved_ident, parse_part, ComponentKind, ExtCtx, Input, Syntax};
use super::value::{ExtValue, Sep};
use super::ExtRow;

const MAX_LIST: usize = 1024;

const STEP_POSITIONS: &[&str] = &[
    "jump-start",
    "jump-end",
    "jump-none",
    "jump-both",
    "start",
    "end",
];
const TIMING_KEYWORDS: &[&str] = &["linear", "ease", "ease-in", "ease-out", "ease-in-out"];

static NUMBER_ANY: Syntax = Syntax::Number {
    min: f32::MIN,
    max: f32::MAX,
};
static PERCENT_ANY: Syntax = Syntax::Percent { min: f32::MIN };
static STR: Syntax = Syntax::Str;

const fn list(item: &'static Syntax) -> Syntax {
    Syntax::Repeat {
        item,
        sep: Sep::Comma,
        min: 1,
        max: MAX_LIST,
    }
}

const fn space_list(item: &'static Syntax) -> Syntax {
    Syntax::Repeat {
        item,
        sep: Sep::Space,
        min: 1,
        max: MAX_LIST,
    }
}

static TIMING_FUNCTION: Syntax = Syntax::Custom(parse_timing_function);
static KEYFRAMES_NAME: Syntax = Syntax::Custom(parse_keyframes_name);
static TRANSITION_PROPERTY: Syntax = Syntax::Custom(parse_transition_property);
static WILL_CHANGE_IDENT: Syntax = Syntax::Custom(parse_will_change_ident);
static CLASS_IDENT: Syntax = Syntax::Custom(parse_view_transition_class_ident);
static VIEW_TRANSITION_NAME: Syntax = Syntax::Custom(parse_view_transition_name);

static COMPOSITION: Syntax = list(&Syntax::Keywords(&["replace", "add", "accumulate"]));
static DELAY: Syntax = list(&Syntax::Time { min: f32::MIN });
static DIRECTION: Syntax = list(&Syntax::Keywords(&[
    "normal",
    "reverse",
    "alternate",
    "alternate-reverse",
]));
static DURATION_ITEM: Syntax = Syntax::OneOf(&[
    Syntax::Map(&Syntax::Keywords(&["auto"]), auto_duration),
    Syntax::Time { min: 0.0 },
]);
static DURATION: Syntax = list(&DURATION_ITEM);
static FILL_MODE: Syntax = list(&Syntax::Keywords(&[
    "none",
    "forwards",
    "backwards",
    "both",
]));
static ITERATION_ITEM: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["infinite"]),
    Syntax::Number {
        min: 0.0,
        max: f32::MAX,
    },
]);
static ITERATION: Syntax = list(&ITERATION_ITEM);
static NAME: Syntax = list(&KEYFRAMES_NAME);
static PLAY_STATE: Syntax = list(&Syntax::Keywords(&["running", "paused"]));
static TIMING_FUNCTIONS: Syntax = list(&TIMING_FUNCTION);
static BEHAVIOR: Syntax = list(&Syntax::Keywords(&["normal", "allow-discrete"]));
static PROPERTY: Syntax = Syntax::OneOf(&[Syntax::Keywords(&["none"]), list(&TRANSITION_PROPERTY)]);
static CLASS: Syntax = Syntax::OneOf(&[Syntax::Keywords(&["none"]), space_list(&CLASS_IDENT)]);
static WILL_CHANGE: Syntax =
    Syntax::OneOf(&[Syntax::Keywords(&["auto"]), list(&WILL_CHANGE_IDENT)]);

static RANGE_NAME: Syntax = Syntax::Keywords(&[
    "cover",
    "contain",
    "entry",
    "exit",
    "entry-crossing",
    "exit-crossing",
]);
static RANGE_LP: Syntax = Syntax::LengthPct {
    min: f32::NEG_INFINITY,
};

fn parse_range_item(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    default_pct: f32,
) -> Option<ExtValue> {
    let mark = input.save();
    if let Some(ExtValue::Keyword(kw)) =
        parse_part(&Syntax::Keywords(&["normal"]), input, pool, ctx)
    {
        return Some(ExtValue::Keyword(kw));
    }
    input.restore(mark);
    if let Some(ExtValue::Keyword(name)) = parse_part(&RANGE_NAME, input, pool, ctx) {
        let m2 = input.save();
        if let Some(lp) = parse_part(&RANGE_LP, input, pool, ctx) {
            if matches!(lp, ExtValue::Percent(p) if (p - default_pct).abs() < 1e-6) {
                return Some(ExtValue::Keyword(name));
            }
            return Some(ExtValue::List {
                sep: Sep::Space,
                items: Box::new([ExtValue::Keyword(name), lp]),
            });
        }
        input.restore(m2);
        return Some(ExtValue::Keyword(name));
    }
    input.restore(mark);
    parse_part(&RANGE_LP, input, pool, ctx)
}

fn parse_range_start_item(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_range_item(input, pool, ctx, 0.0)
}

fn parse_range_end_item(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_range_item(input, pool, ctx, 100.0)
}

static RANGE_START_ITEM: Syntax = Syntax::Custom(parse_range_start_item);
static RANGE_END_ITEM: Syntax = Syntax::Custom(parse_range_end_item);
static RANGE_START: Syntax = list(&RANGE_START_ITEM);
static RANGE_END: Syntax = list(&RANGE_END_ITEM);

pub static ROWS: &[ExtRow] = &[
    ExtRow {
        id: PropertyId::AnimationRangeEnd,
        initial: "normal",
        syntax: &RANGE_END,
    },
    ExtRow {
        id: PropertyId::AnimationRangeStart,
        initial: "normal",
        syntax: &RANGE_START,
    },
    ExtRow {
        id: PropertyId::AnimationComposition,
        initial: "replace",
        syntax: &COMPOSITION,
    },
    ExtRow {
        id: PropertyId::AnimationDelay,
        initial: "0s",
        syntax: &DELAY,
    },
    ExtRow {
        id: PropertyId::AnimationDirection,
        initial: "normal",
        syntax: &DIRECTION,
    },
    ExtRow {
        id: PropertyId::AnimationDuration,
        initial: "0s",
        syntax: &DURATION,
    },
    ExtRow {
        id: PropertyId::AnimationFillMode,
        initial: "none",
        syntax: &FILL_MODE,
    },
    ExtRow {
        id: PropertyId::AnimationIterationCount,
        initial: "1",
        syntax: &ITERATION,
    },
    ExtRow {
        id: PropertyId::AnimationName,
        initial: "none",
        syntax: &NAME,
    },
    ExtRow {
        id: PropertyId::AnimationPlayState,
        initial: "running",
        syntax: &PLAY_STATE,
    },
    ExtRow {
        id: PropertyId::AnimationTimingFunction,
        initial: "ease",
        syntax: &TIMING_FUNCTIONS,
    },
    ExtRow {
        id: PropertyId::TransitionBehavior,
        initial: "normal",
        syntax: &BEHAVIOR,
    },
    ExtRow {
        id: PropertyId::TransitionDelay,
        initial: "0s",
        syntax: &DELAY,
    },
    ExtRow {
        id: PropertyId::TransitionDuration,
        initial: "0s",
        syntax: &DURATION,
    },
    ExtRow {
        id: PropertyId::TransitionProperty,
        initial: "all",
        syntax: &PROPERTY,
    },
    ExtRow {
        id: PropertyId::TransitionTimingFunction,
        initial: "ease",
        syntax: &TIMING_FUNCTIONS,
    },
    ExtRow {
        id: PropertyId::ViewTransitionClass,
        initial: "none",
        syntax: &CLASS,
    },
    ExtRow {
        id: PropertyId::ViewTransitionName,
        initial: "none",
        syntax: &VIEW_TRANSITION_NAME,
    },
    ExtRow {
        id: PropertyId::WillChange,
        initial: "auto",
        syntax: &WILL_CHANGE,
    },
];

/// `auto` resolves to 0s while animation-timeline is the initial single auto.
fn auto_duration(value: ExtValue) -> Option<ExtValue> {
    match value {
        ExtValue::Keyword("auto") => Some(ExtValue::Time(0.0)),
        _ => None,
    }
}

fn find_keyword(ident: &str, words: &[&'static str]) -> Option<&'static str> {
    words
        .iter()
        .copied()
        .find(|word| ident.eq_ignore_ascii_case(word))
}

fn ident_value(ident: String) -> ExtValue {
    ExtValue::Ident(ident.into_boxed_str())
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

fn parse_number(inp: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<f32> {
    match parse_part(&NUMBER_ANY, inp, pool, ctx)? {
        ExtValue::Number(value) => Some(value),
        _ => None,
    }
}

fn try_percent(inp: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<f32> {
    let mark = inp.save();
    match parse_part(&PERCENT_ANY, inp, pool, ctx) {
        Some(ExtValue::Percent(value)) => Some(value / 100.0),
        _ => {
            inp.restore(mark);
            None
        }
    }
}

fn expect_comma(inp: &mut Input<'_>) -> Option<()> {
    if inp.peek()?.kind() != ComponentKind::Delim(',') {
        return None;
    }
    inp.next_component()?;
    Some(())
}

fn parse_keyframes_name(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let component = inp.peek()?;
    if component.kind() == ComponentKind::String {
        let ExtValue::Str(text) = parse_part(&STR, inp, pool, ctx)? else {
            return None;
        };
        if text.is_empty() {
            return None;
        }
        if is_reserved_ident(&text) || text.eq_ignore_ascii_case("none") {
            return Some(ExtValue::Str(text));
        }
        return Some(ident_value(text.into_string()));
    }
    let ident = take_ident(inp)?;
    if ident.eq_ignore_ascii_case("none") {
        return Some(ExtValue::Keyword("none"));
    }
    if is_reserved_ident(&ident) {
        return None;
    }
    Some(ident_value(ident.into_owned()))
}

fn parse_transition_property(
    inp: &mut Input<'_>,
    _pool: &mut StylePool,
    _ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let ident = take_ident(inp)?;
    if ident.starts_with("--") {
        return Some(ident_value(ident.into_owned()));
    }
    if let Some(id) = lookup_property(&ident).filter(|id| *id != PropertyId::Custom) {
        return Some(ExtValue::Ident(property_meta(id).name.into()));
    }
    if let Some((name, _)) = shorthand_longhands(&ident) {
        return Some(ExtValue::Ident(name.into()));
    }
    if is_reserved_ident(&ident) || ident.eq_ignore_ascii_case("none") {
        return None;
    }
    Some(ident_value(ident.into_owned()))
}

fn custom_ident_excluding(inp: &mut Input<'_>, excluded: &[&str]) -> Option<ExtValue> {
    let ident = take_ident(inp)?;
    let banned =
        is_reserved_ident(&ident) || excluded.iter().any(|word| ident.eq_ignore_ascii_case(word));
    if banned {
        return None;
    }
    Some(ident_value(ident.into_owned()))
}

fn parse_will_change_ident(
    inp: &mut Input<'_>,
    _pool: &mut StylePool,
    _ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    custom_ident_excluding(inp, &["will-change", "none", "all", "auto"])
}

fn parse_view_transition_class_ident(
    inp: &mut Input<'_>,
    _pool: &mut StylePool,
    _ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    custom_ident_excluding(inp, &["none"])
}

fn parse_view_transition_name(
    inp: &mut Input<'_>,
    _pool: &mut StylePool,
    _ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let ident = take_ident(inp)?;
    if ident.eq_ignore_ascii_case("none") {
        return Some(ExtValue::Keyword("none"));
    }
    if ident.eq_ignore_ascii_case("match-element") {
        return Some(ExtValue::Keyword("match-element"));
    }
    if is_reserved_ident(&ident) || ident.eq_ignore_ascii_case("auto") {
        return None;
    }
    Some(ident_value(ident.into_owned()))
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
        if let Some(keyword) = find_keyword(&ident, TIMING_KEYWORDS) {
            return Some(ExtValue::Keyword(keyword));
        }
        if ident.eq_ignore_ascii_case("step-start") {
            return Some(steps_value(1, "start"));
        }
        if ident.eq_ignore_ascii_case("step-end") {
            return Some(steps_value(1, "end"));
        }
        return None;
    }
    let (name, mut inner) = enter_function(inp)?;
    let value = if name.eq_ignore_ascii_case("cubic-bezier") {
        parse_cubic_bezier(&mut inner, pool, ctx)?
    } else if name.eq_ignore_ascii_case("steps") {
        parse_steps(&mut inner, ctx)?
    } else if name.eq_ignore_ascii_case("linear") {
        parse_linear(&mut inner, pool, ctx)?
    } else {
        return None;
    };
    if inner.peek().is_some() {
        return None;
    }
    Some(value)
}

fn parse_cubic_bezier(
    inp: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let x1 = parse_number(inp, pool, ctx)?;
    expect_comma(inp)?;
    let y1 = parse_number(inp, pool, ctx)?;
    expect_comma(inp)?;
    let x2 = parse_number(inp, pool, ctx)?;
    expect_comma(inp)?;
    let y2 = parse_number(inp, pool, ctx)?;
    if !(0.0..=1.0).contains(&x1) || !(0.0..=1.0).contains(&x2) {
        return None;
    }
    let items = Box::new([
        ExtValue::Number(x1),
        ExtValue::Number(y1),
        ExtValue::Number(x2),
        ExtValue::Number(y2),
    ]);
    Some(ExtValue::Func {
        name: "cubic-bezier",
        args: Box::new(ExtValue::List {
            sep: Sep::Comma,
            items,
        }),
    })
}

fn parse_steps_count(inp: &mut Input<'_>, ctx: &ExtCtx<'_>) -> Option<i32> {
    let component = inp.peek()?;
    match component.kind() {
        ComponentKind::Number if component.is_int() => {
            inp.next_component()?;
            let value = component.text().parse::<i32>().ok()?;
            if value < 1 {
                return None;
            }
            Some(value)
        }
        ComponentKind::Function => {
            inp.next_component()?;
            let value = eval_number(component.text(), ctx.eval, ctx.limits)?;
            Some((value as f32 + 0.5).floor() as i32)
        }
        _ => None,
    }
}

fn parse_steps(inp: &mut Input<'_>, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let count = parse_steps_count(inp, ctx)?;
    let mut position = "end";
    if inp
        .peek()
        .is_some_and(|component| component.kind() == ComponentKind::Delim(','))
    {
        inp.next_component()?;
        let ident = take_ident(inp)?;
        position = find_keyword(&ident, STEP_POSITIONS)?;
    }
    if position == "jump-none" && count <= 1 {
        return None;
    }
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
    if stops.is_empty() {
        return None;
    }
    if stops.len() == 1 {
        return Some(vec![(stops[0].y, 0.0)]);
    }
    let last_x = largest.filter(|x| *x > 1.0).unwrap_or(1.0);
    if let Some(last) = stops.last_mut() {
        if last.x.is_none() {
            last.x = Some(last_x);
        }
    }
    let mut result: Vec<(f32, f32)> = Vec::with_capacity(stops.len());
    result.push((stops[0].y, stops[0].x?));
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
        if count > MAX_LIST {
            return None;
        }
        if inp.is_empty() {
            break;
        }
        expect_comma(inp)?;
    }
    if count < 2 {
        return None;
    }
    let entries = build_linear(stops, largest)?;
    let items: Vec<ExtValue> = entries
        .iter()
        .map(|(y, x)| ExtValue::List {
            sep: Sep::Space,
            items: Box::new([ExtValue::Number(*y), ExtValue::Percent(x * 100.0)]),
        })
        .collect();
    Some(ExtValue::Func {
        name: "linear",
        args: Box::new(ExtValue::List {
            sep: Sep::Comma,
            items: items.into_boxed_slice(),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::computed::StylePool;
    use crate::limits::StyleLimits;
    use crate::properties::ext::{parse, ExtCtx};
    use crate::properties::PropertyId;
    use crate::values::calc::EvalContext;

    fn render(id: PropertyId, input: &str) -> Option<String> {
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
        let value = parse(row.syntax, input, &mut pool, &ctx)?;
        let mut out = String::new();
        value.write(&pool, &mut out);
        Some(out)
    }

    // Expected values come from the Stylo computed text in the audit .tsv files.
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
                Some("steps(-10, start)"),
            ),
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
            (TransitionDuration, "auto", Some("0s")),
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
        for (id, input, expected) in cases {
            assert_eq!(render(*id, input).as_deref(), *expected, "{id:?} {input:?}");
        }
    }
}
