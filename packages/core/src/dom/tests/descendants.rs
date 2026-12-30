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
fn siblings_are_read_without_listing_them() {
    let dom = DomHandle::new(
        "<div>start<i></i><!--comment--><b></b></div>",
        "https://example.test/",
    );
    let parent = id(&dom, "div");
    let children = dom.child_ids(parent);
    let [text, first, comment, last] = children[..] else {
        panic!("four children expected");
    };
    assert_eq!(dom.last_child_id(parent), last as i32);
    assert_eq!(dom.last_child_id(last), -1);
    for (index, &child) in children.iter().enumerate() {
        assert_eq!(dom.child_index(child), index as i32);
    }
    assert_eq!(dom.adjacent_sibling_id(first, false), text as i32);
    assert_eq!(dom.adjacent_sibling_id(first, true), comment as i32);
    assert_eq!(dom.adjacent_sibling_id(text, false), -1);
    assert_eq!(dom.adjacent_sibling_id(last, true), -1);
    assert_eq!(dom.element_child_id_at(parent, 1), last as i32);
    assert_eq!(dom.element_child_id_at(parent, 2), -1);
    assert!(dom.remove_node(last));
    assert_eq!(dom.last_child_id(parent), comment as i32);
    assert_eq!(dom.child_index(last), -1);
}

#[test]
fn an_ancestor_is_found_at_any_depth() {
    let html = format!(
        "{}<b></b>{}",
        "<div>".repeat(DEEP_NESTING),
        "</div>".repeat(DEEP_NESTING)
    );
    let dom = DomHandle::new(&html, "https://example.test/");
    let (outer, inner) = (id(&dom, "div"), id(&dom, "b"));
    assert!(dom.is_inclusive_ancestor(outer, inner));
    assert!(dom.is_inclusive_ancestor(dom.document_node_id(), inner));
    assert!(!dom.is_inclusive_ancestor(inner, outer));
}

#[test]
fn a_subtree_tells_whether_it_has_names_or_resources() {
    const NAMES: u32 = 1;
    const RESOURCES: u32 = 2;
    let dom = DomHandle::new(
        "<body><p><i></i>text</p><ul><li id=a></li></ul><dl><dd><link></dd></dl>\
         <ol id><template></template></ol><em></em><svg><script></script></svg></body>",
        "https://example.test/",
    );
    let content = |selector: &str| dom.subtree_content(id(&dom, selector), false);
    assert_eq!(content("p"), 0);
    assert_eq!(content("ul"), NAMES);
    assert_eq!(content("dl"), RESOURCES);
    // A selector finds what is in a template's contents, so a template always counts.
    // An empty id is none.
    assert_eq!(content("ol"), NAMES);
    assert_eq!(content("svg"), RESOURCES);
    assert_eq!(content("body"), NAMES | RESOURCES);

    let shadow = u32::try_from(dom.attach_shadow(id(&dom, "p"), "open")).expect("shadow root");
    assert!(dom.append_child_node(shadow, dom.create_element("iframe")));
    assert_eq!(content("p"), RESOURCES);

    let list = id(&dom, "ul");
    assert_eq!(dom.subtree_content(list, true), NAMES);
    assert!(dom.remove_node(list));
    assert_eq!(dom.subtree_content(list, true), 0);
    assert_eq!(dom.subtree_content(list, false), NAMES);
    let detached = dom.create_element("script");
    assert_eq!(dom.subtree_content(detached, true), RESOURCES);
}

#[test]
fn a_change_affects_the_slots_of_the_nearest_shadow_root() {
    let dom = DomHandle::new("<div></div><p><b></b></p>", "https://example.test/");
    let (host, outside) = (id(&dom, "div"), id(&dom, "b"));
    assert_eq!(dom.affected_shadow_root_id(host), -1);
    let shadow = dom.attach_shadow(host, "open");
    let root = u32::try_from(shadow).expect("shadow root");
    let (section, inner) = (dom.create_element("section"), dom.create_element("i"));
    assert!(dom.append_child_node(root, section));
    assert!(dom.append_child_node(section, inner));
    for affected in [host, root, section, inner] {
        assert_eq!(dom.affected_shadow_root_id(affected), shadow);
    }
    assert_eq!(dom.affected_shadow_root_id(outside), -1);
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

fn clone_subtree_parts(dom: &DomHandle, node: u32) -> (u32, u32) {
    let packed = dom.clone_subtree(node) as u64;
    (
        u32::try_from(packed >> 8).expect("clone id"),
        u32::try_from(packed & 255).expect("clone flags"),
    )
}

#[test]
fn clone_subtree_packs_id_and_subtree_flags() {
    let leaf = DomHandle::new("<span id=s></span>", "https://example.test/");
    let (clone_id, flags) = clone_subtree_parts(&leaf, id(&leaf, "#s"));
    assert!(clone_id > 0);
    assert_eq!(flags, 0);

    let row = DomHandle::new(
        "<table><tr id=r><td> </td></tr></table>",
        "https://example.test/",
    );
    assert_eq!(clone_subtree_parts(&row, id(&row, "#r")).1, 1);

    let comment = DomHandle::new("", "https://example.test/");
    let comment_id = comment.create_comment(" hi ");
    let (comment_clone, flags) = clone_subtree_parts(&comment, comment_id);
    assert!(comment_clone > 0);
    assert_eq!(flags, 2);

    let comment_in_div = DomHandle::new("<div id=d><!-- hi --></div>", "https://example.test/");
    let (div_clone, flags) = clone_subtree_parts(&comment_in_div, id(&comment_in_div, "#d"));
    assert_eq!(flags, 3);
    let cloned_comment = comment_in_div.child_ids(div_clone)[0];
    assert_eq!(
        comment_in_div.get_comment_data(cloned_comment),
        " hi ",
        "cloned comment keeps its text"
    );

    let script = DomHandle::new("<script id=s></script>", "https://example.test/");
    assert_eq!(clone_subtree_parts(&script, id(&script, "#s")).1, 4);
    let div_script = DomHandle::new("<div id=d><script></script></div>", "https://example.test/");
    assert_eq!(clone_subtree_parts(&div_script, id(&div_script, "#d")).1, 5);

    let input = DomHandle::new("<input id=i>", "https://example.test/");
    assert_eq!(clone_subtree_parts(&input, id(&input, "#i")).1, 8);
    let textarea = DomHandle::new("<textarea id=t></textarea>", "https://example.test/");
    assert_eq!(clone_subtree_parts(&textarea, id(&textarea, "#t")).1, 8);
    let div_input = DomHandle::new("<div id=d><input></div>", "https://example.test/");
    assert_eq!(clone_subtree_parts(&div_input, id(&div_input, "#d")).1, 9);

    let template = DomHandle::new("<template id=t></template>", "https://example.test/");
    assert_eq!(clone_subtree_parts(&template, id(&template, "#t")).1, 16);
    let div_template = DomHandle::new(
        "<div id=d><template></template></div>",
        "https://example.test/",
    );
    assert_eq!(
        clone_subtree_parts(&div_template, id(&div_template, "#d")).1,
        17
    );
    let svg_template = DomHandle::new(
        "<svg><template id=t></template></svg>",
        "https://example.test/",
    );
    assert_eq!(
        clone_subtree_parts(&svg_template, id(&svg_template, "#t")).1,
        0
    );

    let template = DomHandle::new(
        "<template id=t><script>1</script><template><!-- c --><input></template></template>",
        "https://example.test/",
    );
    let template_id = id(&template, "#t");
    let (clone_id, flags) = clone_subtree_parts(&template, template_id);
    assert_eq!(flags, 31);
    assert_eq!(
        template.outer_html(clone_id),
        template.outer_html(template_id)
    );

    let missing = DomHandle::new("<div id=d></div>", "https://example.test/");
    assert_eq!(missing.clone_subtree(999_999), 0.0);
    let host = id(&missing, "#d");
    let shadow = u32::try_from(missing.attach_shadow(host, "open")).expect("shadow root");
    assert_eq!(missing.clone_subtree(shadow), 0.0);
}
