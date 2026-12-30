// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which sheets of a page apply when some have titles, are alternates or are disabled. Theme
//! switchers link one sheet per theme and enable one of them.

use crate::test_support::query_selector_id;
use crate::{DomHandle, DomParse};

const RED: &str = "rgb(255, 0, 0)";
const LIME: &str = "rgb(0, 255, 0)";
const BLUE: &str = "rgb(0, 0, 255)";
const BLACK: &str = "rgb(0, 0, 0)";

fn open(head: &str) -> DomHandle {
    let html = format!("<!DOCTYPE html><html><head>{head}</head><body><p>text</p></body></html>");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom
}

fn open_with_default_style(head: &str, default_style: &str) -> DomHandle {
    let html = format!("<!DOCTYPE html><html><head>{head}</head><body><p>text</p></body></html>");
    let mut parse = DomParse::new("https://test.example/", false, false, Some(800), Some(600));
    parse.set_default_style(default_style);
    parse.feed(html.as_bytes());
    parse.finish()
}

fn deliver(dom: &DomHandle, request: u32, color: &str) {
    let css = format!("p {{ color: {color} }}");
    assert!(dom.deliver_resource(request, css.into_bytes()));
}

fn color(dom: &DomHandle) -> String {
    dom.resolve_layout();
    let paragraph = query_selector_id(dom, "p");
    let color = dom.computed_style_value(paragraph, "color");
    color.unwrap_or_default()
}

fn state(dom: &DomHandle, selector: &str) -> Option<bool> {
    dom.style_sheet_disabled(query_selector_id(dom, selector))
}

#[test]
fn the_first_title_names_the_set_that_applies() {
    let dom = open(
        "<style title=a>p { color: red }</style><style title=b>p { color: lime }</style>\
         <style>p { margin: 1px }</style><style title=a id=last>p { top: 1px }</style>",
    );
    assert_eq!(color(&dom), RED);
    assert_eq!(state(&dom, "style[title=b]"), Some(true));
    assert_eq!(state(&dom, "style:not([title])"), Some(false));
    assert_eq!(state(&dom, "#last"), Some(false));

    // A set keeps its place when a sheet of another one comes to stand in front.
    // The page would change its look with every insertion otherwise.
    let style = dom.create_element("style");
    dom.set_attribute(style, "title", "c");
    dom.set_node_text(style, "p { color: blue !important }");
    let first = query_selector_id(&dom, "style");
    assert!(dom.insert_before_node(query_selector_id(&dom, "head"), style, first));
    assert_eq!(color(&dom), RED);
    assert_eq!(dom.style_sheet_disabled(style), Some(true));
}

#[test]
fn a_link_in_front_of_a_style_element_names_the_set_before_it_loads() {
    let dom =
        open("<link rel=stylesheet title=a href=a.css><style title=b>p { color: lime }</style>");
    deliver(&dom, 1, "red");
    assert_eq!(color(&dom), RED);
    assert_eq!(state(&dom, "style"), Some(true));
}

#[test]
fn an_alternate_sheet_waits_for_a_script() {
    let dom = open(
        "<style>p { color: lime }</style>\
         <link rel='alternate stylesheet' title=dark href=dark.css>",
    );
    assert!(
        !dom.has_pending_critical_resources(),
        "nothing waits for it"
    );
    deliver(&dom, 1, "red");
    assert_eq!(color(&dom), LIME);
    let link = query_selector_id(&dom, "link");
    assert_eq!(dom.style_sheet_disabled(link), Some(true));
    assert!(dom.set_style_sheet_disabled(link, false));
    assert_eq!(color(&dom), RED);
}

#[test]
fn a_script_switches_alternates_with_the_disabled_attribute() {
    let dom = open(
        "<link rel=stylesheet title=light href=light.css>\
         <link rel='alternate stylesheet' title=dark id=dark href=dark.css>",
    );
    deliver(&dom, 1, "red");
    deliver(&dom, 2, "blue");
    assert_eq!(color(&dom), RED);

    let light = query_selector_id(&dom, "link");
    let dark = query_selector_id(&dom, "#dark");
    for link in [light, dark] {
        dom.set_attribute(link, "disabled", "");
    }
    assert_eq!(color(&dom), BLACK);
    assert_eq!(dom.style_sheet_disabled(dark), None, "it has no sheet");
    dom.remove_attribute(dark, "disabled");
    deliver(&dom, 3, "blue");
    assert_eq!(color(&dom), BLUE);
    assert_eq!(dom.style_sheet_disabled(dark), Some(false));
}

#[test]
fn removing_another_attribute_does_not_enable_an_alternate() {
    let dom = open("<link id=x rel='alternate stylesheet' disabled title=dark href=dark.css>");
    let link = query_selector_id(&dom, "link");
    dom.remove_attribute(link, "id");
    dom.set_attribute(link, "rel", "alternate stylesheet nofollow");
    assert_eq!(color(&dom), BLACK);
    dom.remove_attribute(link, "disabled");
    deliver(&dom, 1, "red");
    assert_eq!(color(&dom), RED);
}

#[test]
fn an_alternate_that_becomes_a_plain_stylesheet_applies() {
    let dom = open("<link rel='alternate stylesheet' title=dark href=dark.css>");
    deliver(&dom, 1, "red");
    assert_eq!(color(&dom), BLACK);
    let link = query_selector_id(&dom, "link");
    dom.set_attribute(link, "rel", "stylesheet");
    deliver(&dom, 2, "red");
    assert_eq!(color(&dom), RED);
    dom.set_attribute(link, "rel", "alternate stylesheet");
    deliver(&dom, 3, "red");
    assert_eq!(color(&dom), RED, "its set is the preferred one now");
}

#[test]
fn an_unused_sheet_brings_no_imports() {
    let dom = open("<link rel='alternate stylesheet' title=dark href=dark.css>");
    let css = b"@import url(more.css);".to_vec();
    assert!(dom.deliver_resource(1, css));
    assert!(!dom.deliver_resource(2, b"p { color: red }".to_vec()));
    assert_eq!(color(&dom), BLACK);
}

#[test]
fn an_import_of_a_sheet_in_a_shadow_tree_stays_in_that_tree() {
    let dom = open("<style>p { color: red }</style>");
    let p = query_selector_id(&dom, "p");
    let shadow = dom.attach_shadow(p, "open") as u32;
    let inner = dom.create_element("p");
    assert!(dom.append_child_node(shadow, inner));
    let link = dom.create_element("link");
    dom.set_attribute(link, "rel", "stylesheet");
    dom.set_attribute(link, "href", "shadow.css");
    assert!(dom.append_child_node(shadow, link));
    assert!(dom.deliver_resource(1, b"@import url(more.css);".to_vec()));
    let more = b"p { color: lime !important }".to_vec();
    assert!(dom.deliver_resource(2, more));
    assert_eq!(color(&dom), RED);
    assert_eq!(
        dom.computed_style_value(inner, "color").as_deref(),
        Some(LIME)
    );
}

#[test]
fn a_sheet_in_a_shadow_tree_can_be_disabled_and_ignores_titles() {
    let dom = open("<style title=a>p { color: red }</style>");
    let host = query_selector_id(&dom, "p");
    let shadow = dom.attach_shadow(host, "open") as u32;
    let style = dom.create_element("style");
    dom.set_attribute(style, "title", "b");
    dom.set_node_text(style, "b { color: lime }");
    let inner = dom.create_element("b");
    assert!(dom.append_child_node(shadow, style));
    assert!(dom.append_child_node(shadow, inner));
    let color = || {
        dom.resolve_layout();
        dom.computed_style_value(inner, "color").unwrap_or_default()
    };
    assert_eq!(color(), LIME);
    assert_eq!(dom.style_sheet_disabled(style), Some(false));
    assert!(dom.set_style_sheet_disabled(style, true));
    assert_eq!(dom.style_sheet_disabled(style), Some(true));
    assert_eq!(color(), RED);
    assert!(dom.set_style_sheet_disabled(style, false));
    assert_eq!(color(), LIME);
}

#[test]
fn meta_default_style_selects_alternate_link_as_critical() {
    let dom = open(
        "<meta http-equiv='default-style' content='dark'>\
         <link id=light rel=stylesheet title=light href=light.css>\
         <link id=dark rel='alternate stylesheet' title=dark href=dark.css>",
    );
    assert!(dom.has_pending_critical_resources());
    deliver(&dom, 1, "red");
    deliver(&dom, 2, "lime");
    assert_eq!(color(&dom), LIME);
    assert_eq!(state(&dom, "#light"), Some(true));
    assert_eq!(state(&dom, "#dark"), Some(false));
}

#[test]
fn http_default_style_header_selects_set_and_meta_overrides_it() {
    let dom = open_with_default_style(
        "<link id=light rel=stylesheet title=light href=light.css>\
         <link id=dark rel='alternate stylesheet' title=dark href=dark.css>",
        "dark",
    );
    assert!(dom.has_pending_critical_resources());
    deliver(&dom, 1, "red");
    deliver(&dom, 2, "blue");
    assert_eq!(color(&dom), BLUE);
    assert_eq!(state(&dom, "#light"), Some(true));
    assert_eq!(state(&dom, "#dark"), Some(false));

    let with_meta = open_with_default_style(
        "<meta http-equiv='default-style' content='light'>\
         <style id=light title=light>p { color: red }</style>\
         <style id=dark title=dark>p { color: blue }</style>",
        "dark",
    );
    assert_eq!(color(&with_meta), RED);
    assert_eq!(state(&with_meta, "#light"), Some(false));
    assert_eq!(state(&with_meta, "#dark"), Some(true));
}

#[test]
fn dynamically_inserted_meta_default_style_switches_loaded_sheets() {
    let dom = open(
        "<link id=light rel=stylesheet title=light href=light.css>\
         <link id=dark rel='alternate stylesheet' title=dark href=dark.css>",
    );
    deliver(&dom, 1, "red");
    deliver(&dom, 2, "lime");
    assert_eq!(color(&dom), RED);

    let meta = dom.create_element("meta");
    dom.set_attribute(meta, "http-equiv", "default-style");
    dom.set_attribute(meta, "content", "dark");
    assert!(dom.append_child_node(query_selector_id(&dom, "head"), meta));
    assert_eq!(color(&dom), LIME);
    assert_eq!(state(&dom, "#light"), Some(true));
    assert_eq!(state(&dom, "#dark"), Some(false));

    // Inserting a subtree with multiple pragmas applies them in tree order.
    let wrapper = dom.create_element("div");
    let first = dom.create_element("meta");
    dom.set_attribute(first, "http-equiv", "default-style");
    dom.set_attribute(first, "content", "dark");
    let second = dom.create_element("meta");
    dom.set_attribute(second, "http-equiv", "default-style");
    dom.set_attribute(second, "content", "light");
    assert!(dom.append_child_node(wrapper, first));
    assert!(dom.append_child_node(wrapper, second));
    assert!(dom.append_child_node(query_selector_id(&dom, "body"), wrapper));
    assert_eq!(color(&dom), RED);
    assert_eq!(state(&dom, "#light"), Some(false));
    assert_eq!(state(&dom, "#dark"), Some(true));
}
