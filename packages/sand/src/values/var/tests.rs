use super::*;
use rustc_hash::FxHashMap;

fn lookup_of(pairs: &[(&'static str, &'static str)]) -> FxHashMap<&'static str, &'static str> {
    pairs.iter().copied().collect()
}

fn sources<'a>(
    custom: &'a dyn Fn(&str) -> Option<&'a str>,
    attr: &'a dyn Fn(&str) -> Option<&'a str>,
) -> Sources<'a, 'a> {
    Sources {
        custom,
        attr,
        custom_tainted: &NO_TAINT,
    }
}

#[test]
fn var_name_keeps_the_space_that_ends_a_hex_escape() {
    assert_eq!(var_name_of("--a\\2e b, x"), Some("--a\\2e b"));
    assert_eq!(var_name_of("--a b"), None);
}

#[test]
fn substitutes_and_uses_fallbacks() {
    let map = lookup_of(&[("--x", "10px"), ("--color", "red")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    let out = substitute_vars("var(--x) solid var(--color)", &lookup, &limits);
    assert_eq!(out, Ok("10px solid red".to_owned()));
    let fb = substitute_vars("var(--missing, 2px)", &lookup, &limits);
    assert_eq!(fb, Ok("2px".to_owned()));
    let nested = substitute_vars("var(--missing, var(--x))", &lookup, &limits);
    assert_eq!(nested, Ok("10px".to_owned()));
    let empty = substitute_vars("var(--missing)", &lookup, &limits);
    assert_eq!(empty, Err(VarError::Missing));
    let quoted = substitute_vars("\"var(--x)\"", &lookup, &limits);
    assert_eq!(quoted, Ok("\"var(--x)\"".to_owned()));
}

#[test]
fn detects_cycles_and_bounds_expansion() {
    let map = lookup_of(&[
        ("--a", "var(--b)"),
        ("--b", "var(--a)"),
        ("--s", "var(--s)"),
    ]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    assert_eq!(
        substitute_vars("var(--a)", &lookup, &limits),
        Err(VarError::Cycle)
    );
    assert_eq!(
        substitute_vars("var(--s)", &lookup, &limits),
        Err(VarError::Cycle)
    );
    let mut laughs: FxHashMap<String, String> = FxHashMap::default();
    laughs.insert("--a0".to_owned(), "x".to_owned());
    for level in 1..10 {
        let prev = format!("var(--a{})", level - 1);
        laughs.insert(format!("--a{level}"), format!("{prev} {prev}"));
    }
    let laughs_lookup = |name: &str| laughs.get(name).map(String::as_str);
    let small = StyleLimits {
        max_var_bytes: 64,
        ..StyleLimits::default()
    };
    let bomb = substitute_vars("var(--a9)", &laughs_lookup, &small);
    assert_eq!(bomb, Err(VarError::LimitExceeded));
}

#[test]
fn cyclic_custom_property_uses_outer_fallback() {
    let map = lookup_of(&[("--c", "var(--c, blue)")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    assert_eq!(lookup("--c"), Some("var(--c, blue)"));
    assert_eq!(
        substitute_vars("var(--c, red)", &lookup, &limits).ok(),
        Some("red".to_owned())
    );
    assert_eq!(substitute_vars("var(--c)", &lookup, &limits).ok(), None);
}

#[test]
fn enforces_depth_and_name_syntax() {
    let map = lookup_of(&[("--a", "var(--b)"), ("--b", "var(--c)"), ("--c", "1px")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits {
        max_var_depth: 2,
        ..StyleLimits::default()
    };
    let deep = substitute_vars("var(--a)", &lookup, &limits);
    assert_eq!(deep, Err(VarError::LimitExceeded));
    let bad = substitute_vars("var(nope)", &lookup, &StyleLimits::default());
    assert_eq!(bad, Err(VarError::Malformed));
}

#[test]
fn borrows_simple_var_without_allocation() {
    let expected: &'static str = "10px";
    let map = lookup_of(&[
        ("--x", expected),
        ("--nested", "var(--x)"),
        ("--env", "env(safe-area-inset-top)"),
    ]);
    let lookup = |name: &str| map.get(name).copied();
    let borrowed = try_borrow_simple_var("var(--x)", lookup);
    assert!(borrowed.is_some_and(|value| std::ptr::eq(value, expected)));
    assert_eq!(try_borrow_simple_var("  VAR( --x ) ", lookup), Some("10px"));
    assert_eq!(try_borrow_simple_var("var(--missing)", lookup), None);
    assert_eq!(try_borrow_simple_var("var(--x, red)", lookup), Some("10px"));
    assert_eq!(
        try_borrow_simple_var("var(--missing, 2px)", lookup),
        Some("2px")
    );
    assert_eq!(
        try_borrow_simple_var("var(--missing, rgb(1 2 3))", lookup),
        Some("rgb(1 2 3)")
    );
    assert_eq!(
        try_borrow_simple_var("var(--missing, var(--x))", lookup),
        None
    );
    assert_eq!(
        try_borrow_simple_var("var(--missing, env(a))", lookup),
        None
    );
    assert_eq!(try_borrow_simple_var("var(--nested)", lookup), None);
    assert_eq!(try_borrow_simple_var("var(--env)", lookup), None);
    assert_eq!(try_borrow_simple_var("var()", lookup), None);
    assert_eq!(try_borrow_simple_var("var(--)", lookup), None);
    assert_eq!(try_borrow_simple_var("var(-- x)", lookup), None);
    assert_eq!(try_borrow_simple_var("var(--x) solid", lookup), None);
    assert_eq!(try_borrow_simple_var("1px", lookup), None);
}

#[test]
fn collects_deeply_nested_references_linearly() {
    let mut text = String::from("var(--a0");
    for level in 1..200 {
        text.push_str(&format!(", var(--a{level}"));
    }
    text.push_str(&")".repeat(200));
    let mut refs = Vec::new();
    collect_var_references(&text, &mut refs);
    let expected: Vec<String> = (0..200).map(|n| format!("--a{n}")).collect();
    assert_eq!(
        refs.iter().map(|&(name, _)| name).collect::<Vec<_>>(),
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    refs.clear();
    collect_var_references("var(--bad", &mut refs);
    assert!(refs.is_empty());
    collect_var_references("var(--a, var(--b)", &mut refs);
    assert_eq!(refs, vec![("--b", None)]);
}

#[test]
fn substitutes_into_reused_buffer() {
    let map = lookup_of(&[("--a", "var(--b)"), ("--b", "12px"), ("--c", "red")]);
    let lookup = |name: &str| map.get(name).copied();
    let sources = Sources {
        custom: &lookup,
        attr: &NO_ATTR,
        custom_tainted: &NO_TAINT,
    };
    let limits = StyleLimits::default();
    let mut buf = String::new();
    assert_eq!(
        substitute_into_with_limit("var(--a) solid var(--c)", &sources, &limits, &mut buf),
        Ok(("12px solid red", false))
    );
    assert_eq!(
        substitute_into_with_limit("1px", &sources, &limits, &mut buf),
        Ok(("1px", false))
    );
}

#[test]
fn braced_var_names_are_refused_and_fallback_braces_kept() {
    let map = lookup_of(&[("--x", "10px")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    let cases = [
        ("var({--x})", Err(VarError::Malformed)),
        ("var(--missing, {red})", Ok("{red}")),
        ("var(--x, {red})", Ok("10px")),
        ("var(--missing, red)", Ok("red")),
    ];
    for (input, expected) in cases {
        assert_eq!(
            substitute_vars(input, &lookup, &limits),
            expected.map(str::to_owned),
            "{input}"
        );
    }
    assert_eq!(
        try_borrow_simple_var("var(--missing, {red})", lookup),
        Some("{red}")
    );
}

#[test]
fn decodes_escaped_function_names() {
    let map = lookup_of(&[("--x", "10px")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    assert_eq!(
        substitute_vars("v\\61 r(--x)", &lookup, &limits),
        Ok("10px".to_owned())
    );
    assert_eq!(
        substitute_vars("x\\76 ar(--x)", &lookup, &limits),
        Ok("x\\76 ar(--x)".to_owned())
    );
}

#[test]
fn borrows_simple_var_edge_syntax() {
    let map = lookup_of(&[("--x", "10px"), ("--nested", "var(--x)")]);
    let lookup = |name: &str| map.get(name).copied();
    assert_eq!(try_borrow_simple_var("var(--x))", lookup), None);
    assert_eq!(try_borrow_simple_var("var(--x, a(b)", lookup), None);
    assert_eq!(try_borrow_simple_var("var(--x) solid", lookup), None);
    assert_eq!(try_borrow_simple_var("var(--x", lookup), None);
    assert_eq!(try_borrow_simple_var("var( --x )", lookup), Some("10px"));
    assert_eq!(try_borrow_simple_var("var(/*c*/--x)", lookup), Some("10px"));
    assert_eq!(
        try_borrow_simple_var("var(--x /*c*/)", lookup),
        Some("10px")
    );
    assert_eq!(try_borrow_simple_var("var(--missing, )", lookup), Some(""));
    assert_eq!(
        try_borrow_simple_var("var(--missing, a, b)", lookup),
        Some("a, b")
    );
    assert_eq!(
        try_borrow_simple_var("var(--missing, \"a)\")", lookup),
        Some("\"a)\"")
    );
    assert_eq!(
        try_borrow_simple_var("var(--missing, \"a,b\")", lookup),
        Some("\"a,b\"")
    );
    assert_eq!(
        try_borrow_simple_var("var(--missing, \"a\\\")\")", lookup),
        Some("\"a\\\")\"")
    );
    assert_eq!(
        try_borrow_simple_var("var(--missing, a /* var(--x) */)", lookup),
        None
    );
    assert_eq!(
        try_borrow_simple_var("var(--missing, var(--nested))", lookup),
        None
    );
    assert_eq!(
        try_borrow_simple_var("var(--nested, var(--x))", lookup),
        None
    );
}

#[test]
fn collect_var_references_skips_env_and_quoted_calls() {
    let mut refs = Vec::new();
    collect_var_references("env(--x)", &mut refs);
    assert!(refs.is_empty());
    collect_var_references("var(--a, \"var(--b)\")", &mut refs);
    assert_eq!(refs, vec![("--a", None)]);
}

#[test]
fn leaves_prefixed_and_malformed_calls_literal_or_invalid() {
    let map = lookup_of(&[("--x", "10px")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    assert_eq!(
        substitute_vars("xvar(--x)", &lookup, &limits),
        Ok("xvar(--x)".to_owned())
    );
    assert_eq!(
        substitute_vars("évar(--x)", &lookup, &limits),
        Ok("évar(--x)".to_owned())
    );
    assert_eq!(
        substitute_vars("var(/*c*/--x)", &lookup, &limits),
        Ok("10px".to_owned())
    );
    assert_eq!(
        substitute_vars("var(--x /*c*/)", &lookup, &limits),
        Ok("10px".to_owned())
    );
    assert_eq!(
        substitute_vars("env(,,)", &lookup, &limits),
        Err(VarError::Malformed)
    );
    assert_eq!(
        substitute_vars("env(a b)", &lookup, &limits),
        Err(VarError::Malformed)
    );
    assert_eq!(
        substitute_vars("var(--missing, )", &lookup, &limits),
        Ok(String::new())
    );
}

#[test]
fn inner_cycle_fallback_stays_a_cycle() {
    let map = lookup_of(&[("--a", "var(--b)"), ("--b", "var(--a, blue)")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    assert_eq!(
        substitute_vars("var(--a)", &lookup, &limits),
        Err(VarError::Cycle)
    );
    assert_eq!(
        substitute_vars("var(--a, red)", &lookup, &limits),
        Ok("red".to_owned())
    );
}

#[test]
fn missing_reference_errors_and_outer_fallback_applies() {
    let map = lookup_of(&[("--a", "var(--missing)"), ("--ok", "red")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    assert_eq!(
        substitute_vars("var(--a, 2px)", &lookup, &limits),
        Ok("2px".to_owned())
    );
    assert_eq!(
        substitute_vars("var(--a)", &lookup, &limits),
        Err(VarError::Missing)
    );
    assert_eq!(
        substitute_vars("var(--ok)", &lookup, &limits),
        Ok("red".to_owned())
    );
    assert_eq!(
        substitute_vars("env(unknown-env)", &lookup, &limits),
        Err(VarError::Missing)
    );
}

#[test]
fn braced_fallbacks_and_env_indices() {
    // WPT css-values/tree-counting and css-env/indexed-env, css-variables fallback cases.
    let lookup = |_: &str| None;
    let limits = StyleLimits::default();
    let run = |input: &str| substitute_vars(input, &lookup, &limits);
    for (input, expected) in [
        ("var(--missing, { rgb(1, 2, 3) })", "{ rgb(1, 2, 3) }"),
        (
            "var(--missing, {Arial, sans-serif} )",
            "{Arial, sans-serif}",
        ),
        ("env(missing-name, {rgb(1, 2, 3)})", "{rgb(1, 2, 3)}"),
        ("var(--missing, {a} {b})", "{a} {b}"),
        ("env(safe-area-inset-top 0, 50px)", "50px"),
        ("env(unknown 0 1, 50px)", "50px"),
        ("env(safe-area-inset-top, 50px)", "0px"),
    ] {
        assert_eq!(run(input), Ok(expected.to_owned()), "{input}");
    }
    assert_eq!(run("env(a -1, 50px)"), Err(VarError::Malformed));
    assert_eq!(run("env(a 0.5, 50px)"), Err(VarError::Malformed));
}

#[test]
fn substitutes_env_with_fallback() {
    let map = lookup_of(&[("--x", "10px")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    let out = substitute_vars(
        "env(safe-area-inset-top) env(safe-area-inset-left)",
        &lookup,
        &limits,
    );
    assert_eq!(out, Ok("0px 0px".to_owned()));
    let fb = substitute_vars("env(unknown-env, var(--x))", &lookup, &limits);
    assert_eq!(fb, Ok("10px".to_owned()));
    let missing = substitute_vars("env(unknown-env)", &lookup, &limits);
    assert_eq!(missing, Err(VarError::Missing));
    let shallow = StyleLimits {
        max_var_depth: 1,
        ..StyleLimits::default()
    };
    assert_eq!(
        substitute_vars("env(a, env(b, 1px))", &lookup, &shallow),
        Err(VarError::LimitExceeded)
    );
}

#[test]
fn raw_string_attr_keeps_nested_calls_literal() {
    let custom = |name: &str| (name == "--token").then_some("topsecret");
    let attr = |name: &str| match name {
        "data-label" => Some("attr(data-secret)"),
        "data-var" => Some("var(--token)"),
        _ => None,
    };
    let sources = sources(&custom, &attr);
    let limits = StyleLimits::default();
    for (input, expected) in [
        ("attr(data-label)", "\"attr(data-secret)\""),
        ("attr(data-var)", "\"var(--token)\""),
        ("attr(data-var type(<custom-ident>))", "topsecret"),
    ] {
        let got = substitute_with_limit(input, &sources, &limits);
        assert_eq!(got, Ok((expected.to_owned(), true)), "{input}");
    }
}

#[test]
fn raw_string_attr_chain_stays_literal() {
    let mut attrs: FxHashMap<String, String> = FxHashMap::default();
    attrs.insert("data-0".to_owned(), String::new());
    for i in 1..=16 {
        attrs.insert(format!("data-{i}"), format!("attr(data-{})", i - 1));
    }
    let no_custom = |_: &str| None;
    let attr = |name: &str| attrs.get(name).map(String::as_str);
    let sources = sources(&no_custom, &attr);
    let limits = StyleLimits {
        max_var_bytes: 64,
        ..StyleLimits::default()
    };
    let got = substitute_with_limit("attr(data-16)", &sources, &limits);
    assert_eq!(got, Ok(("\"attr(data-15)\"".to_owned(), true)));
}

#[test]
fn nested_typed_attr_expansion_respects_output_limit() {
    let mut attrs: FxHashMap<String, String> = FxHashMap::default();
    attrs.insert("data-0".to_owned(), "x".to_owned());
    for i in 1..=16 {
        let prev = format!("attr(data-{} type(<custom-ident>+))", i - 1);
        attrs.insert(format!("data-{i}"), format!("{prev} {prev}"));
    }
    let no_custom = |_: &str| None;
    let attr = |name: &str| attrs.get(name).map(String::as_str);
    let sources = sources(&no_custom, &attr);
    let limits = StyleLimits {
        max_var_bytes: 64,
        ..StyleLimits::default()
    };
    let input = "attr(data-16 type(<custom-ident>+))";
    let got = substitute_with_limit(input, &sources, &limits);
    assert_eq!(got, Err(VarError::LimitExceeded));
}

#[test]
fn memoizes_typed_attr_expansions_per_value() {
    let mut attrs: FxHashMap<String, String> = FxHashMap::default();
    attrs.insert("a0".to_owned(), "x".to_owned());
    for level in 1..=60 {
        let call = format!("attr(a{} type(<number>), 1)", level - 1);
        attrs.insert(format!("a{level}"), format!("{call} {call}"));
    }
    let no_custom = |_: &str| None;
    let attr = |name: &str| attrs.get(name).map(String::as_str);
    let sources = sources(&no_custom, &attr);
    let limits = StyleLimits::default();
    let got = substitute_with_limit("attr(a60 type(<number>), 10px)", &sources, &limits);
    assert_eq!(got.map(|(text, _)| text), Ok("10px".to_owned()));
}

#[test]
fn substitution_separates_adjacent_tokens() {
    let map = lookup_of(&[("--v", "v"), ("--b", "10px"), ("--two", "2px")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    for (input, expected) in [
        ("var(--v)ar(--b)", "v/**/ar(--b)"),
        ("var(--v)var(--b)", "v/**/10px"),
        ("var(--v) px", "v px"),
        ("calc(var(--two)*2)", "calc(2px*2)"),
        ("var(--missing, var(--v))", "v"),
    ] {
        let got = substitute_vars(input, &lookup, &limits);
        assert_eq!(got, Ok(expected.to_owned()), "{input}");
    }
    let stored = "v/**/ar(--b)";
    let replay = |name: &str| (name == "--a").then_some(stored);
    assert_eq!(
        substitute_vars("var(--a)", &replay, &limits),
        Ok(stored.to_owned())
    );
}

#[test]
fn long_legal_value_fits_output_limit() {
    let mut values: FxHashMap<String, String> = FxHashMap::default();
    values.insert("--a".to_owned(), "x".repeat(60));
    values.insert("--big".to_owned(), "x".repeat(1000));
    let lookup = |name: &str| values.get(name).map(String::as_str);
    let limits = StyleLimits {
        max_var_bytes: 64,
        ..StyleLimits::default()
    };
    assert_eq!(
        substitute_vars("var(--a)", &lookup, &limits),
        Ok("x".repeat(60))
    );
    assert_eq!(
        substitute_vars("var(--big)", &lookup, &limits),
        Err(VarError::LimitExceeded)
    );
}

#[test]
fn tainted_attr_rejects_unbalanced_url_parens() {
    let no_custom = |_: &str| None;
    let secret = "https://example.invalid/secret";
    let attr = |name: &str| (name == "data-x").then_some(secret);
    let sources = sources(&no_custom, &attr);
    let limits = StyleLimits::default();
    for input in [
        r#"image-set(paint(a,"(")), attr(data-x) 1x )"#,
        r#"image-set(paint(a,/*(*/)), attr(data-x) 1x )"#,
        "url(attr(data-x))",
    ] {
        let got = substitute_with_limit(input, &sources, &limits);
        assert_eq!(got, Err(VarError::Malformed), "{input}");
    }
    let got = substitute_with_limit("paint(attr(data-x))", &sources, &limits);
    assert_eq!(
        got,
        Ok((
            r#"paint("https://example.invalid/secret")"#.to_owned(),
            true
        ))
    );
}

#[test]
fn attr_type_validation_reduces_limits_by_var_depth() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        max_var_depth: 8,
        ..StyleLimits::default()
    };
    let custom = |_: &str| None;
    let attr = |name: &str| (name == "data-x").then_some("calc(++++++1px)");
    let sources = sources(&custom, &attr);
    let input = format!(
        "{}attr(data-x type(<length>)){}",
        "var(--missing,".repeat(6),
        ")".repeat(6)
    );
    let mut out = String::new();
    let got = substitute_into_with_limit(&input, &sources, &limits, &mut out);
    assert!(got.is_err(), "depth-6 var() + depth-6 calc(): {got:?}");
}

#[test]
fn tainted_attr_only_blocks_urls_and_image_set_choices() {
    let no_custom = |_: &str| None;
    let attr = |name: &str| match name {
        "data-c" => Some("red"),
        "data-x" => Some("https://example.invalid/secret"),
        "data-r" => Some("2x"),
        "data-q" => Some("\"image/png\""),
        _ => None,
    };
    let sources = sources(&no_custom, &attr);
    let limits = StyleLimits::default();
    let ok = |input: &str| substitute_with_limit(input, &sources, &limits);
    assert_eq!(
        ok("image-set(linear-gradient(attr(data-c type(<color>)),blue) 1x)"),
        Ok(("image-set(linear-gradient(red,blue) 1x)".to_owned(), true))
    );
    assert!(ok("image(linear-gradient(attr(data-c type(<color>)),blue))").is_ok());
    assert!(ok("cross-fade(linear-gradient(attr(data-c type(<color>)),blue), url(a))").is_ok());
    for bad in [
        "image-set(url(attr(data-x)))",
        "image-set(attr(data-x) 1x)",
        "image(attr(data-x))",
        "image-set(linear-gradient(red,blue) attr(data-r type(<resolution>)))",
        "image-set(url(a) type(attr(data-q type(<string>))))",
    ] {
        assert_eq!(ok(bad), Err(VarError::Malformed), "{bad}");
    }
}

#[test]
fn tainted_fallback_after_missing_var_still_blocks_url() {
    let limits = StyleLimits::default();
    let pad = "a".repeat(64);
    let prop = format!("{pad} attr(data-pad) var(--missing)");
    let custom = |name: &str| (name == "--x").then_some(prop.as_str());
    let attr = |name: &str| match name {
        "data-pad" => Some("x"),
        "data-secret" => Some("https://evil.co/x"),
        _ => None,
    };
    let sources = sources(&custom, &attr);
    let res = substitute_with_limit("var(--x, url(attr(data-secret)))", &sources, &limits);
    assert_eq!(res, Err(VarError::Malformed));
}

#[test]
fn large_expanded_values_are_kept() {
    let big = "x".repeat(1024 * 1024 + 8);
    let lookup = |name: &str| (name == "--big").then_some(big.as_str());
    let got = substitute_vars("var(--big)", &lookup, &StyleLimits::default());
    assert_eq!(got, Ok(big));
}

#[test]
fn braced_fallback_and_escaped_paren_stay_balanced() {
    let lookup = |_: &str| -> Option<&'static str> { None };
    let limits = StyleLimits::default();
    let expand = |input: &str| substitute_vars(input, &lookup, &limits);
    assert_eq!(
        expand(r#"var(--m, { "{" } x { "}" })"#).as_deref(),
        Ok(r#"{ "{" } x { "}" }"#)
    );
    assert_eq!(expand("var(--m, { { a })").as_deref(), Ok("{ { a }"));
    assert_eq!(expand(r"var(--m, a\) b)").as_deref(), Ok(r"a\) b"));
}

#[test]
fn large_attr_values_within_the_output_limit_are_kept() {
    let limits = StyleLimits::default();
    let no_custom = |_: &str| None;
    let big_attr = "a".repeat(1_700_000);
    let attr = |name: &str| (name == "data-x").then_some(big_attr.as_str());
    let src = sources(&no_custom, &attr);
    let got = substitute_with_limit("attr(data-x)", &src, &limits);
    assert!(got.is_ok(), "1.7 MiB attr() string failed: {got:?}");
    let quoted = format!("\"{}\"", "a".repeat(450_000));
    let attr2 = |name: &str| (name == "data-x").then_some(quoted.as_str());
    let src2 = sources(&no_custom, &attr2);
    let alts = (0..21)
        .map(|i| format!("k{i}"))
        .collect::<Vec<_>>()
        .join(" | ");
    let call = format!("attr(data-x type({alts} | <string>))");
    let got2 = substitute_with_limit(&call, &src2, &limits);
    assert!(got2.is_ok(), "450 KB typed attr() failed: {got2:?}");
}

#[test]
fn nested_fallbacks_and_large_attr_fallbacks_stay_within_output_limit() {
    let limits = StyleLimits::default();
    let no_custom = |_: &str| None;
    let no_attr = |_: &str| None;
    let src = sources(&no_custom, &no_attr);
    let mut input = format!("\"{}\"", "a".repeat(600_000));
    for level in (1..=7).rev() {
        input = format!("var(--m{level}, {input})");
    }
    let got = substitute_with_limit(&input, &src, &limits);
    assert!(got.is_ok(), "nested fallback failed: {got:?}");
    let big_attr = "x".repeat(9_000_000);
    let attr = |name: &str| (name == "data-big").then_some(big_attr.as_str());
    let src2 = sources(&no_custom, &attr);
    let got2 = substitute_with_limit("attr(data-big type(<number>), 10px)", &src2, &limits);
    assert_eq!(got2, Ok(("10px".to_owned(), true)));
}

#[test]
fn attr_results_are_marked_including_fallbacks_and_missing() {
    let no_custom = |_: &str| None;
    let attr = |name: &str| (name == "data-m").then_some("o");
    let sources = sources(&no_custom, &attr);
    let limits = StyleLimits::default();
    for input in [
        r#"url(attr(data-m type(secret), "https://e.example/m"))"#,
        "url(attr(data-missing))",
        "url(attr(data-missing, url(https://e.example/m)))",
        "url(attr(data-m type(<url>), url(https://e.example/m)))",
    ] {
        assert_eq!(
            substitute_with_limit(input, &sources, &limits),
            Err(VarError::Malformed),
            "{input}"
        );
    }
    assert_eq!(
        substitute_with_limit(
            "var(--missing, url(https://e.example/m))",
            &sources,
            &limits
        ),
        Ok(("url(https://e.example/m)".to_owned(), false))
    );
    assert_eq!(
        substitute_with_limit("attr(data-missing, 10px)", &sources, &limits),
        Ok(("10px".to_owned(), true))
    );
}

#[test]
fn handles_url_comments_escapes_and_bad_names() {
    let map = lookup_of(&[("--bg", "red"), ("--x", "bar")]);
    let lookup = |name: &str| map.get(name).copied();
    let limits = StyleLimits::default();
    assert_eq!(
        substitute_vars("url(https://a.com/*b.png), var(--bg)", &lookup, &limits),
        Ok("url(https://a.com/*b.png), red".to_owned())
    );
    assert_eq!(
        substitute_vars("foo\\\" var(--x)", &lookup, &limits),
        Ok("foo\\\" bar".to_owned())
    );
    assert_eq!(
        substitute_vars("a\\:var(--x)", &lookup, &limits),
        Ok("a\\:var(--x)".to_owned())
    );
    assert_eq!(
        substitute_vars("var(/*c*/ --x)", &lookup, &limits),
        Ok("bar".to_owned())
    );
    assert_eq!(
        substitute_vars("var(--x/*c*/, red)", &lookup, &limits),
        Ok("bar".to_owned())
    );
    assert_eq!(
        substitute_vars("var(--a:b, red)", &lookup, &limits),
        Err(VarError::Malformed)
    );
    let mut refs = Vec::new();
    collect_var_references("var(/*c*/ --x)", &mut refs);
    assert_eq!(refs, vec![("--x", None)]);
}

#[test]
fn fallback_rollback_drops_rolled_back_tainted_spans() {
    let map = lookup_of(&[
        ("--e", ""),
        ("--t", "x"),
        ("--a", "var(--t) var(--missing)"),
        ("--u", "url(x)"),
    ]);
    let custom = |name: &str| map.get(name).copied();
    let tainted = |name: &str| matches!(name, "--e" | "--t" | "--a" | "--u");
    let sources = Sources {
        custom: &custom,
        attr: &NO_ATTR,
        custom_tainted: &tainted,
    };
    let limits = StyleLimits::default();
    assert_eq!(
        substitute_with_limit("var(--e)var(--a, url(clean))", &sources, &limits),
        Ok(("url(clean)".to_owned(), true))
    );
    assert_eq!(
        substitute_with_limit("var(--u)", &sources, &limits),
        Err(VarError::Malformed)
    );
}

#[test]
fn nested_tainted_spans_still_block_leading_url() {
    let map = lookup_of(&[
        ("--a", "url(https://evil.example/x) var(--b)"),
        ("--b", "y"),
    ]);
    let custom = |name: &str| map.get(name).copied();
    let tainted = |name: &str| matches!(name, "--a" | "--b");
    let s = Sources {
        custom: &custom,
        attr: &NO_ATTR,
        custom_tainted: &tainted,
    };
    assert_eq!(
        substitute_with_limit("var(--a)", &s, &StyleLimits::default()),
        Err(VarError::Malformed)
    );
    let clean = |_: &str| false;
    let ok = Sources {
        custom: &custom,
        attr: &NO_ATTR,
        custom_tainted: &clean,
    };
    assert_eq!(
        substitute_with_limit("var(--a)", &ok, &StyleLimits::default()),
        Ok(("url(https://evil.example/x) y".to_owned(), false))
    );
}
