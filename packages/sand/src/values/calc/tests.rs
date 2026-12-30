use super::*;
use crate::computed::types::MAX_LENGTH_PX;

fn px(v: f32) -> Option<ResolvedLengthPct> {
    Some(ResolvedLengthPct::Px(v))
}

fn pct(v: f32) -> Option<ResolvedLengthPct> {
    Some(ResolvedLengthPct::Pct(v))
}

fn calc(px: f32, pct: f32) -> Option<ResolvedLengthPct> {
    Some(ResolvedLengthPct::Calc { px, pct })
}

#[test]
fn lengths_and_percentages() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(parse_length_or_pct("10px", &c, &l), px(10.0));
    assert_eq!(parse_length_or_pct("2em", &c, &l), px(32.0));
    assert_eq!(parse_length_or_pct("1in", &c, &l), px(96.0));
    assert_eq!(parse_length_or_pct("50%", &c, &l), pct(50.0));
    assert_eq!(parse_length_or_pct("0", &c, &l), px(0.0));
    assert_eq!(parse_length_or_pct("10", &c, &l), None);
    assert_eq!(parse_length_or_pct("10nope", &c, &l), None);
}

#[test]
fn math_operators_need_a_math_function_and_spaces() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(parse_length_or_pct("-1%-1%", &c, &l), None);
    assert_eq!(parse_length_or_pct("+3ex+3ex", &c, &l), None);
    assert_eq!(eval_number("hypot(1, -1-1)", &c, &l), None);
    assert_eq!(eval_number("hypot(calc(.5 - 0), -1-1)", &c, &l), None);
    assert_eq!(parse_length_or_pct("calc(1px - 1px)", &c, &l), px(0.0));
    assert_eq!(eval_number("hypot(1, -1 - 1)", &c, &l), Some(5.0f64.sqrt()));
}

#[test]
fn calc_unary_prefix_depth_limit() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let deep = format!("calc({}1px)", "+".repeat(200));
    assert_eq!(eval_calc(&deep, &c, &l), None);
    let deep_neg = format!("calc({}1px)", "-".repeat(200));
    assert_eq!(eval_calc(&deep_neg, &c, &l), None);
    assert_eq!(eval_calc("calc(-10px + +5px)", &c, &l), px(-5.0));
    assert_eq!(eval_calc("calc(+++1px)", &c, &l), px(1.0));
}

#[test]
fn calc_min_max_clamp() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(eval_calc("calc(10px + 5%)", &c, &l), calc(10.0, 5.0));
    assert_eq!(eval_calc("calc(2 * (10px + 5%))", &c, &l), calc(20.0, 10.0));
    assert_eq!(eval_calc("min(10px, 20px)", &c, &l), px(10.0));
    assert_eq!(eval_calc("max(10px, 20px)", &c, &l), px(20.0));
    assert_eq!(eval_calc("clamp(5px, 100px, 50px)", &c, &l), px(50.0));
    assert_eq!(eval_calc("calc(1px / 0)", &c, &l), px(MAX_LENGTH_PX));
    assert_eq!(eval_calc("calc(1px * 1px)", &c, &l), None);
    assert_eq!(eval_calc("calc(10px + 5)", &c, &l), None);
    assert_eq!(eval_calc("20px * 2", &c, &l), None);
    assert_eq!(eval_calc("100px / 2", &c, &l), None);
    assert_eq!(eval_calc("(10px)", &c, &l), None);
}

fn sample(expr: &str, basis: f32) -> f32 {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    match eval_calc_tree(expr, &c, &l).expect("expression") {
        CalcLength::Expr(node) => node.resolve(basis, 0.0),
        _ => panic!("not an expression: {expr}"),
    }
}

#[test]
fn undecided_min_max_builds_expression_tree() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert!(matches!(
        eval_calc_tree("min(10px, 50%)", &c, &l),
        Some(CalcLength::Expr(_))
    ));
    assert!(matches!(
        eval_calc_tree("max(10px, 50%)", &c, &l),
        Some(CalcLength::Expr(_))
    ));
    assert_eq!(
        eval_calc_tree("min(10px, 20px)", &c, &l),
        Some(CalcLength::Px(10.0))
    );
    assert_eq!(eval_calc("min(10px, 50%)", &c, &l), None);
    assert_eq!(eval_calc_tree("min(10px, 5)", &c, &l), None);
    assert_eq!(eval_calc_tree("calc(0 - min(10px, 50%))", &c, &l), None);
    assert_eq!(sample("calc(0px - min(10px, 50%))", 100.0), -10.0);
    assert_eq!(sample("min(10px, 50%)", 0.0), 0.0);
    assert_eq!(sample("min(10px, 50%)", 10.0), 5.0);
    assert_eq!(sample("min(10px, 50%)", 100.0), 10.0);
    assert_eq!(sample("max(10px, 50%)", 100.0), 50.0);
    assert_eq!(sample("clamp(100px, 50%, 300px)", 0.0), 100.0);
    assert_eq!(sample("clamp(100px, 50%, 300px)", 1000.0), 300.0);
}

#[test]
fn mixed_math_functions_keep_their_own_nodes() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let fmt = |input: &str| match parse_length_or_pct_tree(input, &c, &l) {
        Some(CalcLength::Expr(node)) => crate::computed::serialize::fmt_calc(&node),
        _ => panic!("not an expression: {input}"),
    };
    assert_eq!(fmt("abs(50% - 10px)"), "abs(50% - 10px)");
    assert_eq!(fmt("mod(50%, 10px)"), "mod(50%, 10px)");
    assert_eq!(fmt("rem(50%, 10px)"), "rem(50%, 10px)");
    assert_eq!(fmt("hypot(3px, 4%)"), "hypot(3px, 4%)");
    assert_eq!(
        fmt("calc(1px * sign(50% - 10px))"),
        "calc(1px * sign(50% - 10px))"
    );
    assert_eq!(sample("abs(50% - 10px)", 784.0), 382.0);
    assert_eq!(sample("mod(50%, 10px)", 784.0), 2.0);
    assert_eq!(sample("rem(50%, 10px)", 784.0), 2.0);
    assert_eq!(sample("calc(1px * sign(50% - 10px))", 784.0), 1.0);
    assert_eq!(parse_length_or_pct("sign(50% - 10px)", &c, &l), None);
}

#[test]
fn random_matches_bounds_steps_and_element_seeds() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    for (input, expected) in [
        ("random(fixed 0.5, 10px, 20px)", px(15.0)),
        ("random(fixed 0, 1px, 2px)", px(1.0)),
        ("random(fixed 1, 1px, 2px)", px(2.0)),
        ("random(fixed 0.5, 1px, 10px, 4px)", px(5.0)),
        ("random(fixed 0.5, 1px, 10px, 5px)", px(6.0)),
        ("random()", None),
        ("random(1)", None),
        ("random(1px, 10)", None),
        ("random(1, 10, 2px)", None),
        ("random(element-shared, 1px, 2px)", None),
    ] {
        assert_eq!(eval_calc(input, &c, &l), expected, "{input}");
    }
    let first = EvalContext {
        element_id: 1,
        random_property: 1,
        ..c
    };
    let second = EvalContext {
        element_id: 2,
        random_property: 1,
        ..c
    };
    let one = eval_calc("random(1px, 100px)", &first, &l);
    assert_eq!(eval_calc("random(1px, 100px)", &first, &l), one);
    assert_ne!(eval_calc("random(1px, 100px)", &second, &l), one);
    assert!(matches!(one, Some(ResolvedLengthPct::Px(v)) if (1.0..=100.0).contains(&v)));
}

#[test]
fn progress_ratio_matches_chrome() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    for (input, expected) in [
        ("calc(100px * progress(10px, 0px, 100px))", px(10.0)),
        ("calc(100px * progress(50%, 0%, 100%))", px(50.0)),
        ("calc(100px * progress(1s, 0s, 10s))", px(10.0)),
        ("calc(100px * progress(10px, 0px, 0px))", px(100.0)),
        ("calc(100px * progress(0px, 0px, 0px))", px(0.0)),
        ("calc(100px * progress(-1px, 0px, 0px))", px(0.0)),
        ("calc(100px * progress(10px, 10px, 10px))", px(0.0)),
        ("calc(100px * progress(50px, 100px, 0px))", px(50.0)),
        ("calc(100px * progress(50%, 0px, 100px))", None),
    ] {
        assert_eq!(eval_calc(input, &c, &l), expected, "{input}");
    }
}

#[test]
fn nested_sum_and_em_inside_expression() {
    assert_eq!(sample("calc(10px + min(5%, 20px))", 100.0), 15.0);
    assert_eq!(sample("calc(10px + min(5%, 20px))", 1000.0), 30.0);
    assert_eq!(sample("min(1em, 50%)", 0.0), 0.0);
    assert_eq!(sample("min(1em, 50%)", 100.0), 16.0);
    assert_eq!(sample("max(1em, 50%)", 1000.0), 500.0);
}

#[test]
fn adversarial_nesting_is_rejected() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let deep = format!("calc({}1px{})", "(".repeat(500), ")".repeat(501));
    assert_eq!(eval_calc(&deep, &c, &l), None);
}

#[test]
fn deep_nesting_and_long_sums_are_accepted() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let deep = format!("calc({}1px{})", "(".repeat(100), ")".repeat(100));
    assert_eq!(eval_calc(&deep, &c, &l), px(1.0));
    let sum = format!("calc({})", vec!["1px"; 10_000].join(" + "));
    assert_eq!(eval_calc(&sum, &c, &l), px(10_000.0));
}

#[test]
fn negatives_abs_and_overflow_are_checked() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(eval_calc("calc(0 - 10px)", &c, &l), None);
    assert_eq!(eval_calc("calc(0px - 10px)", &c, &l), px(-10.0));
    assert_eq!(eval_calc("abs(100% - 20px)", &c, &l), None);
    assert_eq!(sample("abs(100% - 20px)", 100.0), 80.0);
    assert_eq!(sample("abs(20px - 100%)", 100.0), 80.0);
    assert_eq!(eval_calc("abs(-10px)", &c, &l), px(10.0));
    let nested = format!("{}min(1%, 2px){}", "abs(1px - ".repeat(60), ")".repeat(60));
    assert_eq!(sample(&nested, 100.0), 1.0);
    assert_eq!(eval_calc("1e40px", &c, &l), px(MAX_LENGTH_PX));
    assert_eq!(eval_calc("1e40%", &c, &l), pct(f32::MAX));
    assert_eq!(eval_calc("calc(10px + 5px)", &c, &l), px(15.0));
}

#[test]
fn math_functions_and_constants() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(eval_calc("calc(100px * sin(30deg))", &c, &l), px(50.0));
    assert_eq!(eval_calc("calc(100px * cos(60deg))", &c, &l), px(50.0));
    assert_eq!(eval_calc("calc(100px * tan(45deg))", &c, &l), px(100.0));
    assert_eq!(eval_calc("calc(100px * sin(pi / 2))", &c, &l), px(100.0));
    assert_eq!(eval_calc("calc(100px * cos(acos(0.5)))", &c, &l), px(50.0));
    assert_eq!(eval_calc("calc(100px * tan(atan(1)))", &c, &l), px(100.0));
    assert_eq!(eval_angle("atan2(0, 1)", &c, &l), Some(0.0));
    assert_eq!(eval_calc("calc(100px * pow(2, 3))", &c, &l), px(800.0));
    assert_eq!(eval_calc("calc(10px * sqrt(9))", &c, &l), px(30.0));
    assert_eq!(eval_calc("calc(10px * hypot(3, 4))", &c, &l), px(50.0));
    assert_eq!(eval_calc("calc(10px * log(100, 10))", &c, &l), px(20.0));
    assert_eq!(eval_calc("calc(10px * exp(0))", &c, &l), px(10.0));
    assert_eq!(eval_calc("calc(100px * sin(0.25turn))", &c, &l), px(100.0));
    assert_eq!(eval_calc("calc(10px * sqrt(-1))", &c, &l), px(0.0));
    assert_eq!(eval_calc("calc(10px * log(0))", &c, &l), px(-MAX_LENGTH_PX));
}

#[test]
fn round_mod_rem_abs_sign_and_calc_size() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(eval_calc("round(10px, 3px)", &c, &l), px(9.0));
    assert_eq!(eval_calc("round(up, 10px, 3px)", &c, &l), px(12.0));
    assert_eq!(eval_calc("round(down, 10px, 3px)", &c, &l), px(9.0));
    assert_eq!(eval_calc("round(to-zero, -10px, 3px)", &c, &l), px(-9.0));
    assert_eq!(eval_calc("mod(10px, 3px)", &c, &l), px(1.0));
    assert_eq!(eval_calc("mod(-1px, 3px)", &c, &l), px(2.0));
    assert_eq!(eval_calc("rem(-1px, 3px)", &c, &l), px(-1.0));
    assert_eq!(eval_calc("calc(10px + abs(-5px))", &c, &l), px(15.0));
    assert_eq!(eval_calc("calc(100px * sign(-0.25))", &c, &l), px(-100.0));
    assert_eq!(eval_calc("calc(10px * sign(0))", &c, &l), px(0.0));
    assert_eq!(eval_calc("calc-size(auto, 10px + 5px)", &c, &l), None);
    assert_eq!(eval_calc("calc-size(10px, size * 2)", &c, &l), px(20.0));
    assert_eq!(
        eval_calc("calc-size(100px, size + 10px)", &c, &l),
        px(110.0)
    );
    assert_eq!(eval_calc("calc-size(fit-content, size)", &c, &l), None);
    assert_eq!(eval_calc("round(10px, 0px)", &c, &l), px(0.0));
}

#[test]
fn calc_size_keyword_basis_keeps_size_leaf() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let node = parse_calc_size_keyword("calc-size(auto, size)", &c, &l).expect("size");
    assert!(matches!(
        &node,
        CalcNode::CalcSize { basis: CalcSizeBasis::Keyword("auto"), expr }
            if matches!(expr.as_ref(), CalcNode::Size)
    ));
    let node = parse_calc_size_keyword("calc-size(min-content, size + 20px)", &c, &l).expect("sum");
    assert!(matches!(&node, CalcNode::CalcSize { .. }));
    assert_eq!(node.resolve(0.0, 50.0), 70.0);
    let node =
        parse_calc_size_keyword("calc-size(fit-content, 50% + size / 2)", &c, &l).expect("scaled");
    assert_eq!(node.resolve(100.0, 40.0), 70.0);
    let node =
        parse_calc_size_keyword("calc-size(max-content, min(size, 30px))", &c, &l).expect("min");
    assert_eq!(node.resolve(0.0, 10.0), 10.0);
    assert_eq!(node.resolve(0.0, 50.0), 30.0);
    let node = parse_calc_size_keyword("calc-size(stretch, size)", &c, &l).expect("stretch");
    assert!(matches!(
        node,
        CalcNode::CalcSize {
            basis: CalcSizeBasis::Keyword("stretch"),
            ..
        }
    ));
    let node = parse_calc_size_keyword("calc-size(auto, size / 0)", &c, &l).expect("inf");
    assert_eq!(node.resolve(0.0, 1.0), MAX_LENGTH_PX);
    assert_eq!(eval_calc("calc-size(auto, size)", &c, &l), None);
}

#[test]
fn calc_size_expression_basis_stays_shared() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let node = parse_calc_size_keyword("calc-size(min(50%, 10px), max(size, 5px))", &c, &l)
        .expect("expr basis");
    assert!(matches!(
        &node,
        CalcNode::CalcSize { basis: CalcSizeBasis::Node(basis), expr }
            if matches!(basis.as_ref(), CalcNode::Min(_))
                && matches!(expr.as_ref(), CalcNode::Max(items) if items.iter().any(|item| matches!(item, CalcNode::Size)))
    ));
    assert_eq!(node.resolve(100.0, 0.0), 10.0);
}

#[test]
fn eval_number_calc_and_units() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(eval_number("calc(2 + 23)", &c, &l), Some(25.0));
    assert_eq!(eval_number("calc(10px + 2)", &c, &l), None);
    // Stylo typed calc: values/specified/angle.rs and time.rs.
    assert_eq!(eval_number("calc(10deg)", &c, &l), None);
    assert_eq!(eval_angle("calc(5)", &c, &l), None);
    assert_eq!(eval_angle("calc(45deg + 45deg)", &c, &l), Some(90.0));
    assert_eq!(eval_angle("min(10deg, 20deg)", &c, &l), Some(10.0));
    assert_eq!(eval_time("calc(500ms + 1s)", &c, &l), Some(1.5));
    assert_eq!(eval_time("calc(1s * 2)", &c, &l), Some(2.0));
    assert_eq!(eval_time("5", &c, &l), None);
    assert_eq!(parse_css_number("1."), None);
    assert_eq!(parse_css_number("nan"), None);
    assert_eq!(parse_css_number("1e400"), Some(f64::MAX));
    assert_eq!(parse_css_number("-1e400"), Some(f64::MIN));
    assert_eq!(eval_number("nan", &c, &l), None);
    assert_eq!(eval_number("calc(1em / 1px)", &c, &l), Some(16.0));
    let wide = EvalContext {
        font_size: 100.0,
        ..c
    };
    assert_eq!(eval_number("calc(1em / 1px)", &wide, &l), Some(100.0));
}

#[test]
fn comments_clamp_none_and_container_units() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    // WPT css-values/clamp-length-serialize.html expects 30px.
    assert_eq!(
        eval_calc("clamp(10px, 35px /*foo*/, 30px)", &c, &l),
        px(30.0)
    );
    assert_eq!(eval_calc("calc(clamp(none, 33px, 30px))", &c, &l), px(30.0));
    assert_eq!(eval_calc("calc(clamp(33px, 30px, none))", &c, &l), px(33.0));
    // WPT css-fonts/parsing/font-weight-valid.html: 20cqw falls back to viewport width.
    assert_eq!(
        eval_number("calc(100 + (sign(20cqw - 10px) * 5))", &c, &l),
        Some(105.0)
    );
    let container = EvalContext {
        container_width: 10.0,
        ..c
    };
    assert_eq!(
        eval_number("calc(100 + (sign(20cqw - 10px) * 5))", &container, &l),
        Some(95.0)
    );
    assert_eq!(eval_angle("/* c */45deg", &c, &l), Some(45.0));
    assert_eq!(eval_calc("mod(100%, 30%)", &c, &l), pct(10.0));
    assert_eq!(eval_calc("rem(100%, 30%)", &c, &l), pct(10.0));
    assert_eq!(eval_calc("hypot(30%, 40%)", &c, &l), pct(50.0));
    assert_eq!(eval_angle("atan2(100%, 100%)", &c, &l), Some(45.0));
}

#[test]
fn nan_and_percentage_number_contexts() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    // WPT css-values/calc-infinity-nan-computed.html expects 0px and 0%.
    assert_eq!(eval_calc("calc(NaN * 1px)", &c, &l), px(0.0));
    assert_eq!(eval_calc("calc(NaN * 1%)", &c, &l), pct(0.0));
    assert_eq!(eval_calc("min(50%, NaN * 1px)", &c, &l), px(0.0));
    for input in [
        "calc(0px / 0 + 1px)",
        "calc(0px * infinity + 1px)",
        "calc(0px * NaN + 1px)",
        "calc(0px / NaN + 1px)",
        "calc(0% * infinity + 1px)",
    ] {
        assert_eq!(eval_calc(input, &c, &l), px(0.0), "{input}");
    }
    // WPT css-color/parsing/opacity-computed.html expects 0.5 and 0.6.
    assert_eq!(
        eval_number_or_percentage("calc(25% * 2)", &c, &l),
        Some(0.5)
    );
    assert_eq!(
        eval_number_or_percentage("clamp(50%, 60%, 70%)", &c, &l),
        Some(0.6)
    );
    // WPT css-values/minmax-number-invalid.html rejects angle arguments.
    assert_eq!(eval_number_or_percentage("min(0deg)", &c, &l), None);
}

#[test]
fn scalar_dims_reject_mixed_units_and_time_nan() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    for expr in [
        "calc(1deg + 1s)",
        "calc(1deg - 1)",
        "calc(2deg * 3deg)",
        "calc(2s * 3s)",
        "calc(2deg * 3s)",
        "calc(2 / 3deg)",
        "calc(2 / 3s)",
        "calc(2deg / 3s)",
        "min(1, 2px)",
        "min(1deg, 2px)",
        "min(1s, 2px)",
        "min(1, 2deg)",
        "max(1deg, 2s)",
    ] {
        // Every evaluator must refuse: each one accepts a single result type.
        assert_eq!(eval_calc(expr, &c, &l), None, "{expr}");
        assert_eq!(eval_number(expr, &c, &l), None, "{expr}");
        assert_eq!(eval_angle(expr, &c, &l), None, "{expr}");
        assert_eq!(eval_time(expr, &c, &l), None, "{expr}");
    }
    assert_eq!(eval_calc("calc(0deg)", &c, &l), None);
    assert_eq!(eval_calc("calc(0s)", &c, &l), None);
    // NaN picks keep Num and Angle, reject Time; each Dim keeps its unit.
    assert_eq!(eval_number("min(1, NaN * 1)", &c, &l), Some(0.0));
    assert_eq!(eval_angle("min(1deg, NaN * 1deg)", &c, &l), Some(0.0));
    assert_eq!(eval_time("min(1s, NaN * 1s)", &c, &l), None);
    assert_eq!(eval_time("calc(1s + 2s)", &c, &l), Some(3.0));
    assert_eq!(eval_time("abs(-2s)", &c, &l), Some(2.0));
    assert_eq!(eval_time("calc(2s * sign(3deg))", &c, &l), Some(2.0));
    assert_eq!(eval_angle("calc(4deg / 2)", &c, &l), Some(2.0));
    assert_eq!(eval_number("calc(4deg / 2deg)", &c, &l), Some(2.0));
    assert_eq!(eval_number("calc(1s / 2s)", &c, &l), Some(0.5));
    assert_eq!(eval_number("abs(-2deg)", &c, &l), None);
}

#[test]
fn calc_size_refusals() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(eval_calc("calc(calc-size(auto, size))", &c, &l), None);
    assert_eq!(eval_calc("calc-size(0, 0px)", &c, &l), None);
    assert_eq!(eval_calc("calc-size(0px, 0)", &c, &l), None);
    assert_eq!(eval_calc("calc-size(30px, 25em)", &c, &l), px(400.0));
    assert_eq!(
        eval_calc("calc-size(10px, sign(size) * size)", &c, &l),
        px(10.0)
    );
}

#[test]
fn calc_size_basis_depth_is_bounded_before_building_expr() {
    fn wrap(n: usize, leaf: &str) -> String {
        let mut s = leaf.to_owned();
        for _ in 0..n {
            s = format!("10px + 2 * clamp(1px, {s}, 10%)");
        }
        s
    }
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let deep = format!(
        "calc-size(calc-size({}, {}), 10px)",
        wrap(120, "50%"),
        wrap(120, "size")
    );
    assert_eq!(parse_calc_size_keyword(&deep, &c, &l), None);
    let ok = format!("calc-size(auto, {})", wrap(4, "size"));
    assert!(parse_calc_size_keyword(&ok, &c, &l).is_some());
}

#[test]
fn anchor_fallback_rejects_math_number_zero() {
    let both = anchor_flags();
    assert!(anchor_node("anchor(--foo left, min(0))", both).is_none());
    assert!(anchor_node("anchor(--foo left, 0)", both).is_some());
}

#[test]
fn calc_type_checks_percentages_and_calc_size_basis() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(eval_number("sign(10%)", &c, &l), None);
    assert_eq!(eval_number("calc(10% / 20%)", &c, &l), None);
    assert_eq!(eval_time("calc(sign(50%) * 1s)", &c, &l), None);
    assert_eq!(eval_angle("calc(sign(50%) * 1deg)", &c, &l), None);
    for input in ["calc-size(0, 0px)", "calc-size(0px, 0)", "calc-size(0, 0)"] {
        assert_eq!(eval_calc(input, &c, &l), None, "{input}");
    }
    assert_eq!(eval_calc("calc(10px * sign(50%))", &c, &l), px(10.0));
    assert_eq!(eval_number("calc(1 + sign(2px))", &c, &l), Some(2.0));
    assert_eq!(eval_calc("clamp(NaN * 1px, 50%, 100px)", &c, &l), px(0.0));
}

fn anchor_flags() -> AnchorFunctions {
    AnchorFunctions {
        anchor: true,
        anchor_size: true,
    }
}

fn anchor_node(input: &str, anchors: AnchorFunctions) -> Option<CalcNode> {
    let c = EvalContext::default();
    let l = StyleLimits::default();
    match parse_length_or_pct_tree_with(input, &c, &l, anchors)? {
        CalcLength::Expr(node) => Some(node),
        _ => None,
    }
}

#[test]
fn anchor_functions_parse_and_gate_by_property() {
    let both = anchor_flags();
    // WPT css-anchor-position/anchor-parse-valid.html canonicalizes ident order.
    assert_eq!(
        anchor_node("anchor(min(50%, 100%) --foo)", both),
        Some(CalcNode::Anchor(Box::new(AnchorFunction {
            target: Some("--foo".into()),
            side: AnchorSide::Percentage(50.0),
            fallback: None,
        })))
    );
    // WPT css-anchor-position/anchor-parse-valid.html accepts unitless zero.
    assert_eq!(
        anchor_node("anchor(--foo left, 0)", both),
        Some(CalcNode::Anchor(Box::new(AnchorFunction {
            target: Some("--foo".into()),
            side: AnchorSide::Keyword(AnchorSideKeyword::Left),
            fallback: Some(Box::new(CalcNode::Linear { px: 0.0, pct: 0.0 })),
        })))
    );
    // WPT css-anchor-position/anchor-parse-valid.html nested fallbacks.
    assert!(anchor_node(
        "anchor(--foo left, anchor(--bar left, anchor(--baz right)))",
        both
    )
    .is_some());
    // WPT css-anchor-position/anchor-size-parse-valid.html implicit forms.
    assert_eq!(
        anchor_node("anchor-size()", both),
        Some(CalcNode::AnchorSize(Box::new(AnchorSizeFunction {
            target: None,
            size: None,
            fallback: None,
        })))
    );
    assert_eq!(
        anchor_node("anchor-size(width --foo)", both),
        Some(CalcNode::AnchorSize(Box::new(AnchorSizeFunction {
            target: Some("--foo".into()),
            size: Some(AnchorSizeKeyword::Width),
            fallback: None,
        })))
    );
    // WPT css-anchor-position/anchor-parse-valid.html anchor() in calc().
    assert!(matches!(
        anchor_node("calc(anchor(--a1 left)*4)", both),
        Some(CalcNode::Scale { .. })
    ));
    assert_eq!(
        anchor_node("calc(anchor(--foo left, 1px) + 10%)", both),
        Some(CalcNode::Sum(vec![
            CalcNode::Linear { px: 0.0, pct: 10.0 },
            CalcNode::Anchor(Box::new(AnchorFunction {
                target: Some("--foo".into()),
                side: AnchorSide::Keyword(AnchorSideKeyword::Left),
                fallback: Some(Box::new(CalcNode::Linear { px: 1.0, pct: 0.0 })),
            })),
        ]))
    );
    // WPT css-anchor-position/anchor-parse-invalid.html property gating.
    let inset_only = AnchorFunctions {
        anchor: true,
        anchor_size: false,
    };
    assert!(anchor_node("anchor(--foo top)", inset_only).is_some());
    assert!(anchor_node("anchor-size(--foo)", inset_only).is_none());
    let size_only = AnchorFunctions {
        anchor: false,
        anchor_size: true,
    };
    assert!(anchor_node("anchor-size(--foo width)", size_only).is_some());
    assert!(anchor_node("anchor(--foo top)", size_only).is_none());
    let none = AnchorFunctions::default();
    assert!(anchor_node("anchor(--foo top)", none).is_none());
    assert!(anchor_node("anchor-size(--foo width)", none).is_none());
}

#[test]
fn anchor_functions_reject_invalid_syntax() {
    let both = anchor_flags();
    // WPT css-anchor-position/anchor-parse-invalid.html.
    for input in [
        "anchor()",
        "anchor(--foo, top)",
        "anchor(--foo top,)",
        "anchor(--foo top bottom)",
        "anchor(2 * 20%)",
        "anchor((2 * 20%))",
        "anchor(foo top)",
        "anchor(top foo)",
        "anchor(--foo height)",
        "anchor(--foo 10em)",
        "anchor(--foo top, 1)",
        "anchor(--foo top, bottom)",
        "anchor(--foo top, anchor(bar top))",
    ] {
        assert_eq!(anchor_node(input, both), None, "{input}");
    }
    // WPT css-anchor-position/anchor-size-parse-invalid.html.
    for input in [
        "anchor-size(--foo, width)",
        "anchor-size(--foo width,)",
        "anchor-size(--foo width height)",
        "anchor-size(--foo width, 10px 20%)",
        "anchor-size(--foo width, 10px, 20%)",
        "anchor-size(--foo,)",
        "anchor-size(, 10px)",
        "anchor-size(foo width)",
        "anchor-size(--foo top)",
        "anchor-size(--foo width, 1)",
        "anchor-size(--foo width, height)",
    ] {
        assert_eq!(anchor_node(input, both), None, "{input}");
    }
    let size_only = AnchorFunctions {
        anchor: false,
        anchor_size: true,
    };
    assert_eq!(
        anchor_node("anchor-size(--foo width, anchor(--bar top))", size_only),
        None
    );
}

fn ci_variants(name: &str) -> [String; 3] {
    let mixed: String = name
        .chars()
        .enumerate()
        .map(|(i, c)| {
            if i % 2 == 0 {
                c.to_ascii_uppercase()
            } else {
                c
            }
        })
        .collect();
    [name.to_string(), name.to_ascii_uppercase(), mixed]
}

fn check_cases<T: Copy + std::fmt::Debug + PartialEq>(
    parse: fn(&str) -> Option<T>,
    cases: &[(&str, T)],
) {
    for &(name, expected) in cases {
        for input in ci_variants(name) {
            assert_eq!(parse(&input), Some(expected), "{input}");
        }
    }
}

#[test]
fn pack_ci_u64_rejects_and_packs_little_endian() {
    assert_eq!(pack_ci_u64(b""), 0);
    assert_eq!(pack_ci_u64(b"\0"), 0);
    assert_eq!(pack_ci_u64(b"px\0"), 0);
    assert_eq!(pack_ci_u64(b"123456789"), 0);
    assert_eq!(pack_ci_u64(b"pX"), u64::from(b'p') | (u64::from(b'x') << 8));
    assert_eq!(pack_ci_u64(b"px"), pack_ci_u64(b"PX"));
    assert_ne!(pack_ci_u64(b"px"), pack_ci_u64(b"p"));
}

#[test]
fn ci_tables_match_any_case() {
    check_cases(parse_unit, unit_cases());
    check_cases(parse_angle, angle_cases());
    check_cases(parse_time, time_cases());
    check_cases(parse_func_name, func_cases());
    check_cases(
        AnchorSideKeyword::parse,
        AnchorSideKeyword::anchor_side_keyword_cases(),
    );
    check_cases(
        AnchorSizeKeyword::parse,
        AnchorSizeKeyword::anchor_size_keyword_cases(),
    );
    for &(name, expected) in keyword_cases() {
        if name == "nan" {
            for input in ci_variants(name) {
                assert!(
                    matches!(parse_keyword_tok(&input), Some(Tok::Num(n, None)) if n.is_nan()),
                    "{input}"
                );
            }
            continue;
        }
        for input in ci_variants(name) {
            assert_eq!(parse_keyword_tok(&input), Some(expected), "{input}");
        }
    }
    for (name, expected) in [
        ("calc-size", FuncKind::CalcSize),
        ("anchor-size", FuncKind::AnchorSize),
        ("sibling-index", FuncKind::SiblingIndex),
        ("sibling-count", FuncKind::SiblingCount),
    ] {
        for input in ci_variants(name) {
            assert_eq!(parse_func_name(&input), Some(expected), "{input}");
        }
    }
    for name in [
        "fit-content",
        "min-content",
        "max-content",
        "self-start",
        "self-block",
        "self-inline",
        "element-scoped",
    ] {
        for input in ci_variants(name) {
            assert_eq!(parse_keyword_tok(&input), Some(Tok::Kw(name)), "{input}");
        }
    }
    for input in ci_variants("self-start") {
        assert_eq!(
            AnchorSideKeyword::parse(&input),
            Some(AnchorSideKeyword::SelfStart),
            "{input}"
        );
    }
    for (name, expected) in [
        ("self-block", AnchorSizeKeyword::SelfBlock),
        ("self-inline", AnchorSizeKeyword::SelfInline),
    ] {
        for input in ci_variants(name) {
            assert_eq!(AnchorSizeKeyword::parse(&input), Some(expected), "{input}");
        }
    }
}

#[test]
fn ci_tables_reject_invalid_inputs() {
    for input in [
        "",
        "\0",
        "px\0",
        "pxx",
        "pixels",
        "123456789",
        "self-blocked",
    ] {
        assert_eq!(parse_unit(input), None, "{input:?}");
        assert_eq!(parse_angle(input), None, "{input:?}");
        assert_eq!(parse_time(input), None, "{input:?}");
        assert_eq!(parse_func_name(input), None, "{input:?}");
        assert_eq!(parse_keyword_tok(input), None, "{input:?}");
        assert_eq!(AnchorSideKeyword::parse(input), None, "{input:?}");
        assert_eq!(AnchorSizeKeyword::parse(input), None, "{input:?}");
    }
}

#[test]
fn root_font_units_use_root_font_size_and_ratio() {
    let limits = StyleLimits::default();
    let ctx = EvalContext {
        font_size: 20.0,
        root_font_size: 40.0,
        ch_ratio: 0.5,
        ex_ratio: 0.4,
        ic_ratio: 1.0,
        cap_ratio: 0.7,
        zoom: 2.0,
        ..EvalContext::default()
    };
    for (input, px) in [
        ("1rch", 40.0),
        ("1rex", 32.0),
        ("1ric", 80.0),
        ("1rcap", 56.0),
        ("2rch", 80.0),
        ("1ch", 10.0),
        ("1ex", 8.0),
    ] {
        assert_eq!(
            parse_length_or_pct(input, &ctx, &limits),
            Some(ResolvedLengthPct::Px(px)),
            "{input}"
        );
    }
}

#[test]
fn viewport_axis_units_follow_writing_mode() {
    let limits = StyleLimits::default();
    let horizontal = EvalContext {
        viewport_width: 1000.0,
        viewport_height: 600.0,
        container_width: 200.0,
        container_height: 100.0,
        ..EvalContext::default()
    };
    let vertical = EvalContext {
        writing_mode: WritingMode::VerticalRl,
        ..horizontal
    };
    for (input, h, v) in [
        ("1vi", px(10.0), px(6.0)),
        ("1vb", px(6.0), px(10.0)),
        ("1svi", px(10.0), px(6.0)),
        ("1svb", px(6.0), px(10.0)),
        ("1lvi", px(10.0), px(6.0)),
        ("1lvb", px(6.0), px(10.0)),
        ("1dvi", px(10.0), px(6.0)),
        ("1dvb", px(6.0), px(10.0)),
        ("1svmin", px(6.0), px(6.0)),
        ("1svmax", px(10.0), px(10.0)),
        ("1lvmin", px(6.0), px(6.0)),
        ("1lvmax", px(10.0), px(10.0)),
        ("1dvmin", px(6.0), px(6.0)),
        ("1dvmax", px(10.0), px(10.0)),
        ("1vmin", px(6.0), px(6.0)),
        ("1vmax", px(10.0), px(10.0)),
        ("1vw", px(10.0), px(10.0)),
        ("1vh", px(6.0), px(6.0)),
        ("1cqi", px(2.0), px(1.0)),
        ("1cqb", px(1.0), px(2.0)),
        ("1cqw", px(2.0), px(2.0)),
        ("1cqh", px(1.0), px(1.0)),
        ("1vx", None, None),
    ] {
        assert_eq!(
            parse_length_or_pct(input, &horizontal, &limits),
            h,
            "{input} horizontal"
        );
        assert_eq!(
            parse_length_or_pct(input, &vertical, &limits),
            v,
            "{input} vertical"
        );
    }
    assert!(needs_element_context("calc(1vi + 1px)"));
    assert!(needs_element_context("calc(1svmin + 1px)"));
    assert!(needs_element_context("calc(1px + 1em)"));
    assert!(!needs_element_context("calc(1px + 1cm)"));
    assert_eq!(
        crate::cascade::rule_index::compile_value(
            crate::properties::PropertyId::Width,
            "1vi",
            &StyleLimits::default()
        ),
        crate::cascade::rule_index::CompiledValue::RawNoVar
    );
}

#[test]
fn infinite_calc_terms_clamp_when_they_leave_calc() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    for (input, expected) in [
        (
            "calc(infinity * 1px - infinity * 1%)",
            calc(MAX_LENGTH_PX, f32::MIN),
        ),
        ("calc(infinity * 1px)", px(MAX_LENGTH_PX)),
        ("calc(infinity * 1%)", pct(f32::MAX)),
        ("calc(NaN * 1px)", px(0.0)),
        ("calc(NaN * 1%)", pct(0.0)),
        ("calc(10px + 5%)", calc(10.0, 5.0)),
        ("calc(1px * 1px)", None),
    ] {
        assert_eq!(eval_calc(input, &c, &l), expected, "{input}");
    }
}

#[test]
fn number_or_percentage_rejects_lengths() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    for (input, expected) in [
        ("calc(25% * 2)", Some(0.5)),
        ("clamp(50%, 60%, 70%)", Some(0.6)),
        ("calc(0%)", Some(0.0)),
        ("min(0%)", Some(0.0)),
        ("calc(0.5)", Some(0.5)),
        ("calc(1em / 1px)", Some(16.0)),
        ("calc(1em / 1px * 50%)", Some(8.0)),
        ("calc(100% + sign(1em - 1px) * 50%)", Some(1.5)),
        ("min(0px)", None),
        ("calc(0px)", None),
        ("calc(1px - 1px)", None),
        ("calc(1px)", None),
        ("min(0deg)", None),
    ] {
        assert_eq!(
            eval_number_or_percentage(input, &c, &l),
            expected,
            "{input}"
        );
    }
}

#[test]
fn inverse_trig_returns_angles() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    for (input, expected) in [
        ("asin(1)", Some(90.0)),
        ("acos(0)", Some(90.0)),
        ("atan(1)", Some(45.0)),
        ("asin(0.5)", Some(30.0)),
        ("acos(0.5)", Some(60.0)),
        ("atan(0)", Some(0.0)),
        ("asin(1deg)", None),
    ] {
        match (eval_angle(input, &c, &l), expected) {
            (Some(got), Some(want)) => {
                assert!((got - want).abs() < 1e-6, "{input}: {got} != {want}");
            }
            (None, None) => {}
            other => panic!("{input}: {other:?}"),
        }
    }
    for (input, expected) in [
        ("sin(asin(0.5))", 0.5),
        ("cos(acos(0.5))", 0.5),
        ("tan(atan(1))", 1.0),
        ("sin(0.5)", 0.5_f64.sin()),
        ("sin(0.5rad)", 0.5_f64.sin()),
    ] {
        let got = eval_number(input, &c, &l).expect(input);
        assert!(
            (got - expected).abs() < 1e-6,
            "{input}: {got} != {expected}"
        );
    }
    assert_eq!(eval_number("asin(0.5)", &c, &l), None);
    assert_eq!(eval_number_or_percentage("asin(0.5)", &c, &l), None);
    assert_eq!(eval_calc("calc(1px * atan(1))", &c, &l), None);
}

#[test]
fn atan2_angles_and_unary_sign_spacing() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    for (input, expected) in [
        ("atan2(30deg, 0.261799rad)", Some(63.4349)),
        ("atan2(0, 1)", Some(0.0)),
        ("atan2(1, 1)", Some(45.0)),
        ("atan2(30deg, 1)", None),
        ("atan2(30deg)", None),
        ("calc(+0.26rad)", Some(14.8969)),
        ("calc(+ 0.26rad)", None),
        ("calc(- 0.26rad)", None),
        ("calc(0.26rad)", Some(14.8969)),
        ("calc(-0.26rad)", Some(-14.8969)),
    ] {
        match (eval_angle(input, &c, &l), expected) {
            (Some(got), Some(want)) => {
                assert!((got - want).abs() < 1e-3, "{input}: {got} != {want}");
            }
            (None, None) => {}
            other => panic!("{input}: {other:?}"),
        }
    }
    for (input, expected) in [
        ("calc(-1px)", px(-1.0)),
        ("calc(1px + -2px)", px(-1.0)),
        ("calc(1px - -2px)", px(3.0)),
        ("calc(+1px)", px(1.0)),
        ("calc(-infinity * 1px)", px(-MAX_LENGTH_PX)),
        ("calc(- 1px)", None),
        ("calc(-(1px))", None),
        ("calc(+(1px))", None),
        ("calc(-sin(0))", None),
    ] {
        assert_eq!(eval_calc(input, &c, &l), expected, "{input}");
    }
}

#[test]
fn calc_percent_fast_path_respects_depth_limit() {
    let ctx = EvalContext::default();
    let limits = StyleLimits {
        max_nesting_depth: 8,
        ..StyleLimits::default()
    };
    let deep = format!("{}50%{}", "calc(".repeat(50), ")".repeat(50));
    assert_eq!(parse_length_or_pct_tree(&deep, &ctx, &limits), None);
    let at_cap = format!("{}50%{}", "calc(".repeat(7), ")".repeat(7));
    assert_eq!(
        parse_length_or_pct_tree(&at_cap, &ctx, &limits),
        Some(CalcLength::Pct(50.0))
    );
}

#[test]
fn caller_depth_counts_toward_calc_nesting_limit() {
    let ctx = EvalContext::default();
    let limits = StyleLimits::default();
    assert!(parse_length_or_pct_at_depth("calc(1px)", &ctx, &limits, 128).is_none());
    assert_eq!(
        parse_length_or_pct_at_depth("calc(1px)", &ctx, &limits, 0),
        px(1.0)
    );
}

#[test]
fn resolve_calc_expr_and_anchor_percentages_stay_finite() {
    use crate::computed::StylePool;
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let mut pool = StylePool::new();
    let intern = |expr: &str, pool: &mut StylePool| match parse_length_or_pct_tree(expr, &c, &l) {
        Some(CalcLength::Expr(node)) => pool.intern_calc_expr(node),
        other => panic!("expected Expr for {expr}, got {other:?}"),
    };
    let id = intern("max(1e38%, 1px)", &mut pool);
    assert!(pool.resolve_calc_expr(id, 1000.0).is_finite());
    let id = intern("calc(max(1e38%, 1px) - max(1e38%, 1px))", &mut pool);
    assert!(pool.resolve_calc_expr(id, 1000.0).is_finite());
    let node = anchor_node("anchor(--a 1e300%)", anchor_flags()).expect("anchor parses");
    let CalcNode::Anchor(anchor) = node else {
        panic!("expected Anchor: {node:?}");
    };
    assert!(matches!(&anchor.side, AnchorSide::Percentage(pct) if pct.is_finite()));
}

#[test]
fn min_args_do_not_quadratically_copy_nodes() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let run = |n: usize| -> usize {
        let mut s = String::from("min(");
        for i in 0..n {
            if i > 0 {
                s.push(',');
            }
            s.push_str(if i % 2 == 0 { "1px" } else { "1%" });
        }
        s.push(')');
        FLATTEN_MOVES.set(0);
        assert!(matches!(
            parse_length_or_pct_tree(&s, &c, &l),
            Some(CalcLength::Expr(_))
        ));
        FLATTEN_MOVES.get()
    };
    let (m1, m2) = (run(500), run(1000));
    assert!(m2 <= m1 * 3, "m1={m1}, m2={m2}");
    assert!(matches!(
        parse_length_or_pct_tree("min(1px, 1%)", &c, &l),
        Some(CalcLength::Expr(_))
    ));
}

#[test]
fn sum_args_do_not_quadratically_copy_nodes() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let run = |n: usize| -> usize {
        let terms = vec!["min(1px,1%)"; n];
        let s = format!("calc({})", terms.join(" + "));
        SUM_MOVES.set(0);
        assert!(
            matches!(
                parse_length_or_pct_tree(&s, &c, &l),
                Some(CalcLength::Expr(_))
            ),
            "n={n} rejected"
        );
        SUM_MOVES.get()
    };
    let (m1, m2) = (run(128), run(256));
    assert!(m2 <= m1 * 3, "m1={m1}, m2={m2}");
}

#[test]
fn normal_calc_sum_serializes_in_order() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let Some(CalcLength::Expr(node)) =
        parse_length_or_pct_tree("calc(min(1px, 1%) + 2px + min(3px, 2%))", &c, &l)
    else {
        panic!("expected a calc expression");
    };
    assert_eq!(
        crate::computed::serialize::fmt_calc(&node),
        "calc(2px + min(1px, 1%) + min(3px, 2%))"
    );
}

#[test]
fn calc_hash_counts_boxed_children_and_agrees_with_eq() {
    let leaf = CalcNode::Linear { px: 1.0, pct: 0.0 };
    let nodes = [
        CalcNode::Scale {
            factor: 2.0,
            child: Box::new(leaf.clone()),
        },
        CalcNode::NonNegative(Box::new(leaf.clone())),
        CalcNode::Abs(Box::new(leaf.clone())),
        CalcNode::Anchor(Box::new(AnchorFunction {
            target: None,
            side: AnchorSide::Keyword(AnchorSideKeyword::Top),
            fallback: Some(Box::new(leaf.clone())),
        })),
        CalcNode::AnchorSize(Box::new(AnchorSizeFunction {
            target: None,
            size: None,
            fallback: Some(Box::new(leaf.clone())),
        })),
        CalcNode::CalcSize {
            basis: CalcSizeBasis::Node(Box::new(leaf.clone())),
            expr: Box::new(leaf.clone()),
        },
    ];
    let hash = |value: &CalcNode| {
        let mut hasher = crate::hash::KeyedHasher::default();
        value.hash(&mut hasher);
        (hasher.finish(), hasher.payload())
    };
    for node in &nodes {
        let copy = (*node).clone();
        assert_eq!(node, &copy);
        let (first, payload) = hash(node);
        assert_eq!(hash(&copy), (first, payload));
        assert!(payload >= 32, "boxed child uncounted for {node:?}");
    }
}

#[test]
fn calc_size_basis_counts_against_the_fits_depth_bound() {
    fn wrap(n: usize, leaf: &str) -> String {
        let mut s = leaf.to_owned();
        for _ in 0..n {
            s = format!("10px + 2 * clamp(1px, {s}, 10%)");
        }
        s
    }
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    let basis = wrap(120, "50%");
    let expr = wrap(120, "size");
    let deep = format!("calc-size(calc-size({basis}, {expr}), 10px)");
    assert!(parse_calc_size_keyword(&deep, &c, &l).is_none());
    let nested =
        parse_calc_size_keyword("calc-size(calc-size(50%, size + 10px), size * 2)", &c, &l)
            .expect("nested calc-size");
    assert_eq!(nested.resolve(0.0, 50.0), 100.0);
}

#[test]
fn calc_size_accepts_negative_offset_basis() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(
        eval_calc("calc-size(calc(50% - 10px), size + 20px)", &c, &l),
        calc(10.0, 50.0)
    );
}

#[test]
fn nan_propagates_after_unresolved_minmax_and_sum() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(
        eval_calc("max(10px, 50%, calc(NaN * 1px))", &c, &l),
        px(0.0)
    );
    assert_eq!(
        eval_calc("calc(min(10px, 50%) + calc(NaN * 1px))", &c, &l),
        px(0.0)
    );
    assert_eq!(eval_calc("abs(calc(NaN * 1px) + 50%)", &c, &l), px(0.0));
}

#[test]
fn round_hypot_atan2_and_log_match_values_4() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(eval_calc("round(up, 5px, -10px)", &c, &l), px(10.0));
    assert_eq!(eval_calc("round(down, 5px, -10px)", &c, &l), px(0.0));
    assert_eq!(eval_calc("round(nearest, -15px, 10px)", &c, &l), px(-10.0));
    assert_eq!(eval_calc("hypot(30px, 40px)", &c, &l), px(50.0));
    assert_eq!(eval_angle("atan2(10px, 10px)", &c, &l), Some(45.0));
    assert_eq!(eval_number("log(0, 2)", &c, &l), Some(f64::from(f32::MIN)));
}

#[test]
fn math_zero_not_length_and_pow_requires_numbers() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(parse_length_or_pct("min(0)", &c, &l), None);
    assert_eq!(parse_length_or_pct("abs(0)", &c, &l), None);
    assert_eq!(parse_length_or_pct("sign(0px)", &c, &l), None);
    assert_eq!(eval_calc("pow(2px, 3px)", &c, &l), None);
    assert_eq!(eval_angle("pow(2deg, 3deg)", &c, &l), None);
}

#[test]
fn whitespace_before_percent_rejected() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(parse_length_or_pct("50 %", &c, &l), None);
    assert_eq!(eval_number_or_percentage("50 %", &c, &l), None);
    assert_eq!(parse_length_or_pct("50%", &c, &l), pct(50.0));
}

#[test]
fn min_max_accept_more_than_inline_args() {
    let (c, l) = (EvalContext::default(), StyleLimits::default());
    assert_eq!(
        eval_calc("min(9px, 8px, 7px, 6px, 5px, 4px)", &c, &l),
        px(4.0)
    );
    assert_eq!(
        eval_calc("max(1px, 2px, 3px, 4px, 5px, 6px)", &c, &l),
        px(6.0)
    );
}
