use super::*;
use crate::test_support::query_selector_id;
use crate::DomHandle;

fn sand_store(context: &str, css: &str) -> DeclarationStore {
    DeclarationStore::new(context, css, StyleLimits::default()).expect("context")
}

fn prefs() {
    crate::style::cssom::init_style_prefs();
}

#[test]
fn declaration_stores_match_chrome() {
    prefs();
    struct Case {
        context: &'static str,
        css: &'static str,
        css_text: &'static str,
        length: u32,
        items: Option<&'static [&'static str]>,
        values: &'static [(&'static str, &'static str)],
        priority: &'static [(&'static str, &'static str)],
    }
    let cases = [
        Case {
            context: "style",
            css: "color:red",
            css_text: "color: red;",
            length: 1,
            items: Some(&["color"]),
            values: &[("color", "red")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "color:red !important",
            css_text: "color: red !important;",
            length: 1,
            items: Some(&["color"]),
            values: &[("color", "red")],
            priority: &[("color", "important")],
        },
        Case {
            context: "style",
            css: "margin:1px 2px",
            css_text: "margin: 1px 2px;",
            length: 4,
            items: Some(&["margin-top", "margin-right", "margin-bottom", "margin-left"]),
            values: &[("margin", "1px 2px"), ("margin-left", "2px"), ("margin-top", "1px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "margin:1px 2px; margin-left: 5px",
            css_text: "margin: 1px 2px 1px 5px;",
            length: 4,
            items: Some(&["margin-top", "margin-right", "margin-bottom", "margin-left"]),
            values: &[
                ("margin", "1px 2px 1px 5px"),
                ("margin-left", "5px"),
                ("margin-top", "1px"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "margin: 1px; margin-top: 2px",
            css_text: "margin: 2px 1px 1px;",
            length: 4,
            items: Some(&["margin-right", "margin-bottom", "margin-left", "margin-top"]),
            values: &[
                ("margin", "2px 1px 1px"),
                ("margin-left", "1px"),
                ("margin-top", "2px"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "margin: 1px 2px 3px 4px",
            css_text: "margin: 1px 2px 3px 4px;",
            length: 4,
            items: Some(&["margin-top", "margin-right", "margin-bottom", "margin-left"]),
            values: &[
                ("margin", "1px 2px 3px 4px"),
                ("margin-left", "4px"),
                ("margin-top", "1px"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "margin-top: 1px; margin-left: 2px",
            css_text: "margin-top: 1px; margin-left: 2px;",
            length: 2,
            items: Some(&["margin-top", "margin-left"]),
            values: &[("margin", ""), ("margin-left", "2px"), ("margin-top", "1px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "margin: 1px 2px; margin-top: 3px",
            css_text: "margin: 3px 2px 1px;",
            length: 4,
            items: Some(&["margin-right", "margin-bottom", "margin-left", "margin-top"]),
            values: &[
                ("margin", "3px 2px 1px"),
                ("margin-left", "2px"),
                ("margin-top", "3px"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "margin:1px;margin-top:2px!important",
            css_text: "margin-right: 1px; margin-bottom: 1px; margin-left: 1px; margin-top: 2px !important;",
            length: 4,
            items: Some(&["margin-right", "margin-bottom", "margin-left", "margin-top"]),
            values: &[("margin", ""), ("margin-top", "2px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "margin: var(--m)",
            css_text: "margin: var(--m);",
            length: 4,
            items: Some(&["margin-top", "margin-right", "margin-bottom", "margin-left"]),
            values: &[("margin", "var(--m)")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "--m: 1px; margin: var(--m) 2px",
            css_text: "--m: 1px; margin: var(--m) 2px;",
            length: 5,
            items: Some(&[
                "--m",
                "margin-top",
                "margin-right",
                "margin-bottom",
                "margin-left",
            ]),
            values: &[("margin", "var(--m) 2px"), ("--m", "1px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "margin: calc(1px + 2%)",
            css_text: "margin: calc(2% + 1px);",
            length: 4,
            items: Some(&["margin-top", "margin-right", "margin-bottom", "margin-left"]),
            values: &[
                ("margin", "calc(2% + 1px)"),
                ("margin-left", "calc(2% + 1px)"),
                ("margin-top", "calc(2% + 1px)"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "width: calc(10px + 2%)",
            css_text: "width: calc(2% + 10px);",
            length: 1,
            items: Some(&["width"]),
            values: &[("width", "calc(2% + 10px)")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "--x:1",
            css_text: "--x: 1;",
            length: 1,
            items: Some(&["--x"]),
            values: &[("--x", "1")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "--x: a b",
            css_text: "--x: a b;",
            length: 1,
            items: Some(&["--x"]),
            values: &[("--x", "a b")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "color: red; --x: 1",
            css_text: "color: red; --x: 1;",
            length: 2,
            items: Some(&["color", "--x"]),
            values: &[("color", "red"), ("--x", "1")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "width:10px; height: 20px",
            css_text: "width: 10px; height: 20px;",
            length: 2,
            items: Some(&["width", "height"]),
            values: &[("width", "10px"), ("height", "20px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "border: 1px solid red",
            css_text: "border: 1px solid red;",
            length: 17,
            items: Some(&[
                "border-top-width",
                "border-right-width",
                "border-bottom-width",
                "border-left-width",
                "border-top-style",
                "border-right-style",
                "border-bottom-style",
                "border-left-style",
                "border-top-color",
                "border-right-color",
                "border-bottom-color",
                "border-left-color",
                "border-image-source",
                "border-image-slice",
                "border-image-width",
                "border-image-outset",
                "border-image-repeat",
            ]),
            values: &[
                ("border", "1px solid red"),
                ("border-width", "1px"),
                ("border-style", "solid"),
                ("border-color", "red"),
                ("border-left-color", "red"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "border-width: 1px 2px; border-style: solid",
            css_text: "border-width: 1px 2px; border-style: solid;",
            length: 8,
            items: Some(&[
                "border-top-width",
                "border-right-width",
                "border-bottom-width",
                "border-left-width",
                "border-top-style",
                "border-right-style",
                "border-bottom-style",
                "border-left-style",
            ]),
            values: &[
                ("border", ""),
                ("border-width", "1px 2px"),
                ("border-style", "solid"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "border: 1px solid red; border-left-color: blue",
            css_text: "border-width: 1px; border-style: solid; border-color: red red red blue; border-image: none;",
            length: 17,
            items: Some(&[
                "border-top-width",
                "border-right-width",
                "border-bottom-width",
                "border-left-width",
                "border-top-style",
                "border-right-style",
                "border-bottom-style",
                "border-left-style",
                "border-top-color",
                "border-right-color",
                "border-bottom-color",
                "border-image-source",
                "border-image-slice",
                "border-image-width",
                "border-image-outset",
                "border-image-repeat",
                "border-left-color",
            ]),
            values: &[
                ("border-width", "1px"),
                ("border-style", "solid"),
                ("border-color", "red red red blue"),
                ("border-left-color", "blue"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "inset: 1px 2px",
            css_text: "inset: 1px 2px;",
            length: 4,
            items: Some(&["top", "right", "bottom", "left"]),
            values: &[("inset", "1px 2px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "inset: 1px 2px; inset-inline-start: 3px",
            css_text: "inset: 1px 2px; inset-inline-start: 3px;",
            length: 5,
            items: Some(&["top", "right", "bottom", "left", "inset-inline-start"]),
            values: &[("inset", "1px 2px"), ("inset-inline-start", "3px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "margin-inline: 1px 2px",
            css_text: "margin-inline: 1px 2px;",
            length: 2,
            items: Some(&["margin-inline-start", "margin-inline-end"]),
            values: &[("margin-inline", "1px 2px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "padding-block: 1px 2px",
            css_text: "padding-block: 1px 2px;",
            length: 2,
            items: Some(&["padding-block-start", "padding-block-end"]),
            values: &[("padding-block", "1px 2px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "inline-size: 10px; width: 20px",
            css_text: "inline-size: 10px; width: 20px;",
            length: 2,
            items: Some(&["inline-size", "width"]),
            values: &[("width", "20px"), ("inline-size", "10px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "background-color: red; background-image: url(a.png), url(b.png)",
            css_text: "background-color: red; background-image: url(\"a.png\"), url(\"b.png\");",
            length: 2,
            items: Some(&["background-color", "background-image"]),
            values: &[
                ("background-color", "red"),
                ("background-image", "url(\"a.png\"), url(\"b.png\")"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "font-family: Arial; font-size: 12px",
            css_text: "font-family: Arial; font-size: 12px;",
            length: 2,
            items: Some(&["font-family", "font-size"]),
            values: &[("font-family", "Arial"), ("font-size", "12px")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "grid: auto-flow / 1fr 1fr",
            css_text: "grid: none / 1fr 1fr;",
            length: 6,
            items: None,
            values: &[
                ("grid", "none / 1fr 1fr"),
                ("grid-template-columns", "1fr 1fr"),
                ("grid-template-rows", "none"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "grid-template-columns: repeat(2, 1fr)",
            css_text: "grid-template-columns: repeat(2, 1fr);",
            length: 1,
            items: Some(&["grid-template-columns"]),
            values: &[("grid-template-columns", "repeat(2, 1fr)")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "grid-template-columns: 1fr 1fr; grid-template-rows: 10px",
            css_text: "grid-template-columns: 1fr 1fr; grid-template-rows: 10px;",
            length: 2,
            items: Some(&["grid-template-columns", "grid-template-rows"]),
            values: &[
                ("grid-template-columns", "1fr 1fr"),
                ("grid-template-rows", "10px"),
            ],
            priority: &[],
        },
        Case {
            context: "style",
            css: "color: rgb(1 2 3)",
            css_text: "color: rgb(1, 2, 3);",
            length: 1,
            items: Some(&["color"]),
            values: &[("color", "rgb(1, 2, 3)")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "color: RED",
            css_text: "color: red;",
            length: 1,
            items: Some(&["color"]),
            values: &[("color", "red")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "width: not-a-width",
            css_text: "",
            length: 0,
            items: Some(&[]),
            values: &[("width", "")],
            priority: &[],
        },
        Case {
            context: "style",
            css: "nonsense:1;width:calc(1px + 2%)",
            css_text: "width: calc(2% + 1px);",
            length: 1,
            items: Some(&["width"]),
            values: &[("width", "calc(2% + 1px)")],
            priority: &[],
        },
        Case {
            context: "keyframe",
            css: "opacity:0.5",
            css_text: "opacity: 0.5;",
            length: 1,
            items: Some(&["opacity"]),
            values: &[("opacity", "0.5")],
            priority: &[],
        },
        Case {
            context: "page",
            css: "color:red",
            css_text: "color: red;",
            length: 1,
            items: Some(&["color"]),
            values: &[("color", "red")],
            priority: &[],
        },
        Case {
            context: "font-face",
            css: "src:url(a.woff)",
            css_text: "src: url(\"a.woff\");",
            length: 1,
            items: Some(&["src"]),
            values: &[("src", "url(\"a.woff\")")],
            priority: &[],
        },
        Case {
            context: "font-face",
            css: "src:url(a.woff); font-weight: 700",
            css_text: "src: url(\"a.woff\"); font-weight: 700;",
            length: 2,
            items: Some(&["src", "font-weight"]),
            values: &[("src", "url(\"a.woff\")"), ("font-weight", "700")],
            priority: &[],
        },
    ];
    for case in &cases {
        let store = sand_store(case.context, case.css);
        let label = format!("{} {}", case.context, case.css);
        assert_eq!(store.css_text(), case.css_text, "{label}");
        assert_eq!(store.length(), case.length, "{label}");
        if let Some(items) = case.items {
            let actual: Vec<&str> = (0..case.length).map(|index| store.item(index)).collect();
            assert_eq!(actual, items, "{label}");
        }
        for &(name, expected) in case.values {
            assert_eq!(
                store.get_property_value(name),
                expected,
                "{label} value {name}"
            );
        }
        for &(name, expected) in case.priority {
            assert_eq!(
                store.get_property_priority(name),
                expected,
                "{label} priority {name}"
            );
        }
    }
}

#[test]
fn edits_match_chrome() {
    prefs();
    let mut store = sand_store("style", "color:red");
    assert!(store.set_property("color", "blue", ""));
    assert_eq!(store.css_text(), "color: blue;");
    assert_eq!(store.get_property_value("color"), "blue");
    assert_eq!(store.get_property_priority("color"), "");
    assert!(!store.set_property("color", "nope", ""));
    assert_eq!(store.css_text(), "color: blue;");
    assert_eq!(store.get_property_value("color"), "blue");
    assert!(store.set_property("color", "blue", "important"));
    assert_eq!(store.css_text(), "color: blue !important;");
    assert_eq!(store.get_property_priority("color"), "important");

    let mut store = sand_store("style", "margin:1px 2px;color:red");
    assert_eq!(store.remove_property("margin"), "");
    assert_eq!(store.css_text(), "color: red;");
    assert_eq!(store.length(), 1);
    assert_eq!(store.item(0), "color");

    let mut store = sand_store("style", "margin:1px 2px;color:red");
    assert_eq!(store.remove_property("margin-left"), "2px");
    assert_eq!(
        store.css_text(),
        "margin-top: 1px; margin-right: 2px; margin-bottom: 1px; color: red;"
    );
    assert_eq!(store.length(), 4);
    assert_eq!(store.item(0), "margin-top");
    assert_eq!(store.item(3), "color");

    for (text, expected_css, expected_len, expected_item) in [
        ("color:blue", "color: blue;", 1, "color"),
        ("margin:3px 4px", "margin: 3px 4px;", 4, "margin-top"),
        ("src:url(b.woff)", "", 0, ""),
    ] {
        store.set_css_text(text);
        assert_eq!(store.css_text(), expected_css, "{text}");
        assert_eq!(store.length(), expected_len, "{text}");
        assert_eq!(store.item(0), expected_item, "{text}");
    }

    let mut store = sand_store("keyframe", "opacity:0.5");
    assert!(store.set_property("opacity", "1", ""));
    assert_eq!(store.css_text(), "opacity: 1;");
    assert_eq!(store.get_property_value("opacity"), "1");

    let mut store = sand_store("page", "color:red");
    assert!(store.set_property("color", "blue", ""));
    assert_eq!(store.css_text(), "color: blue;");

    let mut store = sand_store("font-face", "src:url(a.woff)");
    assert!(store.set_property("font-weight", "700", ""));
    assert_eq!(store.css_text(), "src: url(\"a.woff\"); font-weight: 700;");
    assert_eq!(store.get_property_value("font-weight"), "700");
    assert!(!store.set_property("src", "nope", ""));
    assert_eq!(store.css_text(), "src: url(\"a.woff\"); font-weight: 700;");
    assert_eq!(store.get_property_value("src"), "url(\"a.woff\")");
    assert_eq!(store.remove_property("src"), "url(\"a.woff\")");
    assert_eq!(store.css_text(), "font-weight: 700;");
    assert_eq!(store.length(), 1);
    assert_eq!(store.item(0), "font-weight");
}

#[test]
fn inline_props_match_stylo() {
    for css in [
        "",
        "color:RED;top:0;margin:1px 2px",
        "color: red !important; --x: a b",
        "nonsense:1;width:calc(1px + 2%)",
        "grid-template-columns:repeat(2,1fr)",
    ] {
        let dom = DomHandle::new(
            &format!("<p id=t style='{css}'></p>"),
            "https://example.com/",
        );
        let node = query_selector_id(&dom, "#t");
        let expected: Vec<InlineProp> = (0..dom.inline_style_length(node))
            .map(|index| {
                let name = dom.inline_style_item(node, index);
                InlineProp {
                    value: dom.inline_style_value(node, &name),
                    important: dom.inline_style_is_important(node, &name),
                    name,
                }
            })
            .collect();
        assert_eq!(
            inline_style_props(css, &StyleLimits::default()),
            expected,
            "{css}"
        );
    }
}

#[test]
fn name_kinds_match_rule_kinds() {
    for (name, kinds) in [
        ("color", IN_STYLE_RULE | IN_PAGE_RULE),
        ("margin", IN_STYLE_RULE | IN_PAGE_RULE),
        ("transform", IN_STYLE_RULE),
        ("-webkit-transform", IN_STYLE_RULE | IN_PAGE_RULE),
        ("--x", IN_STYLE_RULE | IN_PAGE_RULE),
        ("size", IN_PAGE_RULE),
        ("src", IN_FONT_FACE_RULE),
        (
            "font-family",
            IN_STYLE_RULE | IN_PAGE_RULE | IN_FONT_FACE_RULE,
        ),
        ("line-clamp", 0),
        ("-webkit-line-clamp", IN_STYLE_RULE | IN_PAGE_RULE),
        ("mark", 0),
        ("", 0),
        ("Color ", 0),
        ("nonsense", 0),
    ] {
        assert_eq!(style_name_kinds(name), kinds, "{name}");
    }
}

#[test]
fn page_blocks_drop_transform() {
    let limits = StyleLimits::default();
    let page = parse_style_block("color:red;transform:none", RuleKind::Page, &limits);
    assert_eq!(page.value("transform"), None);
    assert_eq!(value_of(&page, "color"), "red");
    let style = parse_style_block("color:red;transform:none", RuleKind::Style, &limits);
    assert_eq!(value_of(&style, "transform"), "none");
    assert!(!property_allowed_in_rule(RuleKind::Page, "transform"));
    assert!(property_allowed_in_rule(RuleKind::Page, "color"));
    assert!(property_allowed_in_rule(RuleKind::Style, "transform"));
    let changed = with_property(&page, "color", "blue", false, &limits).expect("change");
    assert_eq!(value_of(&changed, "color"), "blue");
    assert!(with_property(&page, "color", "red", false, &limits).is_none());
    assert!(without_property(&changed, "color").is_some());
    assert!(without_property(&page, "width").is_none());
}
