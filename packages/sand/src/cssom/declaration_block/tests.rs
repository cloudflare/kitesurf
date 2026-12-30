use super::DeclarationBlock;
use crate::limits::StyleLimits;

fn limits() -> StyleLimits {
    StyleLimits::default()
}

#[test]
fn parses_and_expands_shorthands() {
    let block = DeclarationBlock::parse("color: red; margin: 1px 2px", &limits());
    assert_eq!(block.len(), 5);
    assert_eq!(block.item(0), Some("color"));
    assert_eq!(block.value("margin-left").as_deref(), Some("2px"));
}

#[test]
fn set_validates_and_updates_in_place() {
    let limits = limits();
    let mut block = DeclarationBlock::parse("color: red; margin: 1px 2px", &limits);
    assert!(!block.set("color", "notacolor", false, &limits));
    assert_eq!(block.value("color").as_deref(), Some("red"));
    assert!(block.set("color", "blue", true, &limits));
    assert!(block.is_important("color"));
    assert!(block.remove("margin"));
    assert_eq!(block.len(), 1);
    assert!(block.set("COLOR", "green", false, &limits));
    assert_eq!(block.value("color").as_deref(), Some("green"));
    assert!(!block.set("color", "green", false, &limits));
    assert!(!block.set("color", "GREEN", false, &limits));
    assert!(block.set("color", "", false, &limits));
    assert!(!block.set("color", "", false, &limits));
    assert_eq!(block.value("color"), None);
    assert!(!block.set("not-a-property", "1px", false, &limits));
}

#[test]
fn declarations_keep_the_order_chrome_159_gives_them() {
    let limits = limits();
    let parsed = |css: &str| DeclarationBlock::parse(css, &limits).css_text();
    assert_eq!(
        parsed("color:red;width:1px;color:blue"),
        "width: 1px; color: blue;"
    );
    assert_eq!(
        parsed("color:red!important;width:1px;color:blue"),
        "width: 1px; color: red !important;"
    );
    assert_eq!(parsed("--x:;col\\6fr:red"), "--x: ; color: red;");
    let set = |css: &str, name: &str, value: &str| {
        let mut block = DeclarationBlock::parse(css, &limits);
        block.set(name, value, false, &limits);
        block.css_text()
    };
    assert_eq!(
        set("color:red;width:1px", "color", "blue"),
        "color: blue; width: 1px;"
    );
    assert_eq!(
        set("color:red!important;width:1px", "color", "blue"),
        "width: 1px; color: blue;"
    );
    assert_eq!(set("color:red;width:1px", "color", ""), "width: 1px;");
    assert_eq!(set("--x:1", "--x", ""), "");
    assert_eq!(set("--x:1", "--x", " "), "--x: ;");
    assert_eq!(set("color:red", " color ", "blue"), "color: red;");
    assert_eq!(set("color:red", "co\\6cor", "blue"), "color: red;");
    assert_eq!(set("color:red", "color", "blue !important"), "color: red;");
}

#[test]
fn parse_keeps_earlier_important() {
    let block = DeclarationBlock::parse("color: red !important; color: blue", &limits());
    assert_eq!(block.value("color").as_deref(), Some("red"));
    assert!(block.is_important("color"));
}

#[test]
fn custom_names_are_case_sensitive() {
    let block = DeclarationBlock::parse("--A: x; --a: y", &limits());
    assert_eq!(block.len(), 2);
    assert_eq!(block.value("--A").as_deref(), Some("x"));
    assert_eq!(block.value("--a").as_deref(), Some("y"));
}

#[test]
fn css_text_is_canonical() {
    let block = DeclarationBlock::parse("color:red!important;--x: 1", &limits());
    assert_eq!(block.css_text(), "color: red !important; --x: 1;");
}

type Case = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static str,
);

const CHROME_CASES: &[Case] = &[
    (
        "margin:1px 2px",
        &[("margin", "1px 2px")],
        "margin: 1px 2px;",
    ),
    (
        "margin:1px 2px 3px 2px",
        &[("margin", "1px 2px 3px")],
        "margin: 1px 2px 3px;",
    ),
    (
        "margin-top:1px;margin-right:2px;margin-bottom:1px;margin-left:2px",
        &[("margin", "1px 2px")],
        "margin: 1px 2px;",
    ),
    ("margin-top:1px", &[("margin", "")], "margin-top: 1px;"),
    (
        "margin:1px;margin-top:2px!important",
        &[("margin", "")],
        "margin-right: 1px; margin-bottom: 1px; margin-left: 1px; margin-top: 2px !important;",
    ),
    (
        "margin:inherit",
        &[("margin", "inherit")],
        "margin: inherit;",
    ),
    (
        "margin:inherit;margin-top:1px",
        &[("margin", "")],
        "margin-right: inherit; margin-bottom: inherit; margin-left: inherit; margin-top: 1px;",
    ),
    (
        "border:1px solid red",
        &[
            ("border", "1px solid red"),
            ("border-width", "1px"),
            ("border-top", "1px solid red"),
        ],
        "border: 1px solid red;",
    ),
    (
        "border:1px solid red;border-top-width:2px",
        &[
            ("border", ""),
            ("border-width", "2px 1px 1px"),
            ("border-top", "2px solid red"),
            ("border-color", "red"),
        ],
        "border-width: 2px 1px 1px; border-style: solid; border-color: red; border-image: none;",
    ),
    (
        "border-width:1px 2px;border-style:solid;border-color:red",
        &[("border", ""), ("border-width", "1px 2px")],
        "border-width: 1px 2px; border-style: solid; border-color: red;",
    ),
    (
        "border-top:1px solid",
        &[("border-top", "1px solid")],
        "border-top: 1px solid;",
    ),
    ("inset:1px 2px", &[("inset", "1px 2px")], "inset: 1px 2px;"),
    (
        "overflow:hidden",
        &[("overflow", "hidden")],
        "overflow: hidden;",
    ),
    (
        "overflow:hidden auto",
        &[("overflow", "hidden auto")],
        "overflow: hidden auto;",
    ),
    ("gap:1px 2px", &[("gap", "1px 2px")], "gap: 1px 2px;"),
    ("gap:1px", &[("gap", "1px")], "gap: 1px;"),
    ("flex:1", &[("flex", "1 1 0%")], "flex: 1 1 0%;"),
    ("flex:auto", &[("flex", "1 1 auto")], "flex: 1 1 auto;"),
    ("flex:none", &[("flex", "0 0 auto")], "flex: 0 0 auto;"),
    ("flex:2 3 10px", &[("flex", "2 3 10px")], "flex: 2 3 10px;"),
    (
        "flex-flow:row wrap",
        &[("flex-flow", "wrap")],
        "flex-flow: wrap;",
    ),
    (
        "flex-flow:row nowrap",
        &[("flex-flow", "row")],
        "flex-flow: row;",
    ),
    (
        "flex-flow:column",
        &[("flex-flow", "column")],
        "flex-flow: column;",
    ),
    (
        "border-radius:1px 2px / 3px",
        &[("border-radius", "1px 2px / 3px")],
        "border-radius: 1px 2px / 3px;",
    ),
    (
        "border-radius:5px",
        &[("border-radius", "5px")],
        "border-radius: 5px;",
    ),
    ("outline:none", &[("outline", "none")], "outline: none;"),
    (
        "list-style:none",
        &[("list-style", "none")],
        "list-style: none;",
    ),
    (
        "list-style:square inside",
        &[("list-style", "inside square")],
        "list-style: inside square;",
    ),
    (
        "place-items:center",
        &[("place-items", "center")],
        "place-items: center;",
    ),
    (
        "place-content:center start",
        &[("place-content", "center start")],
        "place-content: center start;",
    ),
    (
        "columns:2 10px",
        &[("columns", "10px 2")],
        "columns: 10px 2;",
    ),
    (
        "text-decoration:underline red",
        &[("text-decoration", "underline red")],
        "text-decoration: underline red;",
    ),
    (
        "scroll-margin:1px 2px",
        &[("scroll-margin", "1px 2px")],
        "scroll-margin: 1px 2px;",
    ),
    (
        "margin-inline:1px 1px",
        &[("margin-inline", "1px")],
        "margin-inline: 1px;",
    ),
    (
        "border-block:1px solid red",
        &[("border-block", "1px solid red")],
        "border-block: 1px solid red;",
    ),
];

#[test]
fn serializes_specified_values_as_chrome_does() {
    let limits = limits();
    let cases: &[(&str, &str, &str)] = &[
        ("left", "0", "0px"),
        ("margin-top", "0", "0px"),
        ("color", "#F00", "rgb(255, 0, 0)"),
        ("width", "010.50PX", "10.5px"),
        ("margin-left", "var( --X )", "var( --X )"),
        ("gap", "0", "0px"),
        ("grid-gap", "1px 2px", "1px 2px"),
        ("grid-column", "3", "3"),
        ("grid-row", "span 2 / 3", "span 2 / 3"),
        ("grid-area", "1 / 2", "1 / 2"),
        (
            "grid-template",
            "\"a\" 10px \"b\" / 1fr",
            "\"a\" 10px \"b\" / 1fr",
        ),
        ("grid", "auto-flow 50px / 1fr", "auto-flow 50px / 1fr"),
        ("grid", "none", "none"),
    ];
    for &(property, input, expected) in cases {
        let css = format!("{property}: {input}");
        let block = DeclarationBlock::parse(&css, &limits);
        let actual = block.value(property).unwrap_or_default();
        assert_eq!(actual, expected, "{property} in {css}");
    }
}

#[test]
fn matches_chrome_159_shorthand_serialization() {
    let limits = limits();
    for case in CHROME_CASES {
        let (css, values, expected_css) = *case;
        let block = DeclarationBlock::parse(css, &limits);
        // Chrome returns "" for a value that is not there.
        for &(name, expected) in values {
            let actual = block.value(name).unwrap_or_default();
            assert_eq!(actual, expected, "{name} in {css}");
        }
        assert_eq!(block.css_text(), expected_css, "cssText of {css}");
    }
}
type DeclCase = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static str,
);

const CHROME_DECL_TABLE: &[DeclCase] = &[
    (
        "background:red",
        "background: red;",
        &[("background", "red"), ("background-color", "red")],
        "background-image background-position-x background-position-y background-size background-repeat background-attachment background-origin background-clip background-color",
    ),
    (
        "background:initial",
        "background: initial;",
        &[("background", "initial"), ("background-color", "initial")],
        "background-image background-position-x background-position-y background-size background-repeat background-attachment background-origin background-clip background-color",
    ),
    (
        "font:12px serif",
        "font: 12px serif;",
        &[("font", "12px serif"), ("font-stretch", "normal")],
        "font-style font-variant-caps font-variant-ligatures font-variant-numeric font-variant-east-asian font-variant-alternates font-size-adjust font-language-override font-kerning font-optical-sizing font-feature-settings font-variation-settings font-variant-position font-variant-emoji font-weight font-stretch font-size line-height font-family",
    ),
    (
        "font:initial",
        "font: initial;",
        &[("font", "initial"), ("font-stretch", "initial")],
        "font-style font-variant-ligatures font-variant-caps font-variant-numeric font-variant-east-asian font-variant-alternates font-variant-position font-variant-emoji font-weight font-stretch font-size line-height font-family font-optical-sizing font-size-adjust font-kerning font-feature-settings font-variation-settings font-language-override",
    ),
    (
        "font-stretch:condensed",
        "font-stretch: condensed;",
        &[("font-stretch", "condensed")],
        "font-stretch",
    ),
    (
        "width:calc(10px + 2em)",
        "width: calc(2em + 10px);",
        &[("width", "calc(2em + 10px)")],
        "width",
    ),
    (
        "grid-row:1 / 3;grid-column:2 / 4",
        "grid-area: 1 / 2 / 3 / 4;",
        &[
            ("grid-row", "1 / 3"),
            ("grid-column", "2 / 4"),
            ("grid-area", "1 / 2 / 3 / 4"),
        ],
        "grid-row-start grid-row-end grid-column-start grid-column-end",
    ),
    (
        "grid-area:1 / 2 / 3 / 4",
        "grid-area: 1 / 2 / 3 / 4;",
        &[
            ("grid-row", "1 / 3"),
            ("grid-column", "2 / 4"),
            ("grid-area", "1 / 2 / 3 / 4"),
        ],
        "grid-row-start grid-column-start grid-row-end grid-column-end",
    ),
    (
        "margin:var(--x)",
        "margin: var(--x);",
        &[("margin", "var(--x)"), ("margin-top", "")],
        "margin-top margin-right margin-bottom margin-left",
    ),
    (
        "margin:var(--x);margin-top:2px",
        "margin-right: ; margin-bottom: ; margin-left: ; margin-top: 2px;",
        &[("margin-top", "2px"), ("margin-left", "")],
        "margin-right margin-bottom margin-left margin-top",
    ),
];

#[test]
fn declaration_table_matches_chrome_159() {
    let limits = limits();
    for (css, expected_css, props, expected_items) in CHROME_DECL_TABLE {
        let block = DeclarationBlock::parse(css, &limits);
        for (name, expected) in *props {
            let actual = block.value(name).unwrap_or_default();
            assert_eq!(actual, *expected, "{name} in {css}");
        }
        let items: Vec<&str> = (0..block.len())
            .map(|index| block.item(index).unwrap_or(""))
            .collect();
        assert_eq!(items.join(" "), *expected_items, "items of {css}");
        assert_eq!(block.css_text(), *expected_css, "cssText of {css}");
    }
}
