use super::*;

fn theme_lookup(name: &str) -> Option<&'static str> {
    if name == "--theme" {
        Some("dark")
    } else {
        None
    }
}

#[test]
fn evaluates_size_style_and_named_queries() {
    let limits = StyleLimits::default();
    let containers = [ContainerMetrics {
        name: Some("main".into()),
        width: Some(800.0),
        height: Some(600.0),
        inline_size: None,
        block_size: None,
    }];
    fn none(_: &str) -> Option<&'static str> {
        None
    }
    let eval =
        |prelude, list: &[ContainerMetrics], lookup: &dyn Fn(&str) -> Option<&'static str>| {
            eval_container_query(prelude, list, lookup, &limits)
        };
    assert!(eval("(min-width: 400px)", &containers, &none));
    assert!(!eval("(max-width: 300px)", &containers, &none));
    assert!(eval("main (width >= 400px)", &containers, &none));
    assert!(!eval("side (min-width: 1px)", &containers, &none));
    assert!(eval(
        "(height > 500px) and (width < 1000px)",
        &containers,
        &none
    ));
    assert!(!eval(
        "(width < 100px) or (height < 100px)",
        &containers,
        &none
    ));
    assert!(eval("style(--theme: dark)", &containers, &theme_lookup));
    assert!(!eval("style(--theme: light)", &containers, &theme_lookup));
    assert!(eval(
        "style(not (--theme: light))",
        &containers,
        &theme_lookup
    ));
    assert!(!eval(
        "style(not (--theme: dark))",
        &containers,
        &theme_lookup
    ));
    assert!(eval("style((--theme: dark))", &containers, &theme_lookup));
    assert!(!eval(
        "style((--theme: dark) and (--theme: light))",
        &containers,
        &theme_lookup
    ));
    assert!(eval(
        "style((--theme: dark) and (--theme: dark))",
        &containers,
        &theme_lookup
    ));
    assert!(eval(
        "style((--theme: light) or (--theme: dark))",
        &containers,
        &theme_lookup
    ));
    let lookup = |name: &str| match name {
        "--a" => Some("1"),
        "--b" => Some("2"),
        "--m" => Some("Dark"),
        "--sp" => Some("a  b"),
        "--q" => Some("var(--m)"),
        _ => None,
    };
    assert!(eval("style((--a: 1) and (--b: 2))", &containers, &lookup));
    assert!(eval("style((--a: 9) or (--b: 2))", &containers, &lookup));
    assert!(!eval("style(--m: dark)", &containers, &lookup));
    assert!(eval("style(--m: Dark)", &containers, &lookup));
    assert!(eval("style(--sp: a b)", &containers, &lookup));
    assert!(!eval("style(--sp: ab)", &containers, &lookup));
    assert!(eval("style(--m: var(--q))", &containers, &lookup));
    assert!(!eval("style(--m: var(--missing))", &containers, &lookup));
    assert!(!eval("(min-width: 1px)", &[], &theme_lookup));
    assert!(eval("(width)", &containers, &none));
    assert!(eval("((width))", &containers, &none));
    assert!(!eval("(not (width))", &containers, &none));
    assert!(eval("(aspect-ratio > 0)", &containers, &none));
    assert!(!eval("(aspect-ratio > 2)", &containers, &none));
    assert!(eval("(orientation: landscape)", &containers, &none));
    assert!(eval("(height) and (inline-size)", &containers, &none));
    assert!(!eval("scroll-state(stuck: top)", &containers, &none));
    assert!(eval("not scroll-state(stuck: top)", &containers, &none));
    assert!(eval("scroll-state(stuck: none)", &containers, &none));
    assert!(eval("scroll-state(snapped: none)", &containers, &none));
    assert!(eval("scroll-state(scrollable: none)", &containers, &none));
    assert!(eval("(scroll-state(stuck: none))", &containers, &none));
    assert!(!eval("scroll-state(stuck)", &containers, &none));
    assert!(!eval("scroll-state(stuck: bogus)", &containers, &none));
    assert!(!eval("not scroll-state(stuck: bogus)", &containers, &none));
    assert!(eval("anchored(fallback: none)", &containers, &none));
    assert!(!eval("anchored(fallback: flip-block)", &containers, &none));
    assert!(!eval("anchored(fallback: flip-inline)", &containers, &none));
    assert!(eval(
        "not anchored(fallback: flip-block)",
        &containers,
        &none
    ));
    assert!(!eval("anchored(fallback: bogus)", &containers, &none));
    assert!(!eval("not anchored(fallback: bogus)", &containers, &none));
    assert!(!eval("anchored()", &containers, &none));
    assert_eq!(
        compile_container_query("anchored(fallback: flip-block)", &limits)
            .type_requirement()
            .bits(),
        8
    );
    assert_eq!(
        compile_container_query(
            "(min-width: 1px) and anchored(fallback: flip-block)",
            &limits
        )
        .type_requirement()
        .bits(),
        9
    );
    assert!(!eval(
        "not scroll-state(overflowing: top)",
        &containers,
        &none
    ));
    assert_eq!(
        compile_container_query("(min-width: 1px) and scroll-state(stuck: top)", &limits)
            .type_requirement()
            .bits(),
        5
    );
    assert_eq!(
        compile_container_query("(height > 1px) and scroll-state(stuck: top)", &limits)
            .type_requirement()
            .bits(),
        7
    );
}

#[test]
fn compiled_query_matches_string_eval() {
    let limits = StyleLimits::default();
    let containers = [ContainerMetrics {
        name: Some("main".into()),
        width: Some(800.0),
        height: Some(600.0),
        ..Default::default()
    }];
    fn lookup(name: &str) -> Option<&'static str> {
        (name == "--x").then_some("1")
    }
    for prelude in [
        "(min-width: 600px)",
        "(400px < width < 900px)",
        "main (min-width: 400px)",
        "side (min-width: 1px)",
        "(height > 500px) and (width < 1000px)",
        "(width < 100px) or (height < 100px)",
        "not (width < 100px)",
        "style(--x: 1)",
        "style(--x: 2)",
        "",
    ] {
        let direct = eval_container_query(prelude, &containers, &lookup, &limits);
        let compiled = compile_container_query(prelude, &limits);
        let via_ast = eval_compiled_container_query(&compiled, &containers, &lookup);
        assert_eq!(direct, via_ast, "prelude: {prelude}");
    }
    assert!(!compile_container_query("(min-width: 1px)", &limits).has_style_queries());
    assert!(compile_container_query("style(--x: 1)", &limits).has_style_queries());
}

#[test]
fn container_condition_depth_reduces_calc_limits() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        ..StyleLimits::default()
    };
    let containers = [ContainerMetrics {
        width: Some(800.0),
        height: Some(600.0),
        ..Default::default()
    }];
    fn none(_: &str) -> Option<&'static str> {
        None
    }
    let eval = |prelude: &str, limits: &StyleLimits| {
        eval_container_query(prelude, &containers, &none, limits)
    };
    let leaf = "(width > calc(calc(1px)))";
    assert!(eval(leaf, &limits));
    let wrap = |leaf: &str| format!("{}{leaf}{}", "(".repeat(6), ")".repeat(6));
    let deep = wrap(leaf);
    assert!(!eval(&deep, &limits));
    assert!(eval(&wrap("(width > 1px)"), &limits));
    let ordinary = "(width > calc(100px + 1px)) and ((height > 100px) or (width < 100px))";
    assert!(eval(ordinary, &StyleLimits::default()));
    let compiled = compile_container_query(ordinary, &StyleLimits::default());
    assert!(eval_compiled_container_query(&compiled, &containers, &none));
}

#[test]
fn deep_container_conditions_evaluate_after_compile_bounds_depth() {
    let limits = StyleLimits::default();
    let containers = [ContainerMetrics {
        width: Some(500.0),
        ..Default::default()
    }];
    fn none(_: &str) -> Option<&'static str> {
        None
    }
    let prelude = format!("{}(100px < width)", "not ".repeat(255));
    let compiled = compile_container_query(&prelude, &limits);
    assert!(!eval_compiled_container_query(
        &compiled,
        &containers,
        &none
    ));
    let raised = StyleLimits {
        max_nesting_depth: 512,
        ..StyleLimits::default()
    };
    let prelude = format!("{}(width > 100px)", "not ".repeat(258));
    let compiled = compile_container_query(&prelude, &raised);
    assert!(eval_compiled_container_query(&compiled, &containers, &none));
}

#[test]
fn container_three_part_ranges_need_one_direction() {
    let limits = StyleLimits::default();
    let containers = [ContainerMetrics {
        width: Some(800.0),
        ..Default::default()
    }];
    fn none(_: &str) -> Option<&'static str> {
        None
    }
    let eval = |prelude| eval_container_query(prelude, &containers, &none, &limits);
    assert!(eval("(400px <= width <= 1000px)"));
    assert!(!eval("(400px < width > 100px)"));
    assert!(!eval("(1000px <= width <= 400px)"));
}

#[test]
fn container_unknown_features_and_axes_stay_unknown_under_not() {
    let limits = StyleLimits::default();
    let inline_only = [ContainerMetrics {
        width: Some(800.0),
        inline_size: Some(800.0),
        ..Default::default()
    }];
    fn none(_: &str) -> Option<&'static str> {
        None
    }
    let eval = |prelude| eval_container_query(prelude, &inline_only, &none, &limits);
    assert!(!eval("not (unknown-feature: 1px)"));
    assert!(!eval("not (height > 100px)"));
    assert!(eval("not (min-width: 900px)"));
    assert!(eval("(inline-size)"));
    assert!(!eval("(height)"));
    assert!(!eval("(aspect-ratio > 0)"));
    assert!(!eval("(orientation)"));
}

#[test]
fn container_rejects_mixed_joins_and_bare_not_operands() {
    let limits = StyleLimits::default();
    let containers = [ContainerMetrics {
        width: Some(800.0),
        height: Some(600.0),
        ..Default::default()
    }];
    fn none(_: &str) -> Option<&'static str> {
        None
    }
    let eval = |prelude| eval_container_query(prelude, &containers, &none, &limits);
    assert!(!eval(
        "(min-width: 1px) and (height > 1px) or (width > 1px)"
    ));
    assert!(!eval("(width > 1px) and not (height > 1px)"));
    assert!(eval("(min-width: 1px) and (height > 1px)"));
}

#[test]
fn container_prelude_ignores_comments() {
    let limits = StyleLimits::default();
    let containers = [ContainerMetrics {
        width: Some(800.0),
        ..Default::default()
    }];
    fn none(_: &str) -> Option<&'static str> {
        None
    }
    assert!(eval_container_query(
        "/*c*/ (min-width: 400px)",
        &containers,
        &none,
        &limits
    ));
    assert!(!eval_container_query(
        "/*c*/ (max-width: 300px)",
        &containers,
        &none,
        &limits
    ));
    let set = |name: &str| (name == "--c").then_some("1");
    for (prelude, expected) in [
        ("((\\77 idth))", true),
        ("(style(--c) and (width > 1px))", true),
        ("(style(--c) and (width < 1px))", false),
        ("style(color: red)", false),
        ("not style(color: red)", false),
        ("not (style(color: red))", false),
        ("not style(--d)", true),
        ("(width > 1px) and(width > 1px)", false),
    ] {
        let got = eval_container_query(prelude, &containers, &set, &limits);
        assert_eq!(got, expected, "{prelude}");
    }
}

#[test]
fn invalid_container_conditions_are_false() {
    let limits = StyleLimits::default();
    let containers = [ContainerMetrics {
        name: Some("box".into()),
        width: Some(800.0),
        ..Default::default()
    }];
    fn none(_: &str) -> Option<&'static str> {
        None
    }
    assert!(!eval_container_query(
        "not invalid",
        &containers,
        &none,
        &limits
    ));
    assert!(!eval_container_query("box", &containers, &none, &limits));
    // One unknown part makes the query match nothing, whatever it is joined with.
    for part in [
        "(foo)",
        "foo(1)",
        "style(color: red)",
        "(min-width: zz)",
        "(not (foo))",
    ] {
        let query = format!("(min-width: 1px) or {part}");
        assert!(
            !eval_container_query(&query, &containers, &none, &limits),
            "{query}"
        );
    }
    let unset = "style(--a) or (min-width: 1px)";
    assert!(eval_container_query(unset, &containers, &none, &limits));
    assert!(eval_container_query(
        "not (min-width: 900px)",
        &containers,
        &none,
        &limits
    ));
}
