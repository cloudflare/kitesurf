use super::*;

fn parse(css: &str) -> RuleList {
    RuleList::parse(css, &StyleLimits::default())
}

#[test]
fn parses_style_and_media_rules() {
    let list = parse(".a{color:red} @media print{.b{color:blue}}");
    assert_eq!(list.len(), 2);
    assert_eq!(list.get(0).unwrap().css_text(), ".a { color: red; }");
    assert_eq!(list.get(1).unwrap().nested().unwrap().len(), 1);
}

#[test]
fn inserts_and_removes_rules() {
    let limits = StyleLimits::default();
    let mut list = parse(".a{color:red} @media print{.b{color:blue}}");
    list.insert(1, ".c{}", &limits).unwrap();
    assert_eq!(list.len(), 3);
    let CssRule::Style { selector, .. } = list.get(1).unwrap() else {
        panic!("expected style rule");
    };
    assert_eq!(selector, ".c");
    assert_eq!(list.insert(9, ".d{}", &limits), Err(InsertError::IndexSize));
    assert_eq!(list.insert(0, "", &limits), Err(InsertError::Syntax));
    assert_eq!(
        list.insert(0, ".a{} .b{}", &limits),
        Err(InsertError::Syntax)
    );
    assert_eq!(
        list.insert(1, "@import url(x);", &limits),
        Err(InsertError::Hierarchy)
    );
    assert_eq!(list.insert(0, "@import url(x);", &limits), Ok(()));
    assert_eq!(list.remove(5), Err(RemoveError::IndexSize));
    assert_eq!(list.remove(0), Ok(()));
}

#[test]
fn drops_invalid_selectors_and_keeps_nesting() {
    assert_eq!(parse("..x{} .y{}").len(), 1);
    let nested = parse(".a { .b { color: red } }");
    assert_eq!(nested.len(), 1);
    let inner = nested.get(0).unwrap().nested().unwrap();
    assert_eq!(inner.len(), 1);
    assert_eq!(inner.get(0).unwrap().css_text(), "& .b { color: red; }");
}

#[test]
fn rule_texts_match_chrome() {
    for (css, expected) in [
        (
            "@media print{.a{color:red}}",
            "@media print {\n  .a { color: red; }\n}",
        ),
        (
            "@supports(display:grid){.a{color:red}}",
            "@supports (display:grid) {\n  .a { color: red; }\n}",
        ),
        (
            "@layer base{.a{color:red}}",
            "@layer base {\n  .a { color: red; }\n}",
        ),
        (
            "@container (min-width: 10px) { .a { color: red } }",
            "@container (min-width: 10px) {\n  .a { color: red; }\n}",
        ),
        (
            "@keyframes k { from { opacity: 0 } to { opacity: 1 } }",
            "@keyframes k { \n  0% { opacity: 0; }\n  100% { opacity: 1; }\n}",
        ),
        (
            "@font-face { font-family: X; font-weight: 700 }",
            "@font-face { font-family: X; font-weight: 700; }",
        ),
        (
            "@property --x { syntax: \"<length>\"; inherits: false; initial-value: 1px; }",
            "@property --x { syntax: \"<length>\"; inherits: false; initial-value: 1px; }",
        ),
        (
            "@counter-style a { system: numeric; symbols: x y; }",
            "@counter-style a { system: numeric; symbols: x y; }",
        ),
        (
            "@page :first { margin: 1cm; }",
            "@page :first { margin: 1cm; }",
        ),
        (
            ".a { color: red; & .b { color: blue } }",
            ".a {\n  color: red;\n  & .b { color: blue; }\n}",
        ),
        (
            ".a { color: red; .b { color: blue } }",
            ".a {\n  color: red;\n  & .b { color: blue; }\n}",
        ),
        (
            ".a{color:red;> .b{color:blue}}",
            ".a {\n  color: red;\n  & > .b { color: blue; }\n}",
        ),
    ] {
        let list = parse(css);
        assert_eq!(list.len(), 1, "{css}");
        assert_eq!(list.get(0).unwrap().css_text(), expected, "{css}");
    }
}
#[test]
fn rule_table_matches_chrome_159() {
    for (css, expected) in [
        (".a { background: red }", ".a { background: red; }"),
        (
            ".a { background: initial }",
            ".a { background: initial; }",
        ),
        (".a { font: 12px serif }", ".a { font: 12px serif; }"),
        (".a { font: initial }", ".a { font: initial; }"),
        (
            ".a { font-stretch: condensed }",
            ".a { font-stretch: condensed; }",
        ),
        (
            ".a { width: calc(10px + 2em) }",
            ".a { width: calc(2em + 10px); }",
        ),
        (
            ".a { width: .5px; opacity: .5 }",
            ".a { width: 0.5px; opacity: 0.5; }",
        ),
        (
            ".a { grid-row: 1 / 3; grid-column: 2 / 4 }",
            ".a { grid-area: 1 / 2 / 3 / 4; }",
        ),
        (".a { margin: var(--x) }", ".a { margin: var(--x); }"),
        (
            ".a { margin: var(--x); margin-top: 2px }",
            ".a { margin-right: ; margin-bottom: ; margin-left: ; margin-top: 2px; }",
        ),
        (
            ".a { color: #F00; background-image: url(a.png); font-family: 'My Font' }",
            ".a { color: rgb(255, 0, 0); background-image: url(\"a.png\"); font-family: \"My Font\"; }",
        ),
        (
            "@font-face { font-family: X; src: url(foo.woff2); }",
            "@font-face { font-family: X; src: url(\"foo.woff2\"); }",
        ),
        (
            "@font-face { font-family: \"My Font\"; src: url('foo.woff2') format('woff2'); }",
            "@font-face { font-family: \"My Font\"; src: url(\"foo.woff2\") format(\"woff2\"); }",
        ),
        (
            "@keyframes k { from { opacity: .5 } to { opacity: 1 } }",
            "@keyframes k { \n  0% { opacity: 0.5; }\n  100% { opacity: 1; }\n}",
        ),
        (
            "@keyframes k { from { opacity: 0 } .b { opacity: .5 } 50.0% { opacity: 1 } }",
            "@keyframes k { \n  0% { opacity: 0; }\n  50% { opacity: 1; }\n}",
        ),
        (
            "@keyframes k { from, 50% { opacity: 0 } }",
            "@keyframes k { \n  0%, 50% { opacity: 0; }\n}",
        ),
        (
            "@keyframes k { from, .b { opacity: 0 } }",
            "@keyframes k { \n}",
        ),
        (
            "@keyframes k { 50.0% { opacity: 1 } }",
            "@keyframes k { \n  50% { opacity: 1; }\n}",
        ),
        (
            "@page { size: A4; page-orientation: rotate-left; margin: 1cm }",
            "@page { size: a4; page-orientation: rotate-left; margin: 1cm; }",
        ),
        (
            "@page { size: A4 landscape; }",
            "@page { size: a4 landscape; }",
        ),
        (
            "@page { page-orientation: landscape; }",
            "@page { }",
        ),
        ("@layer a,b;", "@layer a, b;"),
        (
            "@container (min-width:10px) { .a { color: red } }",
            "@container (min-width: 10px) {\n  .a { color: red; }\n}",
        ),
        (
            "@container style(--x:red) { .a { color: red } }",
            "@container style(--x: red) {\n  .a { color: red; }\n}",
        ),
        (
            "@container (width>=10px) { .a { color: red } }",
            "@container (width >= 10px) {\n  .a { color: red; }\n}",
        ),
        (
            "@media (min-width:10px) { .a { color: red } }",
            "@media (min-width: 10px) {\n  .a { color: red; }\n}",
        ),
        (
            "@media print { .a { color: red; .b { color: blue } } }",
            "@media print {\n  .a {\n  color: red;\n  & .b { color: blue; }\n}\n}",
        ),
        (
            ".a { .b, .c { color: red } }",
            ".a {\n  & .b, & .c { color: red; }\n}",
        ),
        (
            ".a { [title=\"a&b\"] { color: red } }",
            ".a {\n  & [title=\"a&b\"] { color: red; }\n}",
        ),
        (
            ".a { & .b, .c { color: red } }",
            ".a {\n  & .b, & .c { color: red; }\n}",
        ),
        (
            ".a { .b, & .c { color: red } }",
            ".a {\n  & .b, & .c { color: red; }\n}",
        ),
        (
            ".a { &:hover { color: red } }",
            ".a {\n  &:hover { color: red; }\n}",
        ),
        (
            ".a { &.b { color: red } }",
            ".a {\n  &.b { color: red; }\n}",
        ),
        (
            ".a { :is(.b, .c) { color: red } }",
            ".a {\n  & :is(.b, .c) { color: red; }\n}",
        ),
    ] {
        let list = parse(css);
        assert_eq!(list.len(), 1, "{css}");
        assert_eq!(list.get(0).unwrap().css_text(), expected, "{css}");
    }
}
