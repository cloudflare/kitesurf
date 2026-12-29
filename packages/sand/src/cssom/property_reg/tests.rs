use super::*;

fn parse_registry(src: &str, limits: &StyleLimits) -> PropertyRegistry {
    PropertyRegistry::parse_at_property_rules(src, limits)
}

fn registered_syntax(syntax: &str, initial: &str, limits: &StyleLimits) -> Option<PropertySyntax> {
    let src = format!(
        "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {initial} }}"
    );
    parse_registry(&src, limits)
        .get("--x")
        .map(|reg| reg.syntax.clone())
}

#[test]
fn parses_and_validates_property_registrations() {
    let limits = StyleLimits::default();
    let src = "@property --gap { syntax: \"<length>\"; inherits: true; initial-value: 0px; } \
                   @property --op { syntax: \"*\"; inherits: false; }";
    let registry = parse_registry(src, &limits);
    let gap = registry.get("--gap").unwrap();
    assert_eq!(gap.syntax, PropertySyntax::Simple(SyntaxType::Length));
    assert!(gap.inherits);
    assert_eq!(gap.initial_value.as_deref(), Some("0px"));
    let op = registry.get("--op").unwrap();
    assert_eq!(op.syntax, PropertySyntax::Universal);
    assert!(!op.inherits);
    let ok = |kind, value| {
        PropertyRegistry::validate_value(&PropertySyntax::Simple(kind), value, &limits)
    };
    assert!(ok(SyntaxType::Length, "12px"));
    assert!(!ok(SyntaxType::Length, "50%"));
    assert!(ok(SyntaxType::Color, "#fff"));
    assert!(ok(SyntaxType::Angle, "45deg"));
    assert!(ok(SyntaxType::CustomIdent, "ease-in"));
    assert!(!ok(SyntaxType::Integer, "1.5"));
    assert!(ok(SyntaxType::Integer, "-109"));
    assert!(ok(SyntaxType::Integer, "+5"));
    assert!(ok(SyntaxType::Integer, "9999999999"));
    assert!(!ok(SyntaxType::Integer, "+"));
    assert!(ok(SyntaxType::Number, "-2.5"));
    assert!(ok(SyntaxType::Percentage, "25%"));
    assert!(ok(SyntaxType::Number, "calc(1/2)"));
    assert!(ok(SyntaxType::Integer, "calc(2 + 1)"));
    assert!(ok(SyntaxType::Percentage, "calc(25% + 25%)"));
    assert!(ok(SyntaxType::Angle, "calc(45deg * 2)"));
    assert!(!ok(SyntaxType::Number, "calc(1px)"));
    assert!(!ok(SyntaxType::Integer, "calc(1/2)"));
    assert!(!ok(SyntaxType::Percentage, "calc(1/2)"));
    assert!(!ok(SyntaxType::Angle, "calc(2)"));
    assert!(ok(SyntaxType::LengthPercentage, "calc(10px + 5%)"));
    let mut custom = PropertyRegistry::default();
    custom.register(PropertyRegistration {
        name: "--x".into(),
        syntax: PropertySyntax::Universal,
        inherits: false,
        initial_value: None,
    });
    assert!(custom.get("--x").is_some());
    let sheet = parse_stylesheet(src, &limits);
    let mut from_sheet = PropertyRegistry::default();
    assert!(from_sheet.is_empty());
    from_sheet.register_from_stylesheet(src, &sheet, &limits);
    assert_eq!(from_sheet.iter().count(), 2);
    assert!(from_sheet.get("--gap").is_some());
}

#[test]
fn parses_syntax_lists_choices_and_rejects_invalid_strings() {
    let limits = StyleLimits::default();
    let valid = [
        ("*", "a"),
        ("<length>+", "2px 8px"),
        ("<length>#", "2px, 8px"),
        ("<length> | auto", "auto"),
        ("auto | <length>", "2px"),
        ("small | medium", "small"),
        ("<length>+ | <percentage>", "2px 8px"),
        ("<color>#", "red, blue"),
        ("<string>", "'x'"),
        ("<image>", "linear-gradient(red, blue)"),
        ("<url>", "url(a)"),
        ("<time>", "2s"),
        ("<resolution>", "10dpi"),
        ("<transform-function>", "translateX(2px)"),
        ("<transform-list>", "scale(2) rotate(90deg)"),
        ("<transform-list>", "none"),
        ("<custom-ident>", "ease-in"),
        ("<integer>", "-109"),
        ("<angle>", "10deg"),
        ("<number>", "2.5"),
    ];
    for (syntax, initial) in valid {
        assert!(
            registered_syntax(syntax, initial, &limits).is_some(),
            "{syntax}"
        );
    }
    let invalid = [
        "",
        "|",
        "<length>++",
        "<foo>",
        "<transform-list>+",
        "initial",
        "<length> |",
    ];
    for syntax in invalid {
        assert!(
            registered_syntax(syntax, "1px", &limits).is_none(),
            "{syntax:?}"
        );
    }
    assert!(registered_syntax("<length>", "1px", &limits).is_some());
}

#[test]
fn validates_component_values_and_multipliers() {
    let limits = StyleLimits::default();
    let parse = |syntax: &str| {
        let initial = match syntax {
            "small | medium" => "small",
            "<string>" => "'x'",
            "<image>" | "<url>" => "url(a)",
            "<time>" => "2s",
            "<resolution>" => "10dpi",
            "<transform-function>" => "translateX(2px)",
            "<transform-list>" => "scale(2)",
            "<integer>" => "-109",
            "<angle>" => "10deg",
            "<custom-ident>" => "ease-in",
            _ => "1px",
        };
        registered_syntax(syntax, initial, &limits)
    };
    let cases: [(&str, &str, bool); 29] = [
        ("<length>+", "2px 8px", true),
        ("<length>+", "2px, 8px", false),
        ("<length>#", "2px, 8px", true),
        ("<length>#", "2px 8px", false),
        ("<length> | auto", "auto", true),
        ("auto | <length>", "2px", true),
        ("small | medium", "medium", true),
        ("small | medium", "large", false),
        ("<length>+ | <percentage>", "2px 8px", true),
        ("<percentage> | <length>+", "10%", true),
        ("<string>", "'x'", true),
        ("<string>", "1px", false),
        ("<image>", "url(a)", true),
        ("<image>", "none", false),
        ("<url>", "url(a)", true),
        ("<url>", "banana.png", false),
        ("<time>", "2s", true),
        ("<time>", "2px", false),
        ("<resolution>", "10dpi", true),
        ("<resolution>", "-5dppx", false),
        ("<transform-function>", "translateX(2px)", true),
        ("<transform-function>", "scale()", false),
        ("<transform-function>", "none", false),
        ("<transform-list>", "scale(2) rotate(90deg)", true),
        ("<transform-list>", "none", true),
        ("<transform-list>", "b", false),
        ("<integer>", "-109", true),
        ("<angle>", "10deg", true),
        ("<custom-ident>", "ease-in", true),
    ];
    for (syntax, value, expected) in cases {
        let parsed = parse(syntax).expect(syntax);
        assert_eq!(
            PropertyRegistry::validate_value(&parsed, value, &limits),
            expected,
            "{syntax} {value}"
        );
    }
}

#[test]
fn registers_many_properties_with_last_wins_and_trimmed_lookup() {
    let mut registry = PropertyRegistry::default();
    for i in 0..2_000 {
        registry.register(PropertyRegistration {
            name: format!("--p{i}"),
            syntax: PropertySyntax::Simple(SyntaxType::Number),
            inherits: false,
            initial_value: None,
        });
    }
    assert_eq!(registry.iter().count(), 2_000);
    registry.register(PropertyRegistration {
        name: "--p0".into(),
        syntax: PropertySyntax::Simple(SyntaxType::Color),
        inherits: true,
        initial_value: Some("#fff".into()),
    });
    assert_eq!(registry.iter().count(), 2_000);
    assert_eq!(registry.iter().next().unwrap().name, "--p0");
    let first = registry.get("  --p0  ").unwrap();
    assert_eq!(first.syntax, PropertySyntax::Simple(SyntaxType::Color));
    assert!(first.inherits);
    assert_eq!(first.initial_value.as_deref(), Some("#fff"));
    assert!(registry.get("--p1999").is_some());
    assert!(registry.get("--missing").is_none());
}

#[test]
fn batch_registration_matches_incremental_last_wins() {
    let limits = StyleLimits::default();
    let src = "@property --a { syntax: \"<color>\"; inherits: false; initial-value: red } \
                   @property --b { syntax: \"<number>\"; inherits: false; initial-value: 1 } \
                   @property --a { syntax: \"<length>\"; inherits: true; initial-value: 2px }";
    let sheet = parse_stylesheet(src, &limits);
    let mut batch = PropertyRegistry::default();
    batch.register_from_stylesheet(src, &sheet, &limits);
    let mut incremental = PropertyRegistry::default();
    for rule in &sheet.rules {
        let Rule::At(at) = rule else {
            continue;
        };
        if let Some(reg) = parse_one_property(src, &sheet, at, &limits) {
            incremental.register(reg);
        }
    }
    let batch_iter: Vec<_> = batch.iter().collect();
    let incremental_iter: Vec<_> = incremental.iter().collect();
    assert_eq!(batch_iter, incremental_iter);
    let a = batch.get("--a").expect("--a registered");
    assert_eq!(a.syntax, PropertySyntax::Simple(SyntaxType::Length));
    assert!(a.inherits);
}

#[test]
fn wpt_syntax_parsing_cases() {
    let limits = StyleLimits::default();
    let valid = [
        ("--foo | <color>", "--foo"),
        ("--foo+", "--foo --foo"),
        ("<integer>+ | <percentage>+ | <length>+", "1px 1px"),
        ("<transform-function>|<integer>", "5"),
    ];
    for (syntax, initial) in valid {
        assert!(
            registered_syntax(syntax, initial, &limits).is_some(),
            "{syntax} {initial}"
        );
    }
    let invalid = [
        ("<angle>", "0"),
        ("<integer>", "1.0"),
        ("<integer>", "1e0"),
        ("<percentage>", "0"),
        ("<string>", "foo"),
        ("<length>#", ""),
        ("Foo | bar", "foo"),
        ("<length> | *", "10px"),
        ("banana,nya", "banana"),
        ("default", "default"),
    ];
    for (syntax, initial) in invalid {
        assert!(
            registered_syntax(syntax, initial, &limits).is_none(),
            "{syntax} {initial}"
        );
    }
}

#[test]
fn wpt_at_property_rules_drop_invalid_registrations() {
    let limits = StyleLimits::default();
    let dropped = [
        "@property --x { syntax: <color>; inherits: false; initial-value: red }",
        "@property --x { syntax: foo | bar; inherits: false; initial-value: foo }",
        "@property --x { syntax: \"<length>\"; inherits: \"true\"; initial-value: 10px }",
        "@property foo { syntax: \"<length>\"; inherits: false; initial-value: 10px }",
        "@property -foo { syntax: \"<length>\"; inherits: false; initial-value: 10px }",
    ];
    for src in dropped {
        let registry = parse_registry(src, &limits);
        assert!(registry.get("--x").is_none(), "{src}");
        assert!(registry.get("--foo").is_none(), "{src}");
    }
    let last_valid = parse_registry(
        "@property --x { syntax: \"<length>\"; inherits: false; initial-value: 10px; \
             initial-value: red }",
        &limits,
    );
    assert_eq!(
        last_valid
            .get("--x")
            .and_then(|reg| reg.initial_value.as_deref()),
        Some("10px")
    );
    let universal_invalid = parse_registry(
        "@property --x { syntax: \"*\"; inherits: true; initial-value: var(--y) }",
        &limits,
    );
    assert_eq!(
        universal_invalid
            .get("--x")
            .map(|reg| reg.initial_value.as_deref()),
        Some(None)
    );
    let universal = parse_registry("@property --u { syntax: \"*\"; inherits: false }", &limits);
    let reg = universal.get("--u").expect("universal registration");
    assert_eq!(reg.initial_value, None);
    let empty = parse_registry(
        "@property --e { syntax: \"*\"; inherits: false; initial-value: ; }",
        &limits,
    );
    let reg = empty.get("--e").expect("empty universal initial value");
    assert_eq!(reg.initial_value.as_deref(), Some(""));
    let dropped_empty = parse_registry(
        "@property --t { syntax: \"<length>\"; inherits: false; initial-value: ; }",
        &limits,
    );
    assert!(dropped_empty.get("--t").is_none());
}

#[test]
fn property_batches_flush_once_across_sheets() {
    use crate::cascade::build_rule_index;
    use crate::dom::DefaultMediaEnv;
    let (limits, media) = (StyleLimits::default(), DefaultMediaEnv::default());
    let work = |sheets: usize| -> usize {
        let owned: Vec<String> = (0..sheets)
            .map(|i| format!("@property --p{i} {{syntax:\"*\";inherits:false}}"))
            .collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        BATCH_WORK.with(|work| work.set(0));
        let index = build_rule_index("", &refs, &media, &limits);
        assert_eq!(index.properties.iter().count(), sheets);
        BATCH_WORK.with(|work| work.get())
    };
    let (small, large) = (work(200), work(400));
    assert!(large <= small * 3, "batch work=({small},{large})");
    let a = "@property --x {syntax:\"*\";inherits:false}";
    let b = "@property --x {syntax:\"<length>\";inherits:true;initial-value:1px}";
    let index = build_rule_index("", &[a, b], &media, &limits);
    assert!(index.properties.get("--x").is_some_and(|x| x.inherits));
}

#[test]
fn at_property_name_is_one_dashed_ident_and_initial_value_is_closed() {
    let limits = StyleLimits::default();
    let odd = parse_registry(
        "@property --a b { syntax: \"*\"; inherits: false }",
        &limits,
    );
    assert!(odd.iter().next().is_none());
    let bad = parse_registry(
        "@property --x { syntax: \"<length>\"; inherits: false; initial-value: ) }",
        &limits,
    );
    assert!(bad.get("--x").is_none());
    let universal_bad = parse_registry(
        "@property --x { syntax: \"*\"; inherits: false; initial-value: ) }",
        &limits,
    );
    let reg = universal_bad
        .get("--x")
        .expect("universal registration kept");
    assert_eq!(reg.initial_value, None);
    let universal = PropertySyntax::Universal;
    assert_eq!(
        parse_initial_value(&universal, "(", &limits).as_deref(),
        Some("()")
    );
    assert_eq!(
        parse_initial_value(&universal, "a (b) c", &limits).as_deref(),
        Some("a (b) c")
    );
    assert_eq!(
        parse_initial_value(&universal, "a\0b", &limits).as_deref(),
        Some("a\u{FFFD}b")
    );
    assert_eq!(parse_initial_value(&universal, "a; b", &limits), None);
    assert_eq!(parse_initial_value(&universal, "\"a\nb\"", &limits), None);
}

#[test]
fn string_values_are_exactly_one_string_token() {
    let limits = StyleLimits::default();
    let ok = |value| {
        PropertyRegistry::validate_value(
            &PropertySyntax::Simple(SyntaxType::String),
            value,
            &limits,
        )
    };
    assert!(ok("\"x\""));
    assert!(ok("'a b'"));
    assert!(!ok("\"x\"; } .b { color: red }"));
    assert!(!ok("\"x\" \"y\""));
    assert!(!ok("x"));
    assert!(!ok("\"x"));
}

#[test]
fn initial_value_is_capped_by_bytes_not_syntax_alternatives() {
    let limits = StyleLimits::default();
    let register = |syntax: &str, initial: &str, limits: &StyleLimits| {
        let src = format!(
            "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {initial} }}"
        );
        parse_registry(&src, limits).get("--x").is_some()
    };
    let wide = vec!["<length>+"; 65].join("|");
    assert!(register(&wide, "1px", &limits));
    let tight = StyleLimits {
        max_var_bytes: 32,
        ..StyleLimits::default()
    };
    let syntax = ["<length>+"; 4].join("|");
    assert!(register(&syntax, "1px 1px 1px", &tight));
    let long = format!("\"{}\"", "a".repeat(40));
    assert!(!register("<string>", &long, &tight));
}

#[test]
fn property_initial_value_under_2mib_not_rejected_by_component_count() {
    let limits = StyleLimits::default();
    let alts = (0..100)
        .map(|i| format!("k{i}"))
        .collect::<Vec<_>>()
        .join(" | ");
    let initial = format!("\"{}\"", "a".repeat(22_000));
    let css = format!(
        "@property --x {{ syntax: \"{alts} | <string>\"; inherits: false; \
             initial-value: {initial}; }}"
    );
    let reg = parse_registry(&css, &limits);
    assert!(reg.get("--x").is_some(), "22 KB initial-value was dropped");
}
#[test]
fn rejects_non_universal_property_without_initial_or_important_descriptors() {
    let limits = StyleLimits::default();
    let missing = "@property --x { syntax: \"<length>\"; inherits: false; }";
    assert!(parse_registry(missing, &limits).get("--x").is_none());
    let imp = "@property --x { syntax: \"<length>\" !important; inherits: false; \
                   initial-value: 1px; }";
    assert!(parse_registry(imp, &limits).get("--x").is_none());
    let imp_initial = "@property --x { syntax: \"*\"; inherits: false; \
                           initial-value: 1px !important; }";
    let registry = parse_registry(imp_initial, &limits);
    let reg = registry.get("--x").expect("universal registration kept");
    assert_eq!(reg.initial_value, None);
}

#[test]
fn property_descriptors_skip_invalid_and_important_entries() {
    let limits = StyleLimits::default();
    let src = "@property --x { syntax: \"<length>\" !important; syntax: \"<color>\"; \
                   syntax: bogus; inherits: no; inherits: true; \
                   initial-value: red; initial-value: bogus; }";
    let registry = parse_registry(src, &limits);
    let reg = registry.get("--x").expect("last valid descriptors win");
    assert_eq!(reg.syntax, PropertySyntax::Simple(SyntaxType::Color));
    assert!(reg.inherits);
    assert_eq!(reg.initial_value.as_deref(), Some("rgb(255, 0, 0)"));
    let control = parse_registry(
        "@property --x { syntax: \"<length>\"; inherits: false; initial-value: red }",
        &limits,
    );
    assert!(control.get("--x").is_none());
}

#[test]
fn typed_initial_values_are_computed() {
    let limits = StyleLimits::default();
    let initial = |syntax: &str, value: &str| {
        let css = format!(
            "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {value} }}"
        );
        parse_registry(&css, &limits)
            .get("--x")
            .and_then(|reg| reg.initial_value.clone())
    };
    assert_eq!(initial("<color>", "red").as_deref(), Some("rgb(255, 0, 0)"));
    assert_eq!(
        initial("<color>#", "red, blue").as_deref(),
        Some("rgb(255, 0, 0), rgb(0, 0, 255)")
    );
    assert_eq!(initial("<number>", "calc(1/2)").as_deref(), Some("0.5"));
    assert_eq!(
        initial("<angle>", "calc(45deg * 2)").as_deref(),
        Some("90deg")
    );
    assert_eq!(
        initial("<percentage>", "calc(25% + 25%)").as_deref(),
        Some("50%")
    );
    assert_eq!(initial("<integer>", "calc(2 + 1)").as_deref(), Some("3"));
    assert_eq!(initial("<number>", "calc(1px)"), None);
    assert_eq!(initial("<color>", "1px"), None);
    assert_eq!(initial("<color>", "rgb(calc(1em / 1px) 0 0)"), None);
    for keep in ["currentcolor", "color-mix(in srgb, currentcolor, red)"] {
        assert_eq!(initial("<color>", keep).as_deref(), Some(keep));
    }
    let light = initial("<color>", "light-dark(green, red)");
    assert_eq!(light.as_deref(), Some("rgb(0, 128, 0)"));
    for (syntax, value, expected) in [
        ("<length-percentage>", "10%", Some("10%")),
        ("<length>", "calc(1px + 1px)", Some("2px")),
        ("<length>", "1in", Some("96px")),
        ("<length>", "10%", None),
        ("<length>", "calc(1px + 1em)", None),
    ] {
        let got = initial(syntax, value);
        assert_eq!(got.as_deref(), expected, "{syntax} {value}");
    }
}

#[test]
fn property_syntax_case_custom_ident_and_percentage_tokens() {
    let limits = StyleLimits::default();
    assert!(registered_syntax("<LENGTH>", "10px", &limits).is_none());
    assert!(registered_syntax("<Length>", "10px", &limits).is_none());
    assert!(registered_syntax("<custom-ident>", "-1", &limits).is_none());
    assert!(registered_syntax("<custom-ident>", "café", &limits).is_some());
    assert!(registered_syntax("<percentage>", "50 %", &limits).is_none());
    assert!(registered_syntax("<percentage>", "50%", &limits).is_some());
}
