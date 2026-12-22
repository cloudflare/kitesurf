// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `:target` follows the document URL's fragment, and attribute selectors keep SVG's case
//! while matching HTML case-insensitively.

use crate::DomHandle;

const PAGE: &str = "https://example.test/page";

fn element(dom: &DomHandle, selector: &str) -> u32 {
    u32::try_from(dom.query_selector(selector).expect("query parses")).expect("element")
}

fn matches(dom: &DomHandle, node: u32, selector: &str) -> bool {
    dom.matches_in_subtree(node, selector)
        .expect("selector parses")
}

fn target_ids(dom: &DomHandle) -> Vec<i32> {
    dom.query_selector_all(":target").expect("query parses")
}

#[test]
fn the_initial_fragment_targets_the_matching_element() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html><body><div id="target"></div><div id="other"></div></body></html>"#,
        "https://example.test/page#target",
    );
    let target = element(&dom, "#target");
    let other = element(&dom, "#other");

    assert!(matches(&dom, target, ":target"));
    assert!(!matches(&dom, other, ":target"));
    assert_eq!(target_ids(&dom), vec![i32::try_from(target).unwrap()]);

    // A detached element with the same id is not in the document tree, so it is not the target.
    let detached = dom.create_element("div");
    assert!(dom.set_attribute(detached, "id", "target"));
    assert!(!matches(&dom, detached, ":target"));
    assert_eq!(target_ids(&dom), vec![i32::try_from(target).unwrap()]);
}

#[test]
fn a_named_anchor_is_the_target_when_no_id_matches() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html><body><a name="anchor"></a><div id="other"></div></body></html>"#,
        "https://example.test/page#anchor",
    );
    let anchor = element(&dom, "a");

    assert!(matches(&dom, anchor, ":target"));
    assert_eq!(target_ids(&dom), vec![i32::try_from(anchor).unwrap()]);
}

#[test]
fn set_url_moves_and_clears_the_target() {
    let mut dom = DomHandle::new(
        r#"<!DOCTYPE html><html><body><div id="target"></div><div id="second"></div></body></html>"#,
        "https://example.test/page#target",
    );
    let first = element(&dom, "#target");
    let second = element(&dom, "#second");

    assert!(dom.set_url("https://example.test/page#second"));
    assert!(!matches(&dom, first, ":target"));
    assert!(matches(&dom, second, ":target"));
    assert_eq!(target_ids(&dom), vec![i32::try_from(second).unwrap()]);

    assert!(dom.set_url(PAGE));
    assert!(!matches(&dom, second, ":target"));
    assert!(target_ids(&dom).is_empty());
}

#[test]
fn a_history_url_moves_the_base_but_not_the_target() {
    let mut dom = DomHandle::new(
        r#"<!DOCTYPE html><html><body><div id="target"></div><div id="second"></div></body></html>"#,
        "https://example.test/page#target",
    );
    let first = element(&dom, "#target");
    let second = element(&dom, "#second");
    let pushed = "https://example.test/deep/page#second";

    assert!(dom.set_history_url(pushed));
    assert_eq!(target_ids(&dom), vec![i32::try_from(first).unwrap()]);
    assert_eq!(dom.base_url(), pushed);
    assert_eq!(dom.document_base_url(), pushed);

    assert!(dom.set_url(pushed));
    assert_eq!(target_ids(&dom), vec![i32::try_from(second).unwrap()]);
}

#[test]
fn a_url_that_cannot_be_a_base_still_names_the_target() {
    let mut dom = DomHandle::new(
        r#"<!DOCTYPE html><html><body><div id="target"></div><div id="second"></div></body></html>"#,
        "data:text/html,page#target",
    );
    let first = element(&dom, "#target");
    let second = element(&dom, "#second");
    assert_eq!(target_ids(&dom), vec![i32::try_from(first).unwrap()]);

    assert!(dom.set_url("data:text/html,page#second"));
    assert_eq!(target_ids(&dom), vec![i32::try_from(second).unwrap()]);
    assert!(dom.set_url("data:text/html,page"));
    assert!(target_ids(&dom).is_empty());
}

#[test]
fn set_url_keeps_the_base_href_base() {
    let mut dom = DomHandle::new(
        r#"<!DOCTYPE html><head><base href="/b/"></head><body><div id="target"></div></body></html>"#,
        "https://example.test/a/page#target",
    );
    assert!(dom.set_url("https://other.test/c/page#target"));
    assert_eq!(dom.base_url(), "https://other.test/c/page#target");
    assert_eq!(dom.document_base_url(), "https://other.test/b/");
    assert!(matches(&dom, element(&dom, "#target"), ":target"));
}

#[test]
fn inserting_an_earlier_match_or_changing_an_id_moves_the_target() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html><body><div id="target"></div></body></html>"#,
        "https://example.test/page#target",
    );
    let body = element(&dom, "body");
    let original = element(&dom, "#target");

    let earlier = dom.create_element("div");
    assert!(dom.set_attribute(earlier, "id", "target"));
    assert!(dom.insert_before_node(body, earlier, original));
    assert_eq!(target_ids(&dom), vec![i32::try_from(earlier).unwrap()]);
    assert!(!matches(&dom, original, ":target"));

    // Renaming the earlier element releases the target back to the original.
    assert!(dom.set_attribute(earlier, "id", "renamed"));
    assert_eq!(target_ids(&dom), vec![i32::try_from(original).unwrap()]);
    assert!(matches(&dom, original, ":target"));
}

#[test]
fn a_match_that_arrives_or_leaves_with_its_parent_moves_the_target() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html><body><div id="list"></div></body></html>"#,
        "https://example.test/page#target",
    );
    let list = element(&dom, "#list");
    let row = dom.create_element("div");
    let link = dom.create_element("span");
    assert!(dom.set_attribute(link, "id", "target"));
    assert!(dom.append_child_node(row, link));
    assert!(target_ids(&dom).is_empty());

    assert!(dom.append_child_node(list, row));
    assert_eq!(target_ids(&dom), vec![i32::try_from(link).unwrap()]);

    assert!(dom.remove_node(row));
    assert!(target_ids(&dom).is_empty());
    assert!(!matches(&dom, link, ":target"));
}

#[test]
fn attribute_selectors_keep_svg_case_but_lower_html_case() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html><body><div id="html" viewBox="1"></div><svg id="svg" viewBox="2"></svg></body></html>"#,
        PAGE,
    );
    let html = element(&dom, "#html");
    let svg = element(&dom, "#svg");

    let mut mixed_case: Vec<u32> = dom
        .query_selector_all("[viewBox]")
        .expect("query parses")
        .into_iter()
        .map(|id| u32::try_from(id).unwrap())
        .collect();
    mixed_case.sort_unstable();
    let mut both = vec![html, svg];
    both.sort_unstable();
    assert_eq!(mixed_case, both, "[viewBox] matches both HTML and SVG");
    assert!(matches(&dom, html, "[viewBox]"));
    assert!(matches(&dom, svg, "[viewBox]"));

    // Lowercase only matches the HTML element: the SVG attribute keeps its case.
    assert_eq!(
        dom.query_selector_all("[viewbox]").expect("query parses"),
        vec![i32::try_from(html).unwrap()]
    );
    assert!(!matches(&dom, svg, "[viewbox]"));
}

#[test]
fn deep_clone_clears_url_target_state() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html><body><div id="root"><div id="target"></div></div></body></html>"#,
        "https://example.test/page#target",
    );
    let root = element(&dom, "#root");
    let target = element(&dom, "#target");
    assert!(matches(&dom, target, ":target"));

    let clone = dom.deep_clone_node(root);
    assert!(
        dom.query_selector_all_in_subtree(clone, ":target")
            .expect("query parses")
            .is_empty(),
        "detached clone must not inherit :target"
    );
}
