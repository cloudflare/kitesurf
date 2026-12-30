// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Repeated selector queries reuse parsed selectors yet still see DOM changes and errors.

use crate::DomHandle;
use html5ever::local_name;

fn page(body: &str) -> DomHandle {
    DomHandle::new(
        &format!("<!DOCTYPE html><body>{body}"),
        "https://example.com/",
    )
}

/// What Stylo's walk matches. A parsed selector list never takes the direct walk that serves
/// `tag`, `.class` and `tag.class` text, so this stays a reference for it.
fn ids(dom: &DomHandle, selector: &str) -> Vec<String> {
    let doc = dom.doc.borrow();
    let list = doc.try_parse_selector_list(selector).expect("valid");
    doc.query_selector_all_in_raw(doc.root(), &list)
        .into_iter()
        .map(|node| doc.attr(node, &local_name!("id")).unwrap_or("").into())
        .collect()
}

/// Long enough that moving the last child renumbers many siblings, not just the first few.
const ROW_COUNT: usize = 70;

fn row_markup(id_prefix: &str) -> String {
    (0..ROW_COUNT)
        .map(|i| format!("<i id=\"{id_prefix}{i}\"></i>"))
        .collect()
}

/// The `child_index` of every child of `selector`, in document order.
fn child_indexes(dom: &DomHandle, selector: &str) -> Vec<Option<usize>> {
    let doc = dom.doc.borrow();
    let parent = doc
        .query_selector(doc.root(), selector)
        .expect("query ok")
        .expect("parent");
    doc.children(parent)
        .into_iter()
        .enumerate()
        .map(|(index, _)| Some(index))
        .collect()
}

#[test]
fn repeated_query_sees_later_mutations() {
    let dom = page(r#"<ul id="u"><li id="a" class="x"></li><li id="b"></li></ul>"#);
    assert_eq!(ids(&dom, "li.x"), ["a"]);
    let b = dom.query_selector("#b").expect("query ok") as u32;
    assert!(dom.set_attribute(b, "class", "x"));
    assert_eq!(ids(&dom, "li.x"), ["a", "b"]);
}

#[test]
fn invalid_selector_fails_every_time() {
    let dom = page("<p></p>");
    let doc = dom.doc.borrow();
    assert!(doc.try_parse_selector_list("p[").is_err());
    assert!(doc.try_parse_selector_list("p[").is_err());
    assert!(doc.try_parse_selector_list("p").is_ok());
}

#[test]
fn base_url_change_keeps_queries_working() {
    let dom = page(r#"<p id="p"></p>"#);
    assert_eq!(ids(&dom, "p"), ["p"]);
    let other = url::Url::parse("https://other.example/").expect("url parses");
    dom.doc.borrow_mut().set_base_url(other);
    assert_eq!(ids(&dom, "p"), ["p"]);
}

#[test]
fn child_indexes_stay_exact_after_reordering() {
    let (a_items, b_items) = (row_markup("i"), row_markup("j"));
    let dom = page(&format!(
        r#"<div id="a">{a_items}</div><div id="b">{b_items}</div>"#
    ));
    let expected: Vec<Option<usize>> = (0..ROW_COUNT).map(Some).collect();
    assert_eq!(child_indexes(&dom, "#a"), expected);
    assert_eq!(child_indexes(&dom, "#b"), expected);

    let a = dom.query_selector("#a").expect("query ok") as u32;
    for _ in 0..3 {
        let last = dom.query_selector("#a > i:last-child").expect("query ok") as u32;
        let first = dom.query_selector("#a > i").expect("query ok") as u32;
        assert!(dom.insert_before_node(a, last, first));
        assert_eq!(child_indexes(&dom, "#a"), expected);
    }

    assert_eq!(ids(&dom, "#a > i:first-child"), ["i67"]);
    assert_eq!(ids(&dom, "#i67 + i"), ["i68"]);
    assert_eq!(ids(&dom, "#i66 + i"), Vec::<String>::new());
}

#[test]
fn sibling_combinators_skip_text_and_comments() {
    let dom = page(
        r#"<div><i id="a"></i> text <!-- c --> more <b id="b"></b> <!-- d --> <s id="c"></s></div>"#,
    );
    assert_eq!(ids(&dom, "#a + b"), ["b"]);
    assert_eq!(ids(&dom, "#b + s"), ["c"]);
    assert_eq!(ids(&dom, "#a ~ *"), ["b", "c"]);
    assert_eq!(ids(&dom, "b:nth-child(2)"), ["b"]);
    assert_eq!(ids(&dom, "i:nth-last-child(3)"), ["a"]);
    assert_eq!(ids(&dom, "b:nth-last-of-type(1)"), ["b"]);
    assert_eq!(ids(&dom, "i + s"), Vec::<String>::new());
    assert_eq!(ids(&dom, "s:last-child, i:first-child"), ["a", "c"]);
}

#[test]
fn bare_tag_query_selector_all_matches_stylo_across_html_svg_template_and_shadow() {
    let dom = page(
        r#"<div id="wrap"><link id="l1" rel="stylesheet"><my-el id="c1"></my-el><template id="t"></template><svg id="s"><foreignObject id="fo"><span id="in-fo"></span></foreignObject></svg><div id="host"></div></div>"#,
    );
    let tpl = dom.query_selector("#t").expect("query ok") as u32;
    let tpl_frag = dom.create_element("#document-fragment");
    let tpl_link = dom.create_element("link");
    dom.set_attribute(tpl_link, "id", "tpl");
    assert!(dom.append_child_node(tpl_frag, tpl_link));
    assert!(dom.set_template_contents(tpl, tpl_frag));
    let host = dom.query_selector("#host").expect("query ok") as u32;
    let shadow = dom.attach_shadow(host, "open");
    assert!(shadow >= 0, "attach shadow");
    let shadow = shadow as u32;
    let shadow_link = dom.create_element("link");
    dom.set_attribute(shadow_link, "id", "sl");
    assert!(dom.append_child_node(shadow, shadow_link));

    let ext_to_id = |handles: Vec<i32>| id_attrs(&dom, handles);

    for sel in [
        "link",
        "LINK",
        "  div\n",
        "my-el",
        "foreignObject",
        "foreignobject",
        "span",
    ] {
        let fast = ext_to_id(dom.query_selector_all(sel).expect("fast query ok"));
        let stylo = ids(&dom, sel);
        assert_eq!(fast, stylo, "mismatch for selector {sel:?}");
    }
    assert_eq!(ext_to_id(dom.query_selector_all("link").unwrap()), ["l1"]);
    assert_eq!(
        ext_to_id(dom.query_selector_all("foreignObject").unwrap()),
        ["fo"]
    );
    assert_eq!(
        ext_to_id(dom.query_selector_all("foreignobject").unwrap()),
        ["fo"]
    );

    let wrap = dom.query_selector("#wrap").expect("query ok") as u32;
    assert_eq!(
        ext_to_id(dom.query_selector_all_in_subtree(wrap, "div").unwrap()),
        ["host"]
    );
    assert_eq!(
        ext_to_id(dom.query_selector_all_in_subtree(shadow, "link").unwrap()),
        ["sl"]
    );
    // Negative controls: compound selectors still use Stylo and match accurately.
    assert_eq!(
        ext_to_id(dom.query_selector_all("link[rel]").unwrap()),
        ["l1"]
    );
    assert_eq!(
        ext_to_id(dom.query_selector_all("div > my-el").unwrap()),
        ["c1"]
    );
}

fn element(dom: &DomHandle, selector: &str) -> u32 {
    let id = dom.query_selector(selector).expect("query ok");
    assert!(id >= 0, "{selector} found");
    id as u32
}

fn create_with_id(dom: &DomHandle, tag: &str, id: &str) -> u32 {
    let node = dom.create_element(tag);
    assert!(dom.set_attribute(node, "id", id));
    node
}

fn id_attrs(dom: &DomHandle, handles: Vec<i32>) -> Vec<String> {
    let doc = dom.doc.borrow();
    handles
        .into_iter()
        .map(|handle| {
            let node = dom.resolve_node_id(handle as u32).expect("live handle");
            doc.attr(node, &local_name!("id")).unwrap_or("").into()
        })
        .collect()
}

fn tag_ids(dom: &DomHandle, tag: &str) -> Vec<String> {
    id_attrs(dom, dom.query_selector_all(tag).expect("query ok"))
}

fn subtree_tag_ids(dom: &DomHandle, root: u32, tag: &str) -> Vec<String> {
    let handles = dom.query_selector_all_in_subtree(root, tag);
    id_attrs(dom, handles.expect("query ok"))
}

const NESTED_TEMPLATES: &str = concat!(
    r#"<div id="a"><template id="t1"><p id="p1"></p>"#,
    r#"<template id="t2"><p id="p2"><b id="b2"></b></p></template><p id="p3"></p></template>"#,
    r#"<template id="t3"></template><p id="p4"></p></div><p id="p5"></p>"#,
);

#[test]
fn bare_tag_walk_enters_template_contents_only_with_scripting() {
    let scripted = DomHandle::scripted(
        &format!("<!DOCTYPE html><body>{NESTED_TEMPLATES}"),
        "https://example.com/",
    );
    let plain = page(NESTED_TEMPLATES);
    for dom in [&scripted, &plain] {
        for tag in ["p", "template", "b"] {
            assert_eq!(tag_ids(dom, tag), ids(dom, tag), "tag {tag:?}");
        }
    }
    assert_eq!(tag_ids(&scripted, "p"), ["p1", "p2", "p3", "p4", "p5"]);
    assert_eq!(tag_ids(&scripted, "template"), ["t1", "t2", "t3"]);
    assert_eq!(tag_ids(&scripted, "b"), ["b2"]);
    assert_eq!(tag_ids(&plain, "p"), ["p4", "p5"]);
    assert_eq!(tag_ids(&plain, "template"), ["t1", "t3"]);
    assert!(tag_ids(&plain, "b").is_empty());

    let subtree =
        |selector: &str, tag: &str| subtree_tag_ids(&scripted, element(&scripted, selector), tag);
    assert_eq!(subtree("#a", "p"), ["p1", "p2", "p3", "p4"]);
    assert_eq!(subtree("#t1", "p"), ["p1", "p2", "p3"]);
    assert_eq!(subtree("#t2", "p"), ["p2"]);
    assert_eq!(subtree("#p2", "b"), ["b2"]);
    for selector in ["#p1", "#p2", "#t3"] {
        assert!(subtree(selector, "p").is_empty(), "{selector}");
    }
}

#[test]
fn class_queries_match_stylo_through_every_handle_entry_point() {
    let markup = concat!(
        r#"<div id="a" class="k"><p id="b" class="x K"></p><p id="c" class="k"></p></div>"#,
        r#"<p id="d" class="k"></p>"#,
    );
    let strict = page(markup);
    let quirks = DomHandle::new(markup, "https://example.com/");
    for dom in [&strict, &quirks] {
        for selector in ["p", ".k", "p.k", "P.k", " .k\n", ".none"] {
            let all = dom.query_selector_all(selector).expect("query ok");
            let first = dom.query_selector(selector).expect("query ok");
            assert_eq!(first, all.first().copied().unwrap_or(-1), "{selector}");
            assert_eq!(id_attrs(dom, all), ids(dom, selector), "{selector}");
        }
    }
    let within = |dom: &DomHandle| subtree_tag_ids(dom, element(dom, "#a"), "p.k");
    assert_eq!(within(&strict), ["c"]);
    assert_eq!(within(&quirks), ["b", "c"]);
}

#[test]
fn subtree_first_match_heads_the_full_subtree_query() {
    let dom = DomHandle::scripted(
        &format!("<!DOCTYPE html><body>{NESTED_TEMPLATES}"),
        "https://example.com/",
    );
    let host = element(&dom, "#a");
    let shadow = dom.attach_shadow(host, "open");
    assert!(shadow >= 0, "attach shadow");
    let shadow = shadow as u32;
    let inner = create_with_id(&dom, "p", "inner");
    assert!(dom.append_child_node(shadow, inner));
    let detached = create_with_id(&dom, "div", "detached");
    let child = create_with_id(&dom, "p", "child");
    assert!(dom.append_child_node(detached, child));

    let first = |root: u32, selector: &str| {
        let found = dom.query_selector_in_subtree(root, selector);
        found.expect("query ok")
    };
    let template = element(&dom, "#t1");
    let gone = u32::MAX;
    let document = dom.document_node_id();
    for root in [document, host, template, shadow, detached, child, gone] {
        for selector in ["p", "b", "#p3", "p#p4, b", ":scope > p", "div p", ".none"] {
            let all = dom.query_selector_all_in_subtree(root, selector);
            let head = all.expect("query ok").first().copied().unwrap_or(-1);
            assert_eq!(first(root, selector), head, "{selector} in {root}");
        }
    }
    assert_eq!(first(shadow, "p"), inner as i32);
    assert_eq!(first(detached, ":scope > p"), child as i32);
    assert_eq!(first(host, "p"), element(&dom, "#p1") as i32);
    assert_eq!(first(child, "p"), -1);
    assert_eq!(first(gone, "p"), -1);
}

/// getElementsByTagName asks for `Foo,foo` and filters the answer. The list must reach every
/// element that it can return, which an HTML element with an upper case name is not.
#[test]
fn both_spellings_of_a_tag_reach_every_namespace() {
    let html = "http://www.w3.org/1999/xhtml";
    let svg = "http://www.w3.org/2000/svg";
    let dom = page(r#"<div id="root"></div>"#);
    let root = element(&dom, "#root");
    for (namespace, name, id) in [
        (html, "Foo", "html-upper"),
        (html, "foo", "html-lower"),
        (svg, "Foo", "svg-upper"),
        ("", "Foo", "none-upper"),
        ("", "foo", "none-lower"),
        ("urn:x", "Foo", "custom-upper"),
        ("urn:x", "x:foo", "custom-prefixed"),
        (html, "food", "other"),
    ] {
        let node = dom.create_element_ns(namespace, name);
        assert!(dom.set_attribute(node, "id", id));
        assert!(dom.append_child_node(root, node));
    }
    let both = subtree_tag_ids(&dom, root, "Foo,foo");
    let all = [
        "html-lower",
        "svg-upper",
        "none-upper",
        "none-lower",
        "custom-upper",
        "custom-prefixed",
    ];
    assert_eq!(both, all);
    assert_eq!(subtree_tag_ids(&dom, root, "foo"), all);
}

#[test]
fn bare_tag_subtree_walk_stays_inside_detached_and_deep_roots() {
    const DEPTH: usize = 200;
    let dom = page(r#"<span id="attached"></span>"#);
    let holder = create_with_id(&dom, "div", "holder");
    let root = create_with_id(&dom, "section", "root");
    assert!(dom.append_child_node(holder, root));
    let mut parent = root;
    for _ in 0..DEPTH {
        let div = dom.create_element("div");
        assert!(dom.append_child_node(parent, div));
        parent = div;
    }
    let deep = create_with_id(&dom, "span", "deep");
    let tail = create_with_id(&dom, "span", "tail");
    let outside = create_with_id(&dom, "span", "outside");
    assert!(dom.append_child_node(parent, deep));
    assert!(dom.append_child_node(root, tail));
    assert!(dom.append_child_node(holder, outside));

    assert_eq!(subtree_tag_ids(&dom, root, "span"), ["deep", "tail"]);
    assert!(subtree_tag_ids(&dom, root, "section").is_empty());
    assert_eq!(subtree_tag_ids(&dom, root, "div").len(), DEPTH);
    let in_holder = subtree_tag_ids(&dom, holder, "span");
    assert_eq!(in_holder, ["deep", "tail", "outside"]);
    assert_eq!(subtree_tag_ids(&dom, holder, "section"), ["root"]);
    assert_eq!(subtree_tag_ids(&dom, parent, "span"), ["deep"]);
    assert_eq!(tag_ids(&dom, "span"), ["attached"]);
}

#[test]
fn bare_tag_walk_does_not_cross_shadow_roots_or_follow_slot_assignment() {
    let dom = page(r#"<div id="host"><span id="light"></span></div><span id="after"></span>"#);
    let host = element(&dom, "#host");
    let shadow = dom.attach_shadow(host, "open");
    assert!(shadow >= 0, "attach shadow");
    let shadow = shadow as u32;
    let slot = create_with_id(&dom, "slot", "slot");
    let fallback = create_with_id(&dom, "span", "fallback");
    let inner = create_with_id(&dom, "span", "inner");
    assert!(dom.append_child_node(slot, fallback));
    assert!(dom.append_child_node(shadow, slot));
    assert!(dom.append_child_node(shadow, inner));
    let light = element(&dom, "#light");
    assert_eq!(dom.assigned_slot_of(light), slot as i32);

    assert_eq!(tag_ids(&dom, "span"), ["light", "after"]);
    assert_eq!(tag_ids(&dom, "span"), ids(&dom, "span"));
    assert!(tag_ids(&dom, "slot").is_empty());
    assert_eq!(subtree_tag_ids(&dom, host, "span"), ["light"]);
    let in_shadow = subtree_tag_ids(&dom, shadow, "span");
    assert_eq!(in_shadow, ["fallback", "inner"]);
    assert_eq!(subtree_tag_ids(&dom, shadow, "slot"), ["slot"]);
    assert_eq!(subtree_tag_ids(&dom, slot, "span"), ["fallback"]);
}

#[test]
fn stylesheet_tree_order_preserved_when_moved_and_in_shadow_root() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html><head><style id="s1">#t { color: rgb(255, 0, 0); }</style><style id="s2">#t { color: rgb(0, 128, 0); }</style></head><body><p id="t">x</p><div id="host"></div></body></html>"#,
        "https://example.com/",
    );
    let color = |id: u32| dom.computed_style_value(id, "color").unwrap_or_default();
    let head = dom.query_selector("head").unwrap() as u32;
    let s1 = dom.query_selector("#s1").unwrap() as u32;
    let t = dom.query_selector("#t").unwrap() as u32;
    dom.resolve_layout();
    assert_eq!(color(t), "rgb(0, 128, 0)");

    // Move s1 after s2 so s1 has a lower NodeId but later tree position.
    assert!(dom.append_child_node(head, s1));
    dom.resolve_layout();
    assert_eq!(color(t), "rgb(255, 0, 0)");

    // Same invariant inside a shadow root (isolated from document styles).
    let host = dom.query_selector("#host").unwrap() as u32;
    let shadow = dom.attach_shadow(host, "open");
    assert!(shadow >= 0, "attach shadow");
    let shadow = shadow as u32;
    let st_a = dom.create_element("style");
    let st_a_text = dom.create_text_node("#p { color: rgb(1, 2, 3); }");
    dom.append_child_node(st_a, st_a_text);
    let st_b = dom.create_element("style");
    let st_b_text = dom.create_text_node("#p { color: rgb(4, 5, 6); }");
    dom.append_child_node(st_b, st_b_text);
    let p = dom.create_element("p");
    dom.set_attribute(p, "id", "p");
    dom.append_child_node(shadow, st_a);
    dom.append_child_node(shadow, st_b);
    dom.append_child_node(shadow, p);
    dom.resolve_layout();
    assert_eq!(color(p), "rgb(4, 5, 6)");

    assert!(dom.append_child_node(shadow, st_a));
    dom.resolve_layout();
    assert_eq!(color(p), "rgb(1, 2, 3)");
}

#[test]
fn deeply_nested_stylesheets_order_correctly_under_budget_fallback() {
    // K=120 stylesheets across depth=30 gives K*depth=3600 >> ~200 nodes so tree_position_path
    // trips its node-count budget and falls back to the linear walk without deep layout recursion.
    let depth = 30usize;
    let per_level = 4usize;
    let total = depth * per_level;
    let mut html = String::from("<!DOCTYPE html><html><head></head><body>");
    let mut idx = 0usize;
    for _ in 0..depth {
        html.push_str("<div>");
        for _ in 0..per_level {
            html.push_str(&format!(
                "<style id=\"s{idx}\">#t {{ color: rgb({}, 10, 20); }}</style>",
                idx % 250
            ));
            idx += 1;
        }
    }
    html.push_str("<p id=\"t\">x</p>");
    for _ in 0..depth {
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    let dom = DomHandle::new(&html, "https://example.com/");
    dom.resolve_layout();
    let t = dom.query_selector("#t").unwrap() as u32;
    assert_eq!(
        dom.computed_style_value(t, "color").unwrap_or_default(),
        format!("rgb({}, 10, 20)", (total - 1) % 250)
    );
    // Moving s0 to the end of body makes it last in document order even under budget fallback.
    let body = dom.query_selector("body").unwrap() as u32;
    let s0 = dom.query_selector("#s0").unwrap() as u32;
    assert!(dom.append_child_node(body, s0));
    dom.resolve_layout();
    assert_eq!(
        dom.computed_style_value(t, "color").unwrap_or_default(),
        "rgb(0, 10, 20)"
    );
}

#[test]
fn canonicalized_namespaced_selectors_match_chrome() {
    let dom = page("<a></a>");
    let prefixes = [("ns".to_string(), "urn:x".to_string())];
    let ns = |selector: &str| dom.canonicalize_selector_ns_text(selector, None, &prefixes);
    assert_eq!(ns("ns|a").as_deref(), Some("ns|a"));
    assert_eq!(ns("*|a").as_deref(), Some("a"));
    assert_eq!(ns("|a").as_deref(), Some("|a"));
    assert_eq!(ns("[ns|attr]").as_deref(), Some("[ns|attr]"));
    assert_eq!(ns("[|attr]").as_deref(), Some("[attr]"));
    assert_eq!(ns("missing|a"), None);
    let with_default =
        |selector: &str| dom.canonicalize_selector_ns_text(selector, Some("urn:x"), &prefixes);
    assert_eq!(with_default("ns|a").as_deref(), Some("a"));
    assert_eq!(with_default("*|a").as_deref(), Some("*|a"));
    assert_eq!(with_default("[ns|attr]").as_deref(), Some("[ns|attr]"));
    assert_eq!(dom.canonicalize_selector("*|a").as_deref(), Some("a"));
}
