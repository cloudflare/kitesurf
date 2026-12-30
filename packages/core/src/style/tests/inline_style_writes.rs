// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::test_support::query_selector_id;
use crate::DomHandle;

fn page(body: &str) -> (DomHandle, u32) {
    let dom = DomHandle::new(body, "https://example.com/");
    let node = query_selector_id(&dom, "#t");
    (dom, node)
}

fn names(dom: &DomHandle, node: u32) -> Vec<String> {
    (0..dom.inline_style_length(node))
        .map(|index| dom.inline_style_item(node, index))
        .collect()
}

fn set(dom: &DomHandle, node: u32, name: &str, value: &str) -> bool {
    dom.set_inline_style_property(node, name, value, false)
}

fn has_style(dom: &DomHandle, node: u32, text: &str) -> bool {
    dom.outer_html(node).contains(&format!("style=\"{text}\""))
}

#[test]
fn a_write_changes_one_property_in_its_place() {
    let (dom, t) = page("<p id=t style='color:RED;top:0;margin:1px 2px'></p>");
    assert_eq!(dom.inline_style_value(t, "color"), "red");
    assert!(has_style(&dom, t, "color:RED;top:0;margin:1px 2px"));
    assert!(set(&dom, t, "color", "blue"));
    assert!(set(&dom, t, "margin-left", "3px"));
    assert_eq!(
        names(&dom, t),
        [
            "color",
            "top",
            "margin-top",
            "margin-right",
            "margin-bottom",
            "margin-left"
        ]
    );
    let text = "color: blue; top: 0px; margin: 1px 2px 1px 3px;";
    assert_eq!(dom.inline_style_text(t), text);
    assert!(has_style(&dom, t, text));
    assert_eq!(dom.inline_style_value(t, "margin"), "1px 2px 1px 3px");
}

#[test]
fn a_write_that_changes_nothing_leaves_the_attribute_alone() {
    let (dom, t) = page("<p id=t></p>");
    for (name, value) in [
        ("color", "nonsense"),
        ("nonsense", "red"),
        ("color", "red !important"),
    ] {
        assert!(!set(&dom, t, name, value), "{name}: {value}");
    }
    assert_eq!(dom.remove_inline_style_property(t, "color"), None);
    assert!(!dom.outer_html(t).contains("style"));
    assert!(set(&dom, t, "color", "red"));
    assert!(!set(&dom, t, "color", "red"));
    assert!(dom.set_inline_style_property(t, "color", "red", true));
    assert!(dom.inline_style_is_important(t, "color"));
    assert!(has_style(&dom, t, "color: red !important;"));
}

#[test]
fn removing_takes_a_shorthand_with_its_longhands() {
    let (dom, t) = page("<p id=t style='margin:1px;color:red'></p>");
    let removed = dom.remove_inline_style_property(t, "margin");
    assert_eq!(removed.as_deref(), Some("1px"));
    assert_eq!(names(&dom, t), ["color"]);
    let removed = dom.remove_inline_style_property(t, "color");
    assert_eq!(removed.as_deref(), Some("red"));
    assert!(has_style(&dom, t, ""));
}

#[test]
fn the_whole_text_keeps_what_is_valid_and_attribute_writes_replace_it() {
    let (dom, t) = page("<p id=t></p>");
    assert!(dom.set_inline_style_text(t, "color: red; nonsense: 1; --x: a b; top: 1px"));
    assert_eq!(dom.inline_style_text(t), "color: red; --x: a b; top: 1px;");
    assert_eq!(dom.inline_style_value(t, "--x"), "a b");
    assert!(dom.set_attribute(t, "style", "left:2px"));
    assert_eq!(names(&dom, t), ["left"]);
    assert!(dom.remove_attribute(t, "style"));
    assert_eq!(dom.inline_style_length(t), 0);
}

#[test]
fn a_write_reaches_the_computed_style() {
    let (dom, t) = page("<style>#t[style*='10px']{color:rgb(1,2,3)}</style><p id=t>x</p>");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let computed = |name: &str| dom.computed_style_value(t, name);
    assert!(set(&dom, t, "width", "20px"));
    dom.resolve_layout();
    assert_eq!(computed("width").as_deref(), Some("20px"));
    assert!(set(&dom, t, "width", "10px"));
    dom.resolve_layout();
    assert_eq!(computed("color").as_deref(), Some("rgb(1, 2, 3)"));
    assert!(set(&dom, t, "width", "30px"));
    dom.resolve_layout();
    assert_ne!(computed("color").as_deref(), Some("rgb(1, 2, 3)"));
}

#[test]
fn svg_shapes_take_their_geometry_from_a_write() {
    let (dom, t) = page("<svg><circle id=t style='r:4px'></circle></svg>");
    assert!(set(&dom, t, "cx", "5px"));
    assert_eq!(dom.inline_style_value(t, "r"), "4px");
    assert!(has_style(&dom, t, "r: 4px; cx: 5px;"));
}

#[test]
fn names_are_told_apart_by_where_they_are_properties() {
    let (dom, _) = page("<p id=t></p>");
    // A page rule keeps every property of a style rule.
    for (name, kinds) in [
        ("color", 1 | 2),
        ("-webkit-transform", 1 | 2),
        ("size", 2),
        ("font-family", 1 | 2 | 4),
        ("src", 4),
        ("mark", 0),
        ("", 0),
        ("Color ", 0),
    ] {
        assert_eq!(dom.style_name_kinds(name), kinds, "{name}");
    }
}

#[test]
fn a_write_keeps_the_old_text_and_a_clone_apart() {
    let (dom, t) = page("<p id=t style='color:red'>x</p>");
    let old = dom.inline_style_text(t);
    assert!(set(&dom, t, "color", "blue"));
    assert_eq!(old, "color: red;");
    assert_eq!(dom.inline_style_text(t), "color: blue;");
    let copy = dom.deep_clone_node(t);
    assert!(set(&dom, t, "color", "green"));
    assert_eq!(dom.inline_style_text(t), "color: green;");
    assert_eq!(dom.inline_style_text(copy), "color: blue;");
    assert!(has_style(&dom, copy, "color: blue;"));
}

#[test]
fn custom_properties_keep_their_case_and_text() {
    let (dom, t) = page("<p id=t style='--Foo: A b'></p>");
    assert!(set(&dom, t, "--Bar", "X y"));
    assert_eq!(dom.inline_style_value(t, "--Foo"), "A b");
    assert_eq!(dom.inline_style_value(t, "--Bar"), "X y");
    assert!(has_style(&dom, t, "--Foo: A b; --Bar: X y;"));
}
