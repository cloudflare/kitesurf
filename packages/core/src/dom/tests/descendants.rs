// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DomHandle;

const DEEP_NESTING: usize = 8_000;
// A recursive walk of DEEP_NESTING levels overflows this stack, as it did the wasm one.
const SMALL_STACK_BYTES: usize = 512 * 1024;

fn id(dom: &DomHandle, selector: &str) -> u32 {
    let found = dom.query_selector(selector).ok().unwrap_or(-1);
    u32::try_from(found).unwrap_or_else(|_| panic!("{selector} not found"))
}

#[test]
fn lists_descendants_of_a_tree_deeper_than_the_call_stack() {
    let html = format!(
        "{}leaf{}",
        "<div>".repeat(DEEP_NESTING),
        "</div>".repeat(DEEP_NESTING)
    );
    // DomHandle is not Send, so it is built on the small-stack thread too.
    let count = std::thread::Builder::new()
        .stack_size(SMALL_STACK_BYTES)
        .spawn(move || {
            let dom = DomHandle::new(&html, "https://example.test/");
            let body = id(&dom, "body");
            dom.descendants_of(body).len()
        })
        .expect("spawn walker thread")
        .join()
        .expect("walker thread");

    // Every div plus the leaf text node.
    assert_eq!(count, DEEP_NESTING + 1);
}

#[test]
fn element_walks_skip_non_elements_and_stop_at_each_edge() {
    let dom = DomHandle::new(
        "<div>start<i></i>gap<!--comment--><b></b>end</div>",
        "https://example.test/",
    );
    let parent = id(&dom, "div");
    let first = id(&dom, "i");
    let last = id(&dom, "b");
    let gap = dom.child_id_at(parent, 2) as u32;
    assert_eq!(dom.child_ids(parent).len(), 6);
    assert_eq!(dom.child_element_count(parent), 2);
    assert_eq!(dom.element_child_ids(parent), [first, last]);
    assert_eq!(dom.first_element_child_id(parent), first as i32);
    assert_eq!(dom.last_element_child_id(parent), last as i32);
    assert_eq!(dom.adjacent_element_sibling_id(first, false), -1);
    assert_eq!(dom.adjacent_element_sibling_id(first, true), last as i32);
    assert_eq!(dom.adjacent_element_sibling_id(gap, true), last as i32);
    assert_eq!(dom.adjacent_element_sibling_id(last, false), first as i32);
    assert_eq!(dom.adjacent_element_sibling_id(last, true), -1);
    assert!(dom.remove_node(first));
    assert_eq!(dom.child_element_count(parent), 1);
    assert_eq!(dom.element_child_ids(parent), [last]);
    assert_eq!(dom.adjacent_element_sibling_id(first, true), -1);
    assert_eq!(dom.adjacent_element_sibling_id(last, false), -1);
}

#[test]
fn lists_descendants_in_document_order() {
    let dom = DomHandle::new(
        "<body><p id=a><b id=b></b><i id=c></i></p><span id=d></span></body>",
        "https://example.test/",
    );
    let expected: Vec<u32> = ["#a", "#b", "#c", "#d"]
        .iter()
        .map(|s| id(&dom, s))
        .collect();
    assert_eq!(dom.descendants_of(id(&dom, "body")), expected);
}

#[test]
fn lists_custom_element_candidates_in_shadow_including_order() {
    let dom = DomHandle::new(
        "<body><x-a id=one></x-a><div id=host><x-a id=three></x-a></div>\
         <template><x-a id=tpl></x-a></template><svg><x-a id=svg></x-a></svg>\
         <x-a id=four></x-a><x-b id=other></x-b></body>",
        "https://example.test/",
    );
    let root = dom.attach_shadow(id(&dom, "#host"), "closed");
    let two = dom.create_element("x-a");
    assert!(dom.append_child_node(u32::try_from(root).expect("shadow root"), two));
    let body = id(&dom, "body");
    let [one, three, four, other] = ["#one", "#three", "#four", "#other"].map(|s| id(&dom, s));

    assert_eq!(
        dom.custom_element_candidates(body, false, "x-a", ""),
        [one, two, three, four]
    );
    assert_eq!(
        dom.custom_element_candidates(body, false, "", ""),
        [one, two, three, four, other]
    );
    assert_eq!(dom.custom_element_candidates(one, true, "", ""), [one]);
    assert!(dom.custom_element_candidates(one, false, "", "").is_empty());
}

#[test]
fn lists_built_in_elements_by_their_is_value_only_when_asked() {
    let dom = DomHandle::new(
        "<body><p id=one is=x-p></p><x-a id=two></x-a><p id=plain></p><p id=three is=x-q></p>\
         <b id=four is=x-p></b></body>",
        "https://example.test/",
    );
    let body = id(&dom, "body");
    let [one, two, three, four] = ["#one", "#two", "#three", "#four"].map(|s| id(&dom, s));

    assert_eq!(
        dom.custom_element_candidates(body, false, "", "*"),
        [one, two, three, four]
    );
    assert_eq!(dom.custom_element_candidates(body, false, "", ""), [two]);
    assert_eq!(
        dom.custom_element_candidates(body, false, "p", "x-p"),
        [one]
    );

    let created = dom.create_element("p");
    assert!(dom.set_is_value(created, "x-p"));
    assert!(dom.append_child_node(body, created));
    assert_eq!(
        dom.custom_element_candidates(body, false, "p", "x-p"),
        [one, created]
    );
    assert_eq!(dom.is_value(one).as_deref(), Some("x-p"));
    assert_eq!(dom.is_value(created).as_deref(), Some("x-p"));
    assert_eq!(dom.is_value(two), None);
}

#[test]
fn lists_custom_element_candidates_deeper_than_the_call_stack() {
    let html = format!(
        "{}<x-leaf></x-leaf>{}",
        "<div>".repeat(DEEP_NESTING),
        "</div>".repeat(DEEP_NESTING)
    );
    let count = std::thread::Builder::new()
        .stack_size(SMALL_STACK_BYTES)
        .spawn(move || {
            let dom = DomHandle::new(&html, "https://example.test/");
            dom.custom_element_candidates(id(&dom, "body"), false, "", "")
                .len()
        })
        .expect("spawn walker thread")
        .join()
        .expect("walker thread");
    assert_eq!(count, 1);
}

#[test]
fn lists_connected_resources_in_shadow_including_order() {
    let dom = DomHandle::new(
        "<body><div id=host><script id=light></script></div>\
         <template><script id=inert></script></template><link id=last></body>",
        "https://example.test/",
    );
    let host = id(&dom, "#host");
    let shadow = u32::try_from(dom.attach_shadow(host, "closed")).expect("shadow root");
    let track = dom.create_element("track");
    assert!(dom.append_child_node(shadow, track));
    let body = id(&dom, "body");
    assert_eq!(
        dom.inserted_resource_descendants(body),
        [track, 3, id(&dom, "#light"), 1, id(&dom, "#last"), 2]
    );
    let detached = dom.create_element("div");
    let script = dom.create_element("script");
    assert!(dom.append_child_node(detached, script));
    assert!(dom.inserted_resource_descendants(detached).is_empty());
}

#[test]
fn siblings_include_text_and_comments() {
    let dom = DomHandle::new("<p id=a></p>text<b id=b></b><!--c-->", "https://e.test/");
    let [a, b] = ["#a", "#b"].map(|s| id(&dom, s));
    let text = u32::try_from(dom.adjacent_sibling_id(a, true)).expect("text");
    assert_eq!(dom.text_content(text), "text");
    assert_eq!(
        dom.adjacent_sibling_id(text, true),
        i32::try_from(b).unwrap()
    );
    assert_eq!(
        dom.adjacent_sibling_id(text, false),
        i32::try_from(a).unwrap()
    );
    assert_eq!(dom.adjacent_sibling_id(a, false), -1);
    assert!(dom.adjacent_sibling_id(b, true) >= 0);
}

#[test]
fn a_template_has_one_content_node_whoever_made_it() {
    let dom = DomHandle::new(
        "<template id=t><p>a</p></template><i></i>",
        "https://e.test/",
    );
    let parsed = id(&dom, "#t");
    let contents = dom.template_contents_id(parsed).expect("contents");
    let child = dom.child_ids(contents)[0];
    assert_eq!(dom.parent_id(child), i32::try_from(contents).unwrap());
    assert_eq!(dom.template_contents_id(parsed), Some(contents));
    let markup = r#"<template id="t"><p>a</p></template>"#;
    assert_eq!(dom.outer_html(dom.deep_clone_node(parsed)), markup);

    let made = dom.create_element("template");
    let text = dom.create_text_node("b");
    assert!(dom.append_child_node(made, text));
    let contents = dom.template_contents_id(made).expect("contents");
    assert_eq!(dom.child_ids(contents), [text]);
    assert_eq!(dom.outer_html(made), "<template>b</template>");
    assert_eq!(dom.template_contents_id(id(&dom, "i")), None);

    let page = DomHandle::new("", "https://e.test/");
    let copy = page.import_subtree(&dom, parsed)[0];
    assert_eq!(page.outer_html(copy), markup);
}
