use super::*;

fn typed_json(property: &str, css_text: &str) -> serde_json::Value {
    serde_json::to_value(parse_typed_style_value(property, css_text).unwrap()).unwrap()
}

fn numeric_json(css_text: &str) -> serde_json::Value {
    serde_json::to_value(parse_typed_numeric_value(css_text).unwrap()).unwrap()
}

fn css_text(rule: &CounterStyleRuleDto) -> String {
    let body: String = rule
        .descriptors
        .iter()
        .map(|descriptor| format!("{}: {}; ", descriptor.name, descriptor.value))
        .collect();
    format!("@counter-style {} {{ {body}}}", rule.name)
}

#[test]
fn typed_style_values_match_stylo_shapes() {
    assert_eq!(
        typed_json("display", "block"),
        serde_json::json!({"values": [{"type": "keyword", "value": "block"}]})
    );
    assert_eq!(
        typed_json("margin-left", "12px"),
        serde_json::json!({"values": [{"type": "unit", "value": 12.0, "unit": "px"}]})
    );
    assert_eq!(
        typed_json("color", "rgb(1 2 3)"),
        serde_json::json!({"values": [{"type": "generic", "css_text": "rgb(1, 2, 3)"}]})
    );
    assert_eq!(
        typed_json("width", "calc(10px + 2em)")["values"][0]["type"],
        "sum"
    );
    for (property, css, kind) in [
        ("width", "min(10px, 20%)", "min"),
        ("width", "max(10px, 20%)", "max"),
        ("width", "clamp(10px, 20%, 30px)", "clamp"),
    ] {
        assert_eq!(
            typed_json(property, css)["values"][0]["type"],
            kind,
            "{css}"
        );
    }
    let unparsed = typed_json("width", "var(--base, 10px)");
    assert_eq!(unparsed["values"][0]["type"], "unparsed");
    assert_eq!(unparsed["values"][0]["segments"][0]["name"], "--base");
    // Sand keeps transform arguments as text; the twin yields a generic value.
    let transform = typed_json("transform", "translate(10px, 20%) rotate(30deg)");
    assert_eq!(transform["values"][0]["type"], "generic");
    for (property, css) in [
        ("not-a-property", "1px"),
        ("width", "not-a-width"),
        ("width", "1px !important"),
    ] {
        assert!(
            parse_typed_style_value(property, css).is_err(),
            "{property} {css}"
        );
    }
}

#[test]
fn typed_numeric_values_match_stylo_shapes() {
    assert_eq!(
        numeric_json("12px"),
        serde_json::json!({"type": "unit", "value": 12.0, "unit": "px"})
    );
    assert_eq!(numeric_json("calc(10px + 2em)")["type"], "sum");
    assert_eq!(numeric_json("calc(10px * 2)")["values"][0]["value"], 20.0);
    assert_eq!(numeric_json("calc(1 + 4)")["values"][0]["unit"], "number");
    assert_eq!(numeric_json("min(10px, 20%)")["type"], "min");
    assert_eq!(numeric_json("calc(2 * min(10px, 20%))")["type"], "product");
    for css in ["red", "12px trailing", "calc(calc(1px * 2s) + 3%)"] {
        assert!(parse_typed_numeric_value(css).is_err(), "{css}");
    }
}

#[test]
fn counter_style_rules_match_stylo() {
    let text = |css: &str, field: &str, value: &str| {
        counter_style_rule(css, field, value)
            .ok()
            .map(|rule| css_text(&rule))
    };
    for (css, expected) in [
        ("@counter-style a {}", "@counter-style a { }"),
        (
            "@counter-style a { nothing: 1; prefix: '(' }",
            "@counter-style a { prefix: \"(\"; }",
        ),
        (
            "@counter-style a { system: numeric; symbols: x }",
            "@counter-style a { system: numeric; symbols: x; }",
        ),
    ] {
        assert_eq!(text(css, "", "").as_deref(), Some(expected), "{css}");
    }
    for css in [
        "@counter-style none {}",
        "@counter-style {}",
        "@counter-style a;",
        "a {}",
    ] {
        assert_eq!(text(css, "", ""), None, "{css}");
    }
    let numeric = "@counter-style a { system: numeric }";
    assert_eq!(
        text(numeric, "name", "b").as_deref(),
        Some("@counter-style b { system: numeric; }")
    );
    let two = text(numeric, "symbols", "x y").expect("two symbols are enough");
    assert!(two.contains("symbols: x y;"), "{two}");
    assert_eq!(text(numeric, "symbols", "x"), None);
    assert_eq!(text(numeric, "system", "cyclic"), None);
    assert!(text(numeric, "suffix", "':'")
        .expect("suffix")
        .contains("suffix: \":\";"));
}

#[test]
fn page_selectors_are_canonical() {
    for (prelude, expected) in [
        ("", Some("")),
        ("  A , b:FIRST ", Some("A, b:first")),
        (":left", Some(":left")),
        (
            "name1\\{\\}name2, Foo:first:LEFT",
            Some("name1\\{\\}name2, Foo:first:left"),
        ),
        ("a:first:left", Some("a:first:left")),
    ] {
        assert_eq!(
            ks_canonicalize_page_selectors(prelude).as_deref(),
            expected,
            "{prelude}"
        );
    }
    for bad in ["--dashed", "bogus:visited", "a,", ",", "a,,b", "a :first"] {
        assert_eq!(ks_canonicalize_page_selectors(bad), None, "{bad}");
    }
}

#[test]
fn inline_property_values_are_canonical() {
    for (css, property, expected) in [
        ("color: red; margin: 1px 2px", "color", "red"),
        ("color: red; margin: 1px 2px", "margin", "1px 2px"),
        ("color: rgb(1 2 3)", "color", "rgb(1, 2, 3)"),
        ("margin: 1px", "padding", ""),
        ("COLOR: red", "color", "red"),
        ("--x: 1", "--x", "1"),
        ("width: 10px", "width", "10px"),
        ("width: not-a-width", "width", ""),
    ] {
        assert_eq!(
            ks_get_property_value(css, property),
            expected,
            "{css} {property}"
        );
    }
}

#[test]
fn stylesheet_rules_match_stylo_shape() {
    let sheet = ks_parse_stylesheet_structured(
        "p, .a { color: red; margin: 1px 2px } @media all { p {} } .b { --x: 1 }",
    );
    let value = serde_json::to_value(&sheet).unwrap();
    let rules = value["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0]["selector_text"], "p, .a");
    assert_eq!(
        rules[0]["selector_specificities"],
        serde_json::json!([1, 1024])
    );
    let names: Vec<_> = rules[0]["declarations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|decl| decl["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "color",
            "margin-top",
            "margin-right",
            "margin-bottom",
            "margin-left"
        ]
    );
    assert_eq!(rules[1]["declarations"][0]["name"], "--x");
    assert_eq!(rules[1]["source_line"], 0);
}
