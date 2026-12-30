use super::*;
use crate::test_support::query_selector_id;
use crate::DomHandle;
use crate::style::cssom::RuleStyleDeclarationStore;

fn sand_store(context: &str, css: &str) -> DeclarationStore {
    DeclarationStore::new(context, css, StyleLimits::default()).expect("context")
}

fn prefs() {
    crate::style::cssom::init_style_prefs();
}

#[test]
fn declaration_store_matches_stylo() {
    prefs();
    let cases: &[(&str, &str, &[(&str, &str, &str)])] = &[
        ("style", "color:red", &[("color", "blue", "")]),
        ("style", "color:red !important", &[("color", "blue", "")]),
        ("style", "color:red", &[("color", "blue", "important")]),
        ("style", "color:red", &[("color", "nope", "")]),
        ("style", "width:10px", &[("height", "20px", "")]),
        ("style", "margin:1px 2px", &[("margin-left", "3px", "")]),
        ("style", "margin:1px 2px", &[("margin", "3px 4px", "")]),
        ("style", "--x:1", &[("--x", "2", "")]),
        ("style", "width:10px", &[("nonsense", "1", "")]),
        ("keyframe", "opacity:0.5", &[("opacity", "1", "important")]),
        ("keyframe", "opacity:0.5", &[("opacity", "1", "")]),
        (
            "page",
            "color:red;transform:none",
            &[("transform", "none", "")],
        ),
        (
            "font-face",
            "src:url(a.woff)",
            &[("font-weight", "700", "")],
        ),
        ("font-face", "src:url(a.woff)", &[("src", "nope", "")]),
    ];
    for (context, css, edits) in cases {
        let mut stylo = RuleStyleDeclarationStore::new(context, css, "about:blank").expect("stylo");
        let mut sand = sand_store(context, css);
        for (name, value, priority) in *edits {
            assert_eq!(
                sand.set_property(name, value, priority),
                stylo.set_property(name, value, priority),
                "{context} {css}: set {name}: {value} {priority}"
            );
        }
        assert_eq!(sand.css_text(), stylo.css_text(), "{context} {css}");
        assert_eq!(sand.cascade_text(), stylo.cascade_text(), "{context} {css}");
        assert_eq!(sand.length(), stylo.length(), "{context} {css}");
        for index in 0..stylo.length() {
            assert_eq!(sand.item(index), stylo.item(index), "{context} {css}");
        }
        for (name, _, _) in *edits {
            assert_eq!(
                sand.get_property_value(name),
                stylo.get_property_value(name),
                "{context} {css}: value {name}"
            );
            assert_eq!(
                sand.get_property_priority(name),
                stylo.get_property_priority(name),
                "{context} {css}: priority {name}"
            );
            assert_eq!(
                sand.has_property(name),
                stylo.has_property(name),
                "{context} {css}: has {name}"
            );
        }
    }
}

#[test]
fn removals_and_css_text_match_stylo() {
    prefs();
    for (context, css, name) in [
        ("style", "margin:1px 2px;color:red", "margin"),
        ("style", "margin:1px 2px;color:red", "margin-left"),
        ("style", "color:red", "color"),
        ("style", "color:red", "width"),
        ("font-face", "src:url(a.woff)", "src"),
    ] {
        let mut stylo = RuleStyleDeclarationStore::new(context, css, "about:blank").expect("stylo");
        let mut sand = sand_store(context, css);
        assert_eq!(
            sand.remove_property(name),
            stylo.remove_property(name),
            "{css}: remove {name}"
        );
        assert_eq!(
            sand.css_text(),
            stylo.css_text(),
            "{css}: after remove {name}"
        );
        assert_eq!(sand.length(), stylo.length(), "{css}: after remove {name}");
        for (index, text) in [("color:blue"), ("margin:3px 4px"), ("src:url(b.woff)")]
            .into_iter()
            .enumerate()
        {
            sand.set_css_text(text);
            stylo.set_css_text(text);
            assert_eq!(sand.css_text(), stylo.css_text(), "{css}: cssText {text}");
            assert_eq!(sand.cascade_text(), stylo.cascade_text(), "{css}: {text}");
            assert_eq!(sand.length(), stylo.length(), "{css}: {text}");
            assert_eq!(sand.item(0), stylo.item(0), "{css}: {text} item {index}");
        }
    }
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
fn name_kinds_match_stylo() {
    let dom = DomHandle::new("<p></p>", "https://example.com/");
    for name in [
        "color",
        "margin",
        "transform",
        "--x",
        "src",
        "font-family",
        "line-clamp",
        "-webkit-line-clamp",
        "nonsense",
    ] {
        assert_eq!(style_name_kinds(name), dom.style_name_kinds(name), "{name}");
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
