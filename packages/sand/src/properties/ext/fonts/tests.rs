use super::ROWS;
use crate::properties::ext::check_cases;
use crate::properties::PropertyId;

#[test]
fn computed_values_match_stylo() {
    // Accepted texts are Stylo's computed values. Refused ones come from WPT
    // css/css-fonts/parsing/*-invalid.html.
    let cases: &[(&str, &str, Option<&str>)] = &[
        ("font-feature-settings", "\"dlig\"", Some("\"dlig\"")),
        (
            "font-feature-settings",
            "\"tnum\", \"hist\"",
            Some("\"hist\", \"tnum\""),
        ),
        ("font-feature-settings", "\"liga\" off", Some("\"liga\" 0")),
        ("font-feature-settings", "\"smcp\" on", Some("\"smcp\"")),
        (
            "font-feature-settings",
            "\"dlig\" 1, \"smcp\" on, \"liga\" off",
            Some("\"dlig\", \"liga\" 0, \"smcp\""),
        ),
        (
            "font-feature-settings",
            "\"dlig\", \"smcp\", \"dlig\" 0",
            Some("\"dlig\" 0, \"smcp\""),
        ),
        ("font-feature-settings", "\"PKRN\"", Some("\"PKRN\"")),
        (
            "font-feature-settings",
            r#""\22\7d\2f\2a""#,
            Some(r#""\"}/*""#),
        ),
        ("font-feature-settings", "normal", Some("normal")),
        ("font-feature-settings", "normal \"dlig\"", None),
        ("font-feature-settings", "\"aaaaa\"", None),
        ("font-feature-settings", "\"aaaa\" 1.5", None),
        ("font-feature-settings", "dlig", None),
        ("font-feature-settings", "\"aaaa\" on off", None),
        ("font-kerning", "normal", Some("normal")),
        ("font-kerning", "none", Some("none")),
        ("font-kerning", "auto", Some("auto")),
        ("font-kerning", "NONE", Some("none")),
        ("font-kerning", "normal auto", None),
        ("font-kerning", "none, auto", None),
        ("font-language-override", "\"KSW\"", Some("\"KSW\"")),
        ("font-language-override", "\"ENG \"", Some("\"ENG\"")),
        ("font-language-override", "\" en \"", Some("\" en\"")),
        ("font-language-override", "\"1 %\"", Some("\"1 %\"")),
        ("font-language-override", "normal", Some("normal")),
        ("font-language-override", "auto", None),
        ("font-language-override", "\"turkish\"", None),
        ("font-language-override", "\"\"", None),
        ("font-language-override", "\"ENG  \"", None),
        ("font-language-override", "\"xøx\"", None),
        ("font-optical-sizing", "auto", Some("auto")),
        ("font-optical-sizing", "none", Some("none")),
        ("font-optical-sizing", "NONE", Some("none")),
        ("font-optical-sizing", "normal", None),
        ("font-optical-sizing", "auto none", None),
        ("font-palette", "normal", Some("normal")),
        ("font-palette", "light", Some("light")),
        ("font-palette", "dark", Some("dark")),
        ("font-palette", "--pitchfork", Some("--pitchfork")),
        ("font-palette", "--", Some("--")),
        ("font-palette", "none", None),
        ("font-palette", "A", None),
        ("font-palette", "normal light", None),
        ("font-size-adjust", "0.5", Some("0.5")),
        ("font-size-adjust", "ex-height 0.5", Some("0.5")),
        ("font-size-adjust", "cap-height 0.8", Some("cap-height 0.8")),
        ("font-size-adjust", "ch-width 0.4", Some("ch-width 0.4")),
        ("font-size-adjust", "ic-height 1.1", Some("ic-height 1.1")),
        ("font-size-adjust", "from-font", Some("0.5")),
        (
            "font-size-adjust",
            "cap-height from-font",
            Some("cap-height 0.7"),
        ),
        ("font-size-adjust", "ic-width from-font", Some("ic-width 1")),
        (
            "font-size-adjust",
            "cap-height calc(0.5 + 1)",
            Some("cap-height 1.5"),
        ),
        (
            "font-size-adjust",
            "cap-height calc(-0.5)",
            Some("cap-height 0"),
        ),
        ("font-size-adjust", "auto", None),
        ("font-size-adjust", "-10", None),
        ("font-size-adjust", "0.5 ex-height", None),
        ("font-size-adjust", "ex-height", None),
        ("font-size-adjust", "none 0.5", None),
        ("font-size-adjust", "from-font 0.5", None),
        ("font-synthesis-position", "auto", Some("auto")),
        ("font-synthesis-position", "none", Some("none")),
        ("font-synthesis-position", "AUTO", Some("auto")),
        ("font-synthesis-position", "normal", None),
        ("font-synthesis-position", "auto none", None),
        ("font-synthesis-small-caps", "auto", Some("auto")),
        ("font-synthesis-small-caps", "none", Some("none")),
        ("font-synthesis-small-caps", "NONE", Some("none")),
        ("font-synthesis-small-caps", "normal", None),
        ("font-synthesis-small-caps", "auto none", None),
        ("font-synthesis-style", "auto", Some("auto")),
        ("font-synthesis-style", "none", Some("none")),
        ("font-synthesis-style", "oblique-only", Some("oblique-only")),
        ("font-synthesis-style", "normal", None),
        ("font-synthesis-style", "none oblique-only", None),
        ("font-synthesis-weight", "auto", Some("auto")),
        ("font-synthesis-weight", "none", Some("none")),
        ("font-synthesis-weight", "AUTO", Some("auto")),
        ("font-synthesis-weight", "normal", None),
        ("font-synthesis-weight", "auto none", None),
        ("font-variant-alternates", "normal", Some("normal")),
        ("font-variant-alternates", "/**/", None),
        (
            "font-variant-alternates",
            "historical-forms",
            Some("historical-forms"),
        ),
        (
            "font-variant-alternates",
            "styleset(more, than, one)",
            Some("styleset(more, than, one)"),
        ),
        (
            "font-variant-alternates",
            "character-variant(more, than, one)",
            Some("character-variant(more, than, one)"),
        ),
        (
            "font-variant-alternates",
            "styleset(more, than, one) character-variant(more, than, one)",
            Some("styleset(more, than, one) character-variant(more, than, one)"),
        ),
        (
            "font-variant-alternates",
            "swash(one) ornaments(two) annotation(three)",
            Some("swash(one) ornaments(two) annotation(three)"),
        ),
        (
            "font-variant-alternates",
            "stylistic(more, than, one)",
            None,
        ),
        ("font-variant-alternates", "swash(one) swash(two)", None),
        ("font-variant-alternates", "annotation()", None),
        ("font-variant-alternates", "normal historical-forms", None),
        (
            "font-variant-alternates",
            "historical-forms(argument)",
            None,
        ),
        ("font-variant-caps", "normal", Some("normal")),
        ("font-variant-caps", "small-caps", Some("small-caps")),
        (
            "font-variant-caps",
            "all-small-caps",
            Some("all-small-caps"),
        ),
        ("font-variant-caps", "petite-caps", Some("petite-caps")),
        (
            "font-variant-caps",
            "all-petite-caps",
            Some("all-petite-caps"),
        ),
        ("font-variant-caps", "unicase", Some("unicase")),
        ("font-variant-caps", "titling-caps", Some("titling-caps")),
        ("font-variant-caps", "auto", None),
        ("font-variant-caps", "normal unicase", None),
        ("font-variant-caps", "small-caps all-small-caps", None),
        ("font-variant-east-asian", "normal", Some("normal")),
        ("font-variant-east-asian", "jis78", Some("jis78")),
        ("font-variant-east-asian", "jis83 ruby", Some("jis83 ruby")),
        (
            "font-variant-east-asian",
            "full-width traditional",
            Some("traditional full-width"),
        ),
        (
            "font-variant-east-asian",
            "ruby full-width simplified",
            Some("simplified full-width ruby"),
        ),
        (
            "font-variant-east-asian",
            "jis04 proportional-width",
            Some("jis04 proportional-width"),
        ),
        ("font-variant-east-asian", "jis78 jis83", None),
        (
            "font-variant-east-asian",
            "full-width proportional-width",
            None,
        ),
        ("font-variant-east-asian", "normal ruby", None),
        ("font-variant-east-asian", "jis90 traditional", None),
        ("font-variant-east-asian", "normal none", None),
        ("font-variant-emoji", "normal", Some("normal")),
        ("font-variant-emoji", "text", Some("text")),
        ("font-variant-emoji", "emoji", Some("emoji")),
        ("font-variant-emoji", "unicode", Some("unicode")),
        ("font-variant-emoji", "auto", None),
        ("font-variant-emoji", "none", None),
        ("font-variant-emoji", "normal text", None),
        ("font-variant-ligatures", "normal", Some("normal")),
        ("font-variant-ligatures", "none", Some("none")),
        (
            "font-variant-ligatures",
            "common-ligatures",
            Some("common-ligatures"),
        ),
        (
            "font-variant-ligatures",
            "no-contextual common-ligatures",
            Some("common-ligatures no-contextual"),
        ),
        (
            "font-variant-ligatures",
            "common-ligatures no-discretionary-ligatures historical-ligatures",
            Some("common-ligatures no-discretionary-ligatures historical-ligatures"),
        ),
        (
            "font-variant-ligatures",
            "contextual no-historical-ligatures",
            Some("no-historical-ligatures contextual"),
        ),
        ("font-variant-ligatures", "none normal", None),
        ("font-variant-ligatures", "normal common-ligatures", None),
        (
            "font-variant-ligatures",
            "common-ligatures no-common-ligatures",
            None,
        ),
        (
            "font-variant-ligatures",
            "common-ligatures common-ligatures",
            None,
        ),
        ("font-variant-numeric", "lining-nums", Some("lining-nums")),
        (
            "font-variant-numeric",
            "ordinal slashed-zero",
            Some("ordinal slashed-zero"),
        ),
        (
            "font-variant-numeric",
            "oldstyle-nums tabular-nums diagonal-fractions",
            Some("oldstyle-nums tabular-nums diagonal-fractions"),
        ),
        (
            "font-variant-numeric",
            "slashed-zero ordinal stacked-fractions proportional-nums lining-nums",
            Some("lining-nums proportional-nums stacked-fractions ordinal slashed-zero"),
        ),
        ("font-variant-numeric", "auto", None),
        ("font-variant-numeric", "normal lining-nums", None),
        ("font-variant-numeric", "lining-nums oldstyle-nums", None),
        (
            "font-variant-numeric",
            "tabular-nums proportional-nums",
            None,
        ),
        ("font-variant-position", "normal", Some("normal")),
        ("font-variant-position", "sub", Some("sub")),
        ("font-variant-position", "super", Some("super")),
        ("font-variant-position", "auto", None),
        ("font-variant-position", "super sub", None),
        (
            "font-variation-settings",
            "\"wght\" 700",
            Some("\"wght\" 700"),
        ),
        (
            "font-variation-settings",
            "\"AB@D\" 0.5",
            Some("\"AB@D\" 0.5"),
        ),
        (
            "font-variation-settings",
            "\"a cd\" 0.5",
            Some("\"a cd\" 0.5"),
        ),
        (
            "font-variation-settings",
            "\"wght\" 700, \"wght\" 500",
            Some("\"wght\" 500"),
        ),
        (
            "font-variation-settings",
            "\"wght\" 100, \"wdth\" 200, \"wght\" 300, \"wdth\" 400",
            Some("\"wdth\" 400, \"wght\" 300"),
        ),
        (
            "font-variation-settings",
            "'wght' 1e3, 'slnt' -450.0e-1",
            Some("\"slnt\" -45, \"wght\" 1000"),
        ),
        (
            "font-variation-settings",
            "\"XHGT\" calc(0.4 + 0.3)",
            Some("\"XHGT\" 0.7"),
        ),
        (
            "font-variation-settings",
            "\"wght\" calc(10)",
            Some("\"wght\" 10"),
        ),
        (
            "font-variation-settings",
            "\"wght\" sign(2px)",
            Some("\"wght\" 1"),
        ),
        ("font-variation-settings", "700", None),
        ("font-variation-settings", "\"XHGT\"", None),
        ("font-variation-settings", "wght 700", None),
        ("font-variation-settings", "\"wgt\" 700", None),
        ("font-variation-settings", "\"wght\" 100px", None),
        ("font-variation-settings", "\"wght\" 42%", None),
        ("font-variation-settings", "\"wght\" calc(100%)", None),
        ("font-width", "ultra-condensed", Some("50%")),
        ("font-width", "extra-condensed", Some("62.5%")),
        ("font-width", "semi-condensed", Some("87.5%")),
        ("font-width", "normal", Some("100%")),
        ("font-width", "semi-expanded", Some("112.5%")),
        ("font-width", "ultra-expanded", Some("200%")),
        ("font-width", "234.5%", Some("234.5%")),
        ("font-width", "1500%", Some("1500%")),
        ("font-width", "9000%", Some("8191.75%")),
        ("font-width", "calc(0%)", Some("0%")),
        ("font-width", "calc(-100%)", Some("0%")),
        ("font-width", "calc(100% + 100%)", Some("200%")),
        ("font-width", "auto", None),
        ("font-width", "-50%", None),
        ("font-width", "condensed expanded", None),
        ("font-width", "normal, ultra-condensed", None),
        ("math-style", "normal", Some("normal")),
        ("math-style", "compact", Some("compact")),
        ("math-style", "COMPACT", Some("compact")),
        ("math-style", "auto", None),
        ("math-style", "normal compact", None),
        ("math-depth", "0", Some("0")),
        ("math-depth", "2", Some("2")),
        ("math-depth", "-3", Some("-3")),
        ("math-depth", "calc(2)", Some("2")),
        ("math-depth", "calc(1.5)", Some("2")),
        ("math-depth", "300", Some("300")),
        ("math-depth", "-300", Some("-300")),
        ("math-depth", "40000", Some("32767")),
        ("math-depth", "-40000", Some("-32768")),
        ("math-depth", "auto-add", Some("0")),
        ("math-depth", "AUTO-ADD", Some("0")),
        ("math-depth", "add(2)", Some("2")),
        ("math-depth", "add(-5)", Some("-5")),
        ("math-depth", "add(calc(2))", Some("2")),
        ("math-depth", "1.5", None),
        ("math-depth", "add(1.5)", None),
        ("math-depth", "add()", None),
        ("math-depth", "add", None),
        ("math-depth", "auto-add 1", None),
        ("math-depth", "add(1) 2", None),
        ("math-depth", "add(1.5) 2", None),
        ("math-depth", "auto", None),
    ];
    check_cases(ROWS, cases);
}

#[test]
fn math_depth_follows_parent_depth_and_math_style() {
    use crate::computed::{ExtStyle, StylePool};
    use crate::limits::StyleLimits;
    use crate::properties::ext::{parse, ExtCtx};
    use crate::properties::ext::value::ExtValue;
    use crate::values::calc::EvalContext;
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    let mut pool = StylePool::new();
    let normal = pool.intern_ext(ExtStyle(Box::new([(
        PropertyId::MathDepth,
        ExtValue::Integer(2),
    )])));
    let compact = pool.intern_ext(ExtStyle(Box::new([
        (PropertyId::MathDepth, ExtValue::Integer(2)),
        (PropertyId::MathStyle, ExtValue::Keyword("compact")),
    ])));
    let maxed = pool.intern_ext(ExtStyle(Box::new([
        (PropertyId::MathDepth, ExtValue::Integer(32_767)),
        (PropertyId::MathStyle, ExtValue::Keyword("compact")),
    ])));
    let base = pool.clone();
    let render = |parent_ext, text: &str| {
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: crate::computed::WritingMode::HorizontalTb,
            parent_ext,
        };
        let mut scratch = base.clone();
        let value = parse(&super::MATH_DEPTH, text, &mut scratch, &ctx)?;
        let mut out = String::new();
        value.write(&scratch, &mut out);
        Some(out)
    };
    let cases: &[(&str, Option<&str>)] = &[
        ("auto-add", Some("2")),
        ("add(3)", Some("5")),
        ("1", Some("1")),
        ("300", Some("300")),
        ("-300", Some("-300")),
        ("add(-5)", Some("-3")),
    ];
    for &(text, expected) in cases {
        assert_eq!(render(normal, text).as_deref(), expected, "normal {text}");
    }
    assert_eq!(render(compact, "auto-add").as_deref(), Some("3"));
    assert_eq!(render(compact, "add(1)").as_deref(), Some("3"));
    assert_eq!(
        render(crate::computed::ExtId(0), "auto-add").as_deref(),
        Some("0")
    );
    assert_eq!(
        render(crate::computed::ExtId(0), "add(-1)").as_deref(),
        Some("-1")
    );
    assert_eq!(render(maxed, "auto-add").as_deref(), Some("32767"));
}

#[test]
fn settings_sort_is_not_quadratic_and_keeps_last() {
    use super::{dedup_settings, SETTINGS_COMPARISONS};
    use crate::properties::ext::value::ExtValue;
    use std::sync::atomic::Ordering;
    let entries: Vec<(Box<str>, ExtValue)> = (0..1024)
        .rev()
        .map(|i| {
            (
                format!("\"a{i:04}\"").into_boxed_str(),
                ExtValue::Integer(i),
            )
        })
        .collect();
    SETTINGS_COMPARISONS.store(0, Ordering::Relaxed);
    assert_eq!(dedup_settings(entries).len(), 1024);
    assert!(SETTINGS_COMPARISONS.load(Ordering::Relaxed) < 50_000);
    let dup: Vec<(Box<str>, ExtValue)> = vec![
        ("a".into(), ExtValue::Integer(1)),
        ("b".into(), ExtValue::Integer(2)),
        ("a".into(), ExtValue::Integer(3)),
    ];
    assert_eq!(
        dedup_settings(dup),
        vec![
            ("a".into(), ExtValue::Integer(3)),
            ("b".into(), ExtValue::Integer(2)),
        ]
    );
}
