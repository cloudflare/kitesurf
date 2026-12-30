// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A script can edit the rules of a `<link>` sheet. The page hands them over with the first edit,
//! and from then on the cascade follows each edit as it does for a `<style>`.

use crate::test_support::query_selector_id;
use crate::DomHandle;

const FIRST: &str = "p { color: rgb(1, 1, 1) }";
const SECOND: &str = "p { color: rgb(2, 2, 2) }";
const THIRD: &str = "p { color: rgb(3, 3, 3) }";

fn page(attributes: &str, css: &str) -> (DomHandle, u32) {
    let html = format!(
        "<!DOCTYPE html><html><head><link rel=stylesheet href=/css/a.css {attributes}></head>\
         <body><p>text</p></body></html>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    assert!(dom.deliver_resource(1, css.as_bytes().to_vec()));
    dom.resolve_layout();
    let link = query_selector_id(&dom, "link");
    (dom, link)
}

fn value(dom: &DomHandle, property: &str) -> String {
    dom.resolve_layout();
    let paragraph = query_selector_id(dom, "p");
    let value = dom.computed_style_value(paragraph, property);
    value.unwrap_or_default()
}

fn set(dom: &DomHandle, link: u32, rules: &[&str]) {
    let rules = rules.iter().map(|&rule| rule.to_owned()).collect();
    assert!(dom.set_linked_rules(link, rules));
}

fn splice(dom: &DomHandle, link: u32, at: (u32, u32), rule: Option<&str>) -> bool {
    dom.splice_linked_rule(link, at.0, at.1, rule.map(str::to_owned))
}

fn epoch(dom: &DomHandle) -> u32 {
    dom.doc_for_test().borrow().style_epoch()
}

#[test]
fn an_attribute_that_keeps_its_value_does_not_load_the_sheet_again() {
    let (dom, link) = page("", FIRST);
    let load = dom.linked_sheet_load(link);
    assert!(dom.set_attribute(link, "rel", "stylesheet"));
    assert!(dom.set_attribute(link, "href", "/css/a.css"));
    assert!(!dom.has_pending_critical_resources());
    assert_eq!(dom.linked_sheet_load(link), load);
    assert_eq!(value(&dom, "color"), "rgb(1, 1, 1)");

    assert!(dom.set_attribute(link, "href", "/css/b.css"));
    assert!(dom.has_pending_critical_resources());
}

#[test]
fn edits_reach_the_cascade_and_later_ones_keep_the_layout() {
    let (dom, link) = page("", FIRST);
    assert!(!splice(&dom, link, (1, 0), Some(SECOND)), "no rules yet");
    set(&dom, link, &[FIRST, SECOND]);
    assert_eq!(value(&dom, "color"), "rgb(2, 2, 2)");

    let before = epoch(&dom);
    assert!(splice(&dom, link, (2, 0), Some(THIRD)));
    assert_eq!(value(&dom, "color"), "rgb(3, 3, 3)");
    assert!(splice(&dom, link, (2, 1), None));
    assert_eq!(value(&dom, "color"), "rgb(2, 2, 2)");
    assert!(splice(
        &dom,
        link,
        (1, 1),
        Some("p { color: rgb(4, 4, 4) }")
    ));
    assert_eq!(value(&dom, "color"), "rgb(4, 4, 4)");
    assert_eq!(epoch(&dom), before);
    assert!(!splice(&dom, link, (2, 1), None), "there are two rules");
}

#[test]
fn urls_keep_the_base_of_the_sheet() {
    let (dom, link) = page("", FIRST);
    let image = "p { background-image: url(a.png) }";
    set(&dom, link, &[image]);
    let expected = "https://test.example/css/a.png";
    let shown = value(&dom, "background-image");
    assert!(shown.contains(expected), "{shown}");
    assert!(splice(
        &dom,
        link,
        (0, 1),
        Some("p { background-image: url(b.png) }")
    ));
    let shown = value(&dom, "background-image");
    assert!(shown.contains("https://test.example/css/b.png"), "{shown}");
}

#[test]
fn a_disabled_sheet_stays_disabled_through_edits() {
    let (dom, link) = page("", FIRST);
    assert!(dom.set_style_sheet_disabled(link, true));
    assert_eq!(value(&dom, "color"), "rgb(0, 0, 0)");
    set(&dom, link, &[FIRST, SECOND]);
    assert_eq!(dom.style_sheet_disabled(link), Some(true));
    assert_eq!(value(&dom, "color"), "rgb(0, 0, 0)");
    assert!(splice(&dom, link, (2, 0), Some(THIRD)));
    assert_eq!(value(&dom, "color"), "rgb(0, 0, 0)");
    assert!(dom.set_style_sheet_disabled(link, false));
    assert_eq!(value(&dom, "color"), "rgb(3, 3, 3)");
}

#[test]
fn a_new_media_attribute_keeps_the_edits() {
    let (dom, link) = page("media=print", FIRST);
    let load = dom.linked_sheet_load(link);
    set(&dom, link, &[SECOND]);
    assert_eq!(value(&dom, "color"), "rgb(0, 0, 0)");
    dom.set_attribute(link, "media", "all");
    assert_eq!(value(&dom, "color"), "rgb(2, 2, 2)");
    assert_eq!(dom.linked_sheet_load(link), load);
}

#[test]
fn a_new_load_drops_the_edits() {
    let (dom, link) = page("", FIRST);
    let load = dom.linked_sheet_load(link);
    assert_ne!(load, 0);
    set(&dom, link, &[SECOND]);
    dom.set_attribute(link, "href", "/css/b.css");
    assert_eq!(dom.linked_sheet_load(link), 0);
    assert!(!dom.set_linked_rules(link, vec![SECOND.to_owned()]));
    assert!(dom.deliver_resource(2, THIRD.as_bytes().to_vec()));
    assert_eq!(value(&dom, "color"), "rgb(3, 3, 3)");
    assert_ne!(dom.linked_sheet_load(link), load);
    assert!(!splice(&dom, link, (0, 1), None));
    assert!(dom.remove_node(link));
    assert_eq!(value(&dom, "color"), "rgb(0, 0, 0)");
}

#[test]
fn a_style_element_takes_splices_and_drops_them_when_its_text_changes() {
    let html = "<!DOCTYPE html><html><head><style id=s>p { color: rgb(1, 1, 1) }</style></head>\
         <body><p>text</p></body></html>";
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let style = query_selector_id(&dom, "style");
    assert_eq!(value(&dom, "color"), "rgb(1, 1, 1)");
    let rules = vec!["p { color: rgb(2, 2, 2) }".to_owned()];
    assert!(dom.set_linked_rules(style, rules));
    assert_eq!(value(&dom, "color"), "rgb(2, 2, 2)");
    assert!(dom.splice_linked_rule(style, 1, 0, Some("p { color: rgb(3, 3, 3) }".to_owned())));
    assert_eq!(value(&dom, "color"), "rgb(3, 3, 3)");
    assert_eq!(dom.text_content(style), "p { color: rgb(1, 1, 1) }");
    // Writing the same text keeps the edits; other text replaces them.
    assert!(dom.set_node_text(style, "p { color: rgb(1, 1, 1) }"));
    assert_eq!(value(&dom, "color"), "rgb(3, 3, 3)");
    assert!(dom.set_node_text(style, "p { color: rgb(4, 4, 4) }"));
    assert_eq!(value(&dom, "color"), "rgb(4, 4, 4)");
    assert!(!dom.splice_linked_rule(style, 0, 1, None));
}

#[test]
fn an_edit_leaves_an_imported_sheet_alone() {
    let import = "@import url(b.css);";
    let (dom, link) = page("", &format!("{import} {FIRST}"));
    assert!(dom.deliver_resource(2, b"p { margin-left: 7px }".to_vec()));
    assert_eq!(value(&dom, "margin-left"), "7px");
    set(&dom, link, &[import, SECOND]);
    assert_eq!(value(&dom, "color"), "rgb(2, 2, 2)");
    assert!(splice(&dom, link, (1, 1), Some(THIRD)));
    assert_eq!(value(&dom, "color"), "rgb(3, 3, 3)");
    assert_eq!(value(&dom, "margin-left"), "7px");
}
