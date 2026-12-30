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
    let single = ext::parse(row.syntax, "linear(0, 0.5 50%, 1)", &mut pool, &ctx).expect("linear");
    let mut out = String::new();
    single.write(&pool, &mut out);
    assert_eq!(out, "linear(0 0%, 0.5 50%, 1 100%)");
}
