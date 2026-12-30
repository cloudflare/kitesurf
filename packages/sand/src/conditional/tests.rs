use super::*;
use crate::dom::DefaultMediaEnv;

fn mq(query: &str) -> bool {
    let media = DefaultMediaEnv {
        width: 800.0,
        height: 600.0,
        dpr: 2.0,
        media_type: MediaType::Screen,
        dark: true,
        reduced_motion: true,
        ..Default::default()
    };
    eval_media_query_list(query, &media, &StyleLimits::default())
}

fn sup(cond: &str) -> bool {
    eval_supports_condition(cond, &StyleLimits::default())
}

#[test]
fn fixed_and_legacy_media_features() {
    let limits = crate::limits::StyleLimits::default();
    let media = crate::dom::DefaultMediaEnv {
        width: 800.0,
        height: 600.0,
        dpr: 2.0,
        ..Default::default()
    };
    let eval = |query: &str| eval_media_query_list(query, &media, &limits);
    assert!(eval("(-webkit-min-device-pixel-ratio: 2)"));
    assert!(eval("(min-device-width: 100px)"));
    assert!(eval("(device-aspect-ratio: 4/3)"));
    assert!(eval("(update: fast)"));
    assert!(eval("(color-gamut: srgb)"));
    assert!(eval("(scripting: enabled)"));
    assert!(!eval("(update: bogus)"));
    assert!(!eval("(prefers-contrast)"));
}

#[test]
fn boolean_and_general_enclosed_media_conditions() {
    let limits = crate::limits::StyleLimits::default();
    let media = crate::dom::DefaultMediaEnv::default();
    let eval = |query: &str| eval_media_query_list(query, &media, &limits);
    assert!(eval("(orientation)"));
    assert!(eval("(prefers-color-scheme)"));
    assert!(!eval("(prefers-reduced-motion)"));
    assert!(eval("(foo(1) or (min-width: 1px))"));
}

#[test]
fn emulated_contrast_forced_colors_and_gamut_match() {
    let media = DefaultMediaEnv {
        contrast: crate::dom::PrefersContrast::More,
        forced_colors: true,
        gamut: crate::dom::ColorGamut::P3,
        ..Default::default()
    };
    let eval = |query: &str| eval_media_query_list(query, &media, &StyleLimits::default());
    assert!(eval("(prefers-contrast: more)"));
    assert!(!eval("(prefers-contrast: less)"));
    assert!(eval("(forced-colors: active)"));
    assert!(!eval("(forced-colors: none)"));
    assert!(eval("(color-gamut: srgb)"));
    assert!(eval("(color-gamut: p3)"));
    assert!(!eval("(color-gamut: rec2020)"));
}

#[test]
fn supports_custom_property_with_only_important() {
    let limits = crate::limits::StyleLimits::default();
    assert!(eval_supports_condition("(--x: !important)", &limits));
    assert!(!eval_supports_condition("(color: !important)", &limits));
}

#[test]
fn media_queries_basic() {
    assert!(mq(""));
    assert!(mq("   "));
    assert!(mq("screen"));
    assert!(!mq("print"));
    assert!(mq("print, screen"));
    assert!(mq("only screen and (min-width: 600px)"));
    assert!(mq("not print"));
    assert!(!mq("tv"));
    assert!(mq("screen and (min-width: 600px) and (max-width: 1000px)"));
    assert!(mq("(min-width: 50em) and (max-height: 40rem)"));
    assert!(mq("(width < 400px) or (width > 700px)"));
    assert!(!mq("not (width > 700px)"));
}

#[test]
fn media_queries_features_and_ranges() {
    assert!(mq("(width >= 800px)"));
    assert!(mq("(400px <= width <= 1000px)"));
    assert!(!mq("(width > 1000px)"));
    assert!(mq("(orientation: landscape)"));
    assert!(!mq("(orientation: portrait)"));
    assert!(mq("(prefers-color-scheme: dark)"));
    assert!(!mq("(prefers-color-scheme: light)"));
    assert!(mq("(prefers-reduced-motion: reduce)"));
    assert!(!mq("(prefers-reduced-motion: no-preference)"));
    assert!(mq("(min-resolution: 192dpi)"));
    assert!(mq("(aspect-ratio: 4/3)"));
    assert!(mq("(hover: hover) and (pointer: fine)"));
    assert!(mq("(color)"));
    assert!(mq("(min-color: 8)"));
    assert!(!mq("(color: 0)"));
    assert!(mq("(min-width: 8in) and (max-width: 100000mm)"));
    assert!(mq("(max-width: calc(1120px - 1px))"));
    assert!(mq("(min-width: max(700px, 10px))"));
    assert!(mq("(width >= clamp(700px, 50vw, 900px))"));
    assert!(!mq("(max-width: calc(800px - 1px))"));
    assert!(!mq("(min-width: calc(800px + 1px))"));
    assert!(!mq("(min-width: 10%)"));
    assert!(!mq("(max-width: calc(10% + 1px))"));
    assert!(mq("(any-pointer: fine)") && mq("(any-hover: hover)"));
    assert!(mq("(pointer)") && mq("(hover)"));
    assert!(mq("(any-pointer)") && mq("(any-hover)"));
    assert!(!mq("(pointer: coarse)") && !mq("(any-pointer: coarse)"));
    assert!(!mq("(hover: none)") && !mq("(any-hover: none)"));
    assert!(mq(
        "(min-width: 600pt) and (min-width: 50pc) and (min-width: 21cm)"
    ));
    assert!(!mq("(unknown-feature: 1px)"));
}

#[test]
fn resolution_exponents_and_math_match_chrome() {
    let limits = StyleLimits::default();
    let media = DefaultMediaEnv {
        width: 800.0,
        height: 600.0,
        dpr: 2.0,
        ..Default::default()
    };
    let eval = |query: &str| eval_media_query_list(query, &media, &limits);
    assert!(eval("(max-resolution: 1e2dppx)"));
    assert!(eval("(min-resolution: 1e-2dppx)"));
    assert!(eval("(max-resolution: calc(200dppx / 2))"));
    assert!(eval("(min-resolution: calc(1dppx + 1dpi))"));
    assert!(eval("(min-resolution: min(1dppx, 2dppx))"));
    assert!(eval("(min-resolution: max(1dppx, 2dppx))"));
    assert!(eval("(min-resolution: clamp(1dppx, 2dppx, 3dppx))"));
    assert!(eval("(max-resolution: 200dpi)"));
    assert!(eval("(min-resolution: calc(2.54dpcm))"));
    assert!(eval("(min-resolution: 1X)"));
    assert!(eval("(min-resolution: 0dppx)"));
    assert!(eval("(min-resolution: calc(-1dppx))"));
    assert!(!eval("(max-resolution: calc(-1dppx))"));
    assert!(!eval("(max-resolution: calc(1dppx + 1))"));
    assert!(!eval("(min-resolution: calc(1dppx * 1dppx))"));
    assert!(!eval("(min-resolution: -1dppx)"));
    let cases = [
        ("1e2dppx", 100.0),
        ("1e2dpi", 100.0 / 96.0),
        ("calc(200dppx / 2)", 100.0),
        ("min(1dppx, 2dppx)", 1.0),
        ("clamp(1dppx, 2dppx, 3dppx)", 2.0),
        ("calc(-1dppx)", 0.0),
    ];
    for (value, expected) in cases {
        let got = parse_resolution(value, &limits).unwrap();
        assert!((got - expected as f32).abs() < 1e-4, "{value}: {got}");
    }
    assert_eq!(parse_resolution("calc(1dppx + 1)", &limits), None);
    assert_eq!(parse_resolution("calc(1dppx * 1dppx)", &limits), None);
    assert_eq!(parse_resolution("-1dppx", &limits), None);
}

#[test]
fn media_adversarial_depth() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        ..StyleLimits::default()
    };
    let media = DefaultMediaEnv::default();
    let deep = format!("{}width: 800px{}", "(".repeat(64), ")".repeat(64));
    assert!(!eval_media_query_list(&deep, &media, &limits));
    let nested = format!("{}width: 1px{}", "not (".repeat(64), ")".repeat(64));
    assert!(!eval_media_query_list(&nested, &media, &limits));
}

#[test]
fn media_unknown_comments_and_ratio_ranges() {
    assert!(!mq("not (foo: bar)"));
    assert!(!mq("not (color)"));
    assert!(!mq("(foo: bar)"));
    assert!(mq("(foo: bar) or (width >= 800px)"));
    assert!(!mq("(foo: bar) and (width >= 800px)"));
    assert!(mq("not print and foo(1)"));
    assert!(mq("not print and (width > = 1px)"));
    assert!(!mq("not all and foo(1)"));
    assert!(mq("(foo) or (min-width: 1px)"));
    assert!(!mq("not print and bogus"));
    assert!(!mq("(aspect-ratio >= 2 / 1)"));
    assert!(mq("not (aspect-ratio >= 2 / 1)"));
    assert!(mq("/*c*/ screen"));
    assert!(!mq("/*c*/ print"));
    assert!(mq("screen /*c*/ and (min-width: 100px)"));
    assert!(mq("(aspect-ratio >= 1 / 9)"));
    assert!(mq("(aspect-ratio >= 4 / 3)"));
}

#[test]
fn supports_nested_conditions_and_comments() {
    assert!(sup("(selector(div) and (display: grid))"));
    assert!(sup("selector(div) and (display: grid)"));
    assert!(!sup("(display: grid) and(display: grid)"));
    assert!(!sup("not(display: nope)"));
    assert!(sup("/*c*/ (display: grid)"));
    assert!(!sup("(selector(div) and (unknown-prop: x))"));
    assert!(!sup("/*c*/ (unknown-prop: x)"));
}

#[test]
fn supports_conditions() {
    assert!(sup("(display: grid)"));
    assert!(sup("(display: inline-block !important)"));
    assert!(sup("(display: inline-block ! /*x*/ important)"));
    assert!(!sup("(display: inline-block !important !important)"));
    assert!(!sup("(!important)"));
    assert!(!sup("(display: !important)"));
    assert!(sup("(margin: 0)"));
    assert!(sup("(--brand: red)"));
    assert!(sup("(--brand: )"));
    assert!(sup("((-webkit-mask-image:none) or (mask-image:none))"));
    assert!(sup("(mask: none)") && sup("(-webkit-mask: none)"));
    assert!(sup("(-webkit-transform: rotate(1deg))"));
    assert!(!sup("(-webkit-transform: bogus)"));
    assert!(sup("(-webkit-transition: all 1s)"));
    assert!(sup("(-webkit-border-radius: 1px)"));
    assert!(sup("(-webkit-flex: 1)"));
    assert!(sup("(-webkit-background-clip: text)"));
    assert!(!sup("(-webkit-background-clip: border-area)"));
    assert!(sup("(-webkit-writing-mode: vertical-rl)"));
    assert!(!sup("(-webkit-writing-mode: lr)"));
    assert!(sup("(-webkit-perspective: 100)"));
    assert!(sup("(-webkit-box-decoration-break: clone)"));
    assert!(sup("(-webkit-line-break: strict)"));
    assert!(sup("(-webkit-text-combine: none)"));
    assert!(sup("(-webkit-text-orientation: sideways)"));
    assert!(sup("(-webkit-mask-composite: source-in)"));
    assert!(!sup("(-webkit-mask-composite: add)"));
    assert!(!sup("(mask-composite: source-in)"));
    assert!(sup("(mask-composite: add)"));
    assert!(!sup("(-webkit-ruby-position: over)"));
    assert!(!sup("(mask-unknown: none)"));
    assert!(!sup("(unknown-prop: 1px)"));
    assert!(sup("not (unknown-prop: 1px)"));
    assert!(sup("(display: grid) and (color: red)"));
    assert!(!sup("(display: grid) and (unknown-prop: x)"));
    assert!(sup("(unknown-prop: x) or (display: grid)"));
    assert!(sup("font-tech(color-COLRv1)"));
    assert!(!sup("font-tech(unknown)"));
    assert!(sup("font-format(woff2)") && sup("font-format(woff)"));
    assert!(sup("font-format(opentype)") && sup("font-format(truetype)"));
    assert!(!sup("font-format(unknown)"));
    assert!(sup("selector(h2 > p)"));
    assert!(sup("(selector(h2 > p))"));
    assert!(!sup("selector(h2 >)"));
    assert!(sup("selector(:is(.a))"));
    assert!(!sup("selector(:is(:foo))"));
    assert!(!sup("selector(:is(:foo, .a))"));
    assert!(!sup(""));
}

#[test]
fn supports_adversarial_depth() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        ..StyleLimits::default()
    };
    let deep = format!("{}(display: grid){}", "(".repeat(64), ")".repeat(64));
    assert!(!eval_supports_condition(&deep, &limits));
}

#[test]
fn supports_condition_depth_reduces_value_limits() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        ..StyleLimits::default()
    };
    let leaf = "(width: calc(calc(1px)))";
    let top = format!("(display: block) and {leaf}");
    assert!(eval_supports_condition(&top, &limits));
    let wrap = |leaf: &str| format!("{}{leaf}{}", "(".repeat(6), ")".repeat(6));
    let deep = wrap(leaf);
    assert!(!eval_supports_condition(&deep, &limits));
    assert!(eval_supports_condition(&wrap("(width: 1px)"), &limits));
    let ordinary = "(selector(:is(.a, .b)) and ((width: calc(1px + 1px)) and (display: block)))";
    assert!(eval_supports_condition(ordinary, &StyleLimits::default()));
}

#[test]
fn media_condition_depth_reduces_calc_limits() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        ..StyleLimits::default()
    };
    let media = DefaultMediaEnv {
        width: 800.0,
        height: 600.0,
        dpr: 2.0,
        media_type: MediaType::Screen,
        dark: true,
        reduced_motion: true,
        ..Default::default()
    };
    let leaf = "(width > calc(calc(1px)))";
    assert!(eval_media_query_list(leaf, &media, &limits));
    let wrap = |leaf: &str| format!("{}{leaf}{}", "(".repeat(6), ")".repeat(6));
    let deep = wrap(leaf);
    assert!(!eval_media_query_list(&deep, &media, &limits));
    assert!(eval_media_query_list(
        &wrap("(width > 1px)"),
        &media,
        &limits
    ));
    let ordinary = "(width > calc(100px + 1px)) and ((height > 100px) or (width < 100px))";
    assert!(eval_media_query_list(
        ordinary,
        &media,
        &StyleLimits::default()
    ));
}
#[test]
fn split_top_level_handles_overlapping_separators() {
    let parts = split_top_level("a::b", |s, i, _| {
        s.get(i..i + 2).filter(|&w| w == "::").map(|_| 2)
    });
    let triple = split_top_level("a:::b", |s, i, _| {
        s.get(i..i + 2).filter(|&w| w == "::").map(|_| 2)
    });
    let comma = split_top_level("a,b", |s, i, _| {
        s.get(i..i + 1).filter(|&w| w == ",").map(|_| 1)
    });
    assert_eq!(parts, vec!["a", "b"]);
    assert_eq!(triple, vec!["a", ":b"]);
    assert_eq!(comma, vec!["a", "b"]);
}

#[test]
fn supports_rejects_malformed_substitution_calls() {
    let refused = [
        "var()",
        "var(a)",
        "var(--)",
        "var(--a b)",
        "env()",
        "env(1)",
        "env(a b)",
        "attr()",
        "attr(1)",
        "attr(a b c)",
        "attr(,)",
        "attr(a|b)",
    ];
    for bad in refused {
        assert!(!sup(&format!("(width: {bad})")), "{bad}");
    }
    let accepted = [
        "var(--a)",
        "var(--a,)",
        "var(--a, )",
        "var(--a, x y)",
        "env(a)",
        "env(a, 1px)",
        "env(a 1)",
        "env(viewport-segment-width 0 0)",
        "env(a 1, 2px)",
        "attr(a)",
        "attr(a, )",
        "attr(a foo)",
        "attr(a type(<length>))",
    ];
    for good in accepted {
        assert!(sup(&format!("(width: {good})")), "{good}");
    }
}

#[test]
fn supports_not_chain_reduces_color_and_paren_depth() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        ..StyleLimits::default()
    };
    let color = format!(
        "{}blue{}",
        "color-mix(in srgb,red,".repeat(6),
        ")".repeat(6)
    );
    let cond = format!("{}(color:{color})", "not ".repeat(6));
    assert!(!eval_supports_condition(&cond, &limits));
}

#[test]
fn invalid_supports_and_media_negations_stay_false() {
    assert!(!sup(r#"(unknown-prop: "a) or (display: block) or (x: ")"#));
    assert!(!sup("not foo"));
    assert!(!sup("not"));
    assert!(!mq("not"));
    assert!(!mq("not all extra"));
    assert!(!mq("not 123"));
    assert!(sup("not (unknown-prop: 1px)"));
    assert!(sup("not unknown-fn(1)"));
    assert!(mq("not speech"));
}

#[test]
fn rejects_mixed_and_or_bad_ranges_and_short_circuit_garbage() {
    assert!(!sup("(display: block) and (color: red) or (display: flex)"));
    assert!(!sup("(display: block) and not (color: red)"));
    assert!(!mq("screen and (min-width: 1px) or (max-width: 10000px)"));
    assert!(!mq("not ((min-width: 99999px) and bogus)"));
    assert!(mq("foo(1) or (color)"));
    assert!(!mq("foo(1) and (color)"));
    assert!(mq("not (monochrome)"));
    assert!(!mq("(monochrome)"));
    assert!(mq("(color-index: 0)"));
    assert!(!mq("(400px < width > 100px)"));
    assert!(!mq("not (9999px < width < bogus)"));
    assert!(mq("(400px <= width <= 1000px)"));
}

#[test]
fn supports_url_comment_custom_prop_and_ratio_inf() {
    assert!(sup("(background-image: url(https://a.com/*b.png))"));
    assert!(sup("selector(a:/*c*/hover)"));
    assert!(sup("(--x: )"));
    assert!(!sup("(--a b: 1)"));
    assert!(!mq("(aspect-ratio < inf)"));
}
