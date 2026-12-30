use super::*;

fn limits() -> StyleLimits {
    StyleLimits::default()
}

#[test]
fn parses_style_rules_and_important() {
    let src = "a, b { color: red !important; width: 10px; }";
    let sheet = parse_stylesheet(src, &limits());
    assert_eq!(sheet.rules.len(), 1);
    let Rule::Style(rule) = &sheet.rules[0] else {
        panic!("expected style rule")
    };
    assert_eq!(rule.selector_span.slice(src), "a, b");
    assert_eq!(rule.decl_len, 2);
    assert_eq!(sheet.decls[0].name_span.slice(src), "color");
    assert_eq!(sheet.decls[0].value_span.slice(src), "red");
    assert!(sheet.decls[0].important);
    assert_eq!(sheet.decls[1].value_span.slice(src), "10px");
    assert!(!sheet.decls[1].important);
}

#[test]
fn parses_at_rules() {
    let src = "@import url(x.css); @media screen { .a { color: blue; } } @layer base { .b { margin: 0; } } @supports (display: grid) { .c { top: 0; } } @scope (.root) { .d { left: 1px; } } @container (min-width: 1px) { .e { right: 2px; } } @keyframes spin { from { opacity: 0; } to { opacity: 1; } } @font-face { font-family: X; src: url(x); }";
    let sheet = parse_stylesheet(src, &limits());
    assert_eq!(sheet.rules.len(), 8);
    let Rule::At(import_rule) = &sheet.rules[0] else {
        panic!("expected import at-rule")
    };
    assert_eq!(import_rule.name_span.slice(src), "@import");
    for index in 1..8 {
        let Rule::At(rule) = &sheet.rules[index] else {
            panic!("expected at-rule")
        };
        assert!(rule.block_span.is_some());
    }
    let Rule::At(font_face) = &sheet.rules[7] else {
        panic!("expected font-face")
    };
    assert_eq!(font_face.name_span.slice(src), "@font-face");
    assert_eq!(font_face.decl_len, 2);
}

#[test]
fn nested_at_rule_keeps_bare_declarations() {
    let src = ".a { @media screen { color: red; } }";
    let sheet = parse_stylesheet(src, &limits());
    let Rule::Style(outer) = &sheet.rules[0] else {
        panic!("expected style rule")
    };
    let Rule::At(media) = &outer.nested_rules[0] else {
        panic!("expected media rule")
    };
    let Rule::Style(inner) = &media.nested_rules[0] else {
        panic!("expected implicit style rule")
    };
    assert_eq!(inner.selector_span.slice(src), "");
    let decl = &sheet.decls[inner.decl_start as usize];
    assert_eq!(decl.name_span.slice(src), "color");
    assert_eq!(decl.value_span.slice(src), "red");
    assert_eq!(inner.decl_len, 1);
}

#[test]
fn trailing_declarations_follow_nested_rules() {
    let src = ".a { & { color: red; } color: blue; }";
    let sheet = parse_stylesheet(src, &limits());
    let Rule::Style(outer) = &sheet.rules[0] else {
        panic!("expected style rule")
    };
    assert_eq!(outer.decl_len, 0);
    assert_eq!(outer.nested_rules.len(), 2);
    let Rule::Style(first) = &outer.nested_rules[0] else {
        panic!("expected nested style rule")
    };
    assert_eq!(first.selector_span.slice(src), "&");
    let Rule::Style(last) = &outer.nested_rules[1] else {
        panic!("expected implicit style rule")
    };
    assert_eq!(last.selector_span.slice(src), "");
    let decl = &sheet.decls[last.decl_start as usize];
    assert_eq!(decl.value_span.slice(src), "blue");
    assert_eq!(last.decl_len, 1);
}

#[test]
fn function_parens_protect_semicolons() {
    let src = ".a { --x: fn(;); color: red; }";
    let sheet = parse_stylesheet(src, &limits());
    let Rule::Style(rule) = &sheet.rules[0] else {
        panic!("expected style rule")
    };
    assert_eq!(rule.decl_len, 2);
    assert_eq!(sheet.decls[0].value_span.slice(src), "fn(;)");
    assert_eq!(sheet.decls[1].name_span.slice(src), "color");
    let decls = parse_declaration_list("--x: fn(;); color: red", &limits());
    assert_eq!(decls.len(), 2);
    assert_eq!(decls[0].value_span.slice("--x: fn(;); color: red"), "fn(;)");
}

#[test]
fn parses_css_nesting() {
    let src = ".a { color: red; & .b { width: 1px; } @media screen { .c { top: 0; } } }";
    let sheet = parse_stylesheet(src, &limits());
    let Rule::Style(outer) = &sheet.rules[0] else {
        panic!("expected style rule")
    };
    assert_eq!(outer.decl_len, 1);
    assert_eq!(outer.nested_rules.len(), 2);
    assert!(matches!(outer.nested_rules[0], Rule::Style(_)));
    assert!(matches!(outer.nested_rules[1], Rule::At(_)));
}

#[test]
fn recovers_from_malformed_input() {
    let src = "} a { color red; width: 2px; } .broken { ;;; } .ok { left: 0; } @media ( { .z { top: 1px; } }";
    let sheet = parse_stylesheet(src, &limits());
    let names: Vec<&str> = sheet
        .rules
        .iter()
        .filter_map(|rule| match rule {
            Rule::Style(style) => Some(style.selector_span.slice(src)),
            Rule::At(_) => None,
        })
        .collect();
    assert!(names.contains(&".ok"));
    assert_eq!(sheet.decls.len(), 2);
}

#[test]
fn parses_declaration_list() {
    let src = "color: red !IMPORTANT; width: calc(1px + (2px)); bad; --x: {a: 1};";
    let decls = parse_declaration_list(src, &limits());
    assert_eq!(decls.len(), 3);
    assert_eq!(decls[0].name_span.slice(src), "color");
    assert_eq!(decls[0].value_span.slice(src), "red");
    assert!(decls[0].important);
    assert_eq!(decls[1].value_span.slice(src), "calc(1px + (2px))");
    assert_eq!(decls[2].name_span.slice(src), "--x");
}

#[test]
fn escaped_important_is_stripped_and_other_bangs_reject() {
    let src = "color: red !\\69 mportant;";
    let decls = parse_declaration_list(src, &limits());
    assert_eq!(decls.len(), 1);
    assert!(decls[0].important);
    assert_eq!(decls[0].value_span.slice(src), "red");
    let imp = |s| strip_important_value(s, &limits());
    assert_eq!(imp("red !\\69 mportant"), Some("red"));
    assert_eq!(imp("!important"), Some(""));
    assert_eq!(imp("red !\\69 mportantx"), None);
    assert!(parse_declaration_list("color: red !\\69 mportantx;", &limits()).is_empty());
}

#[test]
fn dashed_block_starts_rule_and_escaped_custom_keeps_value() {
    let src = ".a { --foo { color: red; } color: green; }";
    let sheet = parse_stylesheet(src, &limits());
    assert!(sheet
        .decls
        .iter()
        .any(|d| d.value_span.slice(src) == "green"));
    assert!(
        matches!(&sheet.rules[0], Rule::Style(o) if matches!(&o.nested_rules[0],
            Rule::Style(n) if n.selector_span.slice(src) == "--foo"))
    );
    let src = ".a { \\2d -x: { a: 1 }; color: green; }";
    let sheet = parse_stylesheet(src, &limits());
    assert_eq!(sheet.decls[0].name_span.slice(src), "\\2d -x");
    let values: Vec<&str> = sheet
        .decls
        .iter()
        .map(|d| d.value_span.slice(src))
        .collect();
    assert_eq!(values, ["{ a: 1 }", "green"]);
    assert!(matches!(&sheet.rules[0], Rule::Style(o) if o.nested_rules.is_empty()));
}

#[test]
fn declaration_list_reuses_the_caller_buffer() {
    let src = "color: red !IMPORTANT; width: calc(1px + (2px)); --x: {a: 1};";
    let fresh = parse_declaration_list(src, &limits());
    let mut decls = Vec::new();
    parse_declaration_list_into(src, &limits(), &mut decls);
    assert_eq!(decls, fresh);
    let longer = ".a { color: rgb(1, 2, 3); content: \"x;y\" }";
    parse_declaration_list_into(longer, &limits(), &mut decls);
    parse_declaration_list_into(src, &limits(), &mut decls);
    assert_eq!(decls, fresh);
    let capacity = decls.capacity();
    parse_declaration_list_into("a: b(1)", &limits(), &mut decls);
    assert_eq!(decls.len(), 1);
    assert_eq!(decls[0].value_span.slice("a: b(1)"), "b(1)");
    assert!(decls.capacity() >= capacity);
}

#[test]
fn filters_at_rule_blocks_without_parsing_interior() {
    let src = "@media print { .a { color: red; } } @media screen { .b { color: blue; } }";
    let mut keep = |name: &str, prelude: &str| {
        !name.eq_ignore_ascii_case("@media") || !prelude.contains("print")
    };
    let sheet = parse_stylesheet_filtered(src, &limits(), &mut keep);
    assert_eq!(sheet.rules.len(), 2);
    let Rule::At(skipped) = &sheet.rules[0] else {
        panic!("expected at-rule")
    };
    assert!(skipped.nested_rules.is_empty());
    assert!(skipped.block_span.is_some());
    let Rule::At(kept) = &sheet.rules[1] else {
        panic!("expected at-rule")
    };
    assert_eq!(kept.nested_rules.len(), 1);
    assert_eq!(sheet.decls.len(), 1);
    let full = parse_stylesheet(src, &limits());
    assert_eq!(full.decls.len(), 2);
}

#[test]
fn adversarial_nesting_and_parens_do_not_overflow() {
    let limits = StyleLimits {
        max_nesting_depth: 16,
        ..StyleLimits::default()
    };
    let braces = parse_stylesheet(&"{".repeat(10_000), &limits);
    assert!(braces.rules.is_empty());
    let nested = parse_stylesheet(&".a{".repeat(10_000), &limits);
    assert!(!nested.rules.is_empty());
    let parens = parse_stylesheet(&"(".repeat(10_000), &limits);
    assert!(parens.rules.is_empty());
    let decls = parse_declaration_list(&"(".repeat(10_000), &limits);
    assert!(decls.is_empty());
}

#[test]
fn declaration_and_statement_scanners_agree_on_mismatched_groups() {
    let cases: &[&[u8]] = &[b"([);]{}", b"[(];){}", b"[url(a]b);]{}"];
    for unit in cases {
        let decl = scan_declaration(unit, 0, unit.len(), true);
        let (_term, kind) = scan_statement(unit, 0, unit.len(), true, true);
        assert_eq!(decl.has_block, kind == b'{', "unit: {unit:?}");
    }
    let unit = b"([);]{}";
    assert!(!scan_declaration(unit, 0, unit.len(), true).has_block);
    let (_term, kind) = scan_statement(unit, 0, unit.len(), true, true);
    assert_ne!(kind, b'{');
    let normal = b"a{";
    assert!(scan_declaration(normal, 0, normal.len(), true).has_block);
    let (_term, kind) = scan_statement(normal, 0, normal.len(), true, true);
    assert_eq!(kind, b'{');
    let decl_only = b"color: red;";
    assert!(!scan_declaration(decl_only, 0, decl_only.len(), true).has_block);
    let (_term, kind) = scan_statement(decl_only, 0, decl_only.len(), true, true);
    assert_eq!(kind, b';');
}

#[test]
fn rule_lists_over_the_old_rule_cap_are_kept() {
    let limits = StyleLimits::default();
    let css = "a{}".repeat(250_001);
    let sheet = parse_stylesheet(&css, &limits);
    assert_eq!(sheet.rules.len(), 250_001);
    let mut keep = |_: &str, _: &str| true;
    let fast = crate::syntax::scan_stylesheet_fast(&css, &limits, &mut keep);
    assert_eq!(fast.len(), 250_001);
}

#[test]
fn nested_style_body_keeps_every_nested_rule() {
    let limits = StyleLimits::default();
    let css = format!("a{{{}}}", "b{}".repeat(300));
    let sheet = parse_stylesheet(&css, &limits);
    let nested = match sheet.rules.first() {
        Some(Rule::Style(rule)) => rule.nested_rules.len(),
        _ => 0,
    };
    assert_eq!(nested, 300);
}

#[test]
fn cdc_is_skipped_only_at_the_top_level() {
    let src = "--> .a { color: red } .b { -->width: 1px; color: blue }";
    let sheet = parse_stylesheet(src, &limits());
    assert_eq!(sheet.rules.len(), 2);
    let Rule::Style(first) = &sheet.rules[0] else {
        panic!("expected style rule")
    };
    assert_eq!(first.selector_span.slice(src), ".a");
    assert_eq!(sheet.decls.len(), 2);
    let mut keep = |_: &str, _: &str| true;
    let fast = crate::syntax::scan_stylesheet_fast(src, &limits(), &mut keep);
    assert_eq!(fast.len(), 2);
}

#[test]
fn top_level_scope_keeps_bare_declarations_and_nested_rules() {
    let src = "@scope (.card) { color: red; .child { color: blue; } }";
    let sheet = parse_stylesheet(src, &limits());
    let Rule::At(scope) = &sheet.rules[0] else {
        panic!("expected at-rule")
    };
    assert_eq!(scope.nested_rules.len(), 2);
    assert!(
        matches!(&scope.nested_rules[0], Rule::Style(s) if s.selector_span.slice(src).is_empty())
    );
    assert!(
        matches!(&scope.nested_rules[1], Rule::Style(s) if s.selector_span.slice(src) == ".child")
    );
    assert_eq!(sheet.decls.len(), 2);
}

#[test]
fn semicolon_does_not_split_qualified_rule_preludes() {
    let src = "invalid; .evil { display: block !important; }";
    let sheet = parse_stylesheet(src, &limits());
    let Rule::Style(rule) = &sheet.rules[0] else {
        panic!("style")
    };
    assert_eq!(sheet.rules.len(), 1);
    assert_eq!(rule.selector_span.slice(src), "invalid; .evil");
    let media = "@media screen { invalid; .evil { color: red } }";
    let sheet = parse_stylesheet(media, &limits());
    let Rule::At(rule) = &sheet.rules[0] else {
        panic!("at-rule")
    };
    assert_eq!(rule.nested_rules.len(), 1);
    let sheet = parse_stylesheet("@import url(x); .a { color: red }", &limits());
    assert_eq!(sheet.rules.len(), 2);
    assert!(matches!(sheet.rules[0], Rule::At(_)));
}
