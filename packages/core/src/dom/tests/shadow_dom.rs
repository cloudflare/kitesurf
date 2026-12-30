// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;
use wave_dom::NodeId;

const HTML: &str = r##"<!DOCTYPE html>
<html><body><div id="host"></div><p id="sibling">light</p></body></html>"##;

fn host_id(dom: &DomHandle) -> u32 {
    let id = dom.query_selector("#host").expect("query ok");
    assert!(id >= 0, "#host found");
    id as u32
}

fn internal_id(dom: &DomHandle, external: u32) -> NodeId {
    dom.resolve_node_id(external).expect("node handle is live")
}

fn box_size(dom: &DomHandle, node_id: u32) -> (f32, f32) {
    let internal = internal_id(dom, node_id);
    let doc = dom.doc_for_test().borrow();
    doc.layout
        .bounding_client_rect(internal)
        .map_or((0.0, 0.0), |rect| (rect.width, rect.height))
}

#[test]
fn attach_links_host_and_is_idempotent() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);

    let root = dom.attach_shadow(host, "open");
    assert!(root >= 0, "attach returns a node id");
    assert_eq!(dom.shadow_root_id(host), root, "host -> root linkage");
    assert_eq!(dom.shadow_host_id(root as u32), host as i32, "root -> host");

    assert_eq!(dom.attach_shadow(host, "closed"), root);
}

#[test]
fn attach_rejects_non_elements_and_bad_modes() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);

    let text = dom.create_text_node("loose");
    assert_eq!(dom.attach_shadow(text, "open"), -1, "text node rejected");
    assert_eq!(dom.attach_shadow(999_999, "open"), -1, "stale id rejected");
    assert_eq!(
        dom.attach_shadow(host, "sorta-open"),
        -1,
        "bad mode rejected"
    );
    assert_eq!(dom.shadow_root_id(host), -1, "no root left behind");
}

#[test]
fn shadow_content_is_hidden_from_light_tree_walks() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let root = dom.attach_shadow(host, "open") as u32;

    let span = dom.create_element("span");
    let text = dom.create_text_node("shadowed");
    assert!(dom.append_child_node(span, text));
    assert!(dom.append_child_node(root, span));

    assert!(
        dom.child_ids(host).is_empty(),
        "host.children stays empty: the root is not a light child"
    );
    assert!(
        !dom.outer_html(host).contains("shadowed"),
        "host serialization must not leak shadow content"
    );
    assert!(
        dom.outer_html(root).contains("shadowed"),
        "serializing the shadow root itself walks its children"
    );
}

#[test]
fn shadow_root_text_content_is_its_descendants_text() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let root = dom.attach_shadow(host, "open") as u32;

    let span = dom.create_element("span");
    let inner = dom.create_text_node("in ");
    assert!(dom.append_child_node(span, inner));
    assert!(dom.append_child_node(root, span));
    let tail = dom.create_text_node("shadow");
    assert!(dom.append_child_node(root, tail));

    assert_eq!(
        dom.text_content(root),
        "in shadow",
        "a root reads like a fragment"
    );
    assert_eq!(
        dom.text_content(host),
        "",
        "the host's text is its light tree only"
    );
}

#[test]
fn dropping_a_host_frees_its_shadow_subtree() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let baseline = dom.node_count();

    let root = dom.attach_shadow(host, "open") as u32;
    let span = dom.create_element("span");
    assert!(dom.append_child_node(root, span));
    assert_eq!(dom.node_count(), baseline + 2, "root + span added");

    assert!(dom.drop_node(host));
    assert_eq!(
        dom.node_count(),
        baseline - 1,
        "host, shadow root, and shadow children all freed"
    );
}

#[test]
fn shadow_content_is_styled_and_inherits_through_the_flat_tree() {
    let html = r##"<!DOCTYPE html>
<html><head><style>#host { color: rgb(1, 2, 3); }</style></head>
<body><div id="host"></div><p id="sibling">light</p></body></html>"##;
    let dom = DomHandle::new(html, "https://test.example/");
    let host = host_id(&dom);
    let sibling = dom.query_selector("#sibling").expect("query ok") as u32;

    let root = dom.attach_shadow(host, "open") as u32;
    let span = dom.create_element("span");
    assert!(dom.append_child_node(root, span));
    dom.resolve_layout();

    let span_color = color_of(&dom, span);
    let host_color = color_of(&dom, host);
    let sibling_color = color_of(&dom, sibling);
    assert_eq!(span_color, host_color, "shadow span inherits host color");
    assert_ne!(
        span_color, sibling_color,
        "the inherited color is the host override, not the default"
    );
}

#[test]
fn shadow_content_lays_out_and_light_children_do_not() {
    let html = r##"<!DOCTYPE html>
<html><body><div id="host"><p id="light">light text</p></div></body></html>"##;
    let dom = DomHandle::new(html, "https://test.example/");
    let host = host_id(&dom);
    let light = dom.query_selector("#light").expect("query ok") as u32;

    let root = dom.attach_shadow(host, "open") as u32;
    let sdiv = dom.create_element("div");
    assert!(dom.set_attribute(sdiv, "style", "width: 120px; height: 40px;"));
    assert!(dom.append_child_node(root, sdiv));
    dom.resolve_layout();

    assert_eq!(
        box_size(&dom, sdiv),
        (120.0, 40.0),
        "shadow content gets real boxes via the flat tree"
    );

    let host_size = box_size(&dom, host);
    assert!(
        host_size.1 >= 40.0,
        "host box contains its shadow content (got {host_size:?})"
    );

    assert_eq!(
        box_size(&dom, light),
        (0.0, 0.0),
        "unslotted light children don't render"
    );
}

#[test]
fn scroll_queries_on_a_shadow_root_return_none_without_panicking() {
    use std::panic;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;

    let html = r##"<!DOCTYPE html>
<html><body><div id="host" style="width:100px;height:100px;overflow:scroll"></div></body></html>"##;
    let dom = DomHandle::new(html, "https://test.example/");
    let host = host_id(&dom);
    let root = dom.attach_shadow(host, "open") as u32;
    let tall = dom.create_element("div");
    assert!(dom.set_attribute(tall, "style", "width:400px;height:400px"));
    assert!(dom.append_child_node(root, tall));
    dom.resolve_layout();

    let panicked = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&panicked);
    let this_thread = thread::current().id();
    let prev = panic::take_hook();
    panic::set_hook(Box::new(move |_| {
        if thread::current().id() == this_thread {
            flag.store(true, Ordering::SeqCst);
        }
    }));
    let root_info = dom.read_scroll_info(root);
    let root_write = dom.write_scroll_offset(root, 0.0, 40.0);
    panic::set_hook(prev);

    assert!(root_info.is_none(), "a shadow root has no scroll metrics");
    assert!(root_write.is_none(), "a shadow root has no scroll offset");
    assert!(
        !panicked.load(Ordering::SeqCst),
        "layout-less node access must not panic"
    );

    let host_info = dom
        .read_scroll_info(host)
        .expect("the host has scroll metrics");
    assert!(host_info.scroll_height > 0.0);
    let host_write = dom
        .write_scroll_offset(host, 0.0, 40.0)
        .expect("the host accepts a scroll offset");
    assert_eq!(host_write.y, 40.0);
}

fn build_shadow_tree(dom: &DomHandle, root: u32, css: &str) -> u32 {
    let style = dom.create_element("style");
    let css_text = dom.create_text_node(css);
    assert!(dom.append_child_node(style, css_text));
    assert!(dom.append_child_node(root, style));

    let span = dom.create_element("span");
    let text = dom.create_text_node("shadowed");
    assert!(dom.append_child_node(span, text));
    assert!(dom.append_child_node(root, span));
    span
}

fn color_of(dom: &DomHandle, node_id: u32) -> String {
    dom.computed_style_value(node_id, "color")
        .expect("node styled")
}

#[test]
fn shadow_styles_are_scoped_in_both_directions() {
    let html = r##"<!DOCTYPE html>
<html><head><style>span { color: rgb(7, 8, 9); }</style></head>
<body><div id="host"></div><span id="lightspan">light</span></body></html>"##;
    let dom = DomHandle::new(html, "https://test.example/");
    let host = host_id(&dom);
    let light_span = dom.query_selector("#lightspan").expect("query ok") as u32;

    let root = dom.attach_shadow(host, "open") as u32;
    let shadow_span = build_shadow_tree(&dom, root, "span { color: rgb(4, 5, 6); }");
    dom.resolve_layout();

    let shadow_color = color_of(&dom, shadow_span);
    let light_color = color_of(&dom, light_span);
    assert_eq!(
        shadow_color, "rgb(4, 5, 6)",
        "shadow rule styles shadow content"
    );
    assert_eq!(
        light_color, "rgb(7, 8, 9)",
        "document rule keeps styling light content"
    );
    assert_ne!(
        shadow_color, light_color,
        "document span rule must NOT leak into the shadow tree, nor vice versa"
    );
}

#[test]
fn nth_child_matches_direct_children_of_a_shadow_root() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let root = dom.attach_shadow(host, "open") as u32;
    let span = build_shadow_tree(&dom, root, "span:nth-child(2) { color: rgb(4, 5, 6); }");
    dom.resolve_layout();

    let color = color_of(&dom, span);
    assert_eq!(
        color, "rgb(4, 5, 6)",
        "nth-child counts shadow-root children"
    );
}

#[test]
fn host_pseudo_class_styles_the_host_from_inside() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let sibling = dom.query_selector("#sibling").expect("query ok") as u32;

    let root = dom.attach_shadow(host, "open") as u32;
    let shadow_span = build_shadow_tree(&dom, root, ":host { color: rgb(11, 12, 13); }");
    dom.resolve_layout();

    let host_color = color_of(&dom, host);
    assert_eq!(
        host_color, "rgb(11, 12, 13)",
        ":host styles the host element"
    );
    assert_eq!(
        color_of(&dom, shadow_span),
        host_color,
        "shadow content inherits the :host color through the flat tree"
    );
    assert_ne!(
        color_of(&dom, sibling),
        host_color,
        ":host never styles anything outside its own host"
    );
}

#[test]
fn removing_a_shadow_style_unregisters_its_rules() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let root = dom.attach_shadow(host, "open") as u32;
    let shadow_span = build_shadow_tree(&dom, root, "span { color: rgb(4, 5, 6); }");
    dom.resolve_layout();
    assert_eq!(color_of(&dom, shadow_span), "rgb(4, 5, 6)");

    let style_id = dom.child_ids(root)[0];
    assert!(dom.remove_node(style_id));
    dom.resolve_layout();
    assert_ne!(
        color_of(&dom, shadow_span),
        "rgb(4, 5, 6)",
        "rules from a removed shadow <style> must stop applying"
    );
}

#[test]
fn shadow_root_inner_html_parses_with_host_context() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let root = dom.attach_shadow(host, "open") as u32;

    let ops = format!(
        r#"[{{"kind":"setInnerHtml","node":{root},"html":"<style>span {{ color: rgb(4, 5, 6); }}</style><span>shadowed</span>"}}]"#
    );
    dom.apply_ops(&ops).expect("ops applied");
    dom.resolve_layout();

    let kids = dom.child_ids(root);
    assert_eq!(kids.len(), 2, "style + span parsed into the root");
    assert!(dom.outer_html(root).contains("shadowed"));
    assert_eq!(
        color_of(&dom, kids[1]),
        "rgb(4, 5, 6)",
        "the scoped style applies to the parsed shadow content"
    );
}

fn build_slotted_tree(dom: &DomHandle, host: u32, shadow_html: &str) -> u32 {
    let root = dom.attach_shadow(host, "open") as u32;
    let ops = format!(
        r#"[{{"kind":"setInnerHtml","node":{root},"html":"{}"}}]"#,
        shadow_html.replace('"', "\\\""),
    );
    dom.apply_ops(&ops).expect("ops applied");
    root
}

fn find_in_subtree(dom: &DomHandle, root: u32, sel: &str) -> u32 {
    let ids = dom
        .query_selector_all_in_subtree(root, sel)
        .expect("query ok");
    assert!(!ids.is_empty(), "selector {sel} matches in subtree");
    ids[0] as u32
}

#[test]
fn named_and_default_slots_assign_and_render() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);

    let span = dom.create_element("span");
    assert!(dom.set_attribute(span, "slot", "a"));
    assert!(dom.append_child_node(span, dom.create_text_node("A")));
    let text = dom.create_text_node("T");
    let em = dom.create_element("em");
    assert!(dom.append_child_node(em, dom.create_text_node("E")));
    let block = dom.create_element("div");
    assert!(dom.set_attribute(block, "style", "width: 60px; height: 25px;"));
    for id in [span, text, em, block] {
        assert!(dom.append_child_node(host, id));
    }

    let root = build_slotted_tree(
        &dom,
        host,
        r#"<div id="wrap"><slot name="a"></slot><slot><p>fallback</p></slot></div>"#,
    );
    dom.resolve_layout();

    let named_slot = find_in_subtree(&dom, root, "slot[name=a]");
    let default_slot = find_in_subtree(&dom, root, "slot:not([name])");

    let doc = dom.doc.borrow();
    assert_eq!(
        doc.assigned_nodes(internal_id(&dom, named_slot)),
        Some(&[internal_id(&dom, span)][..]),
        "named slot gets the slot=a child"
    );
    assert_eq!(
        doc.assigned_nodes(internal_id(&dom, default_slot)),
        Some(
            &[
                internal_id(&dom, text),
                internal_id(&dom, em),
                internal_id(&dom, block),
            ][..]
        ),
        "default slot gets text + un-attributed elements, in host order"
    );
    assert_eq!(
        doc.assigned_slot(internal_id(&dom, span)),
        Some(internal_id(&dom, named_slot)),
        "slottable back-pointer"
    );
    drop(doc);

    let doc = dom.doc.borrow();
    let fallback_p = doc
        .children(internal_id(&dom, default_slot))
        .first()
        .copied()
        .unwrap();
    let fallback_ext = dom.external_node_id(fallback_p);
    drop(doc);
    assert_eq!(
        box_size(&dom, fallback_ext).1,
        0.0,
        "fallback content must not render while nodes are assigned"
    );
    assert_eq!(
        box_size(&dom, block),
        (60.0, 25.0),
        "slotted light content renders through the slot"
    );
}

#[test]
fn empty_slots_render_fallback_until_content_arrives() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let root = build_slotted_tree(
        &dom,
        host,
        r#"<slot><div style="width: 80px; height: 30px;"></div></slot>"#,
    );
    dom.resolve_layout();

    let slot = find_in_subtree(&dom, root, "slot");
    let fb = {
        let doc = dom.doc.borrow();
        let fb = doc
            .children(internal_id(&dom, slot))
            .first()
            .copied()
            .unwrap();
        dom.external_node_id(fb)
    };
    assert_eq!(box_size(&dom, fb), (80.0, 30.0), "fallback renders");

    let div = dom.create_element("div");
    assert!(dom.set_attribute(div, "style", "width: 50px; height: 20px;"));
    assert!(dom.append_child_node(host, div));
    dom.resolve_layout();
    let host_size = box_size(&dom, host);
    assert_eq!(
        host_size.1, 20.0,
        "host box holds exactly the assigned div; the 30px fallback is gone"
    );
    assert_eq!(box_size(&dom, div), (50.0, 20.0), "assigned renders");
}

#[test]
fn nested_slot_rebuilds_when_light_children_change_after_layout() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let root = build_slotted_tree(
        &dom,
        host,
        r#"<div id="content" style="display: flex"><slot></slot></div>"#,
    );
    dom.resolve_layout();

    let div = dom.create_element("div");
    assert!(dom.set_attribute(div, "style", "width: 50px; height: 20px;"));
    assert!(dom.append_child_node(host, div));
    dom.resolve_layout();
    let content = find_in_subtree(&dom, root, "#content");
    assert_eq!(box_size(&dom, div), (50.0, 20.0), "late slottable renders");
    assert_eq!(
        box_size(&dom, content).1,
        20.0,
        "slot container holds the late slottable"
    );

    assert!(dom.remove_node(div));
    dom.resolve_layout();
    assert_eq!(
        box_size(&dom, content).1,
        0.0,
        "slot container drops the removed slottable"
    );
}

#[test]
fn slotted_text_changes_resize_the_shadow_element_around_the_slot() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let text = dom.create_text_node("Buy");
    assert!(dom.append_child_node(host, text));
    let root = build_slotted_tree(
        &dom,
        host,
        r#"<div id="wrap" style="width: max-content"><slot></slot></div>"#,
    );
    dom.resolve_layout();
    let wrap = find_in_subtree(&dom, root, "#wrap");
    let before = box_size(&dom, wrap).0;

    assert!(dom.set_node_text(text, "Buy everything"));
    dom.resolve_layout();
    let after = box_size(&dom, wrap).0;
    assert!(after > before, "{before} -> {after}");
}

#[test]
fn slotted_selector_and_inheritance_come_from_the_slot() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let span = dom.create_element("span");
    assert!(dom.append_child_node(span, dom.create_text_node("S")));
    assert!(dom.append_child_node(host, span));

    let root = build_slotted_tree(
        &dom,
        host,
        r#"<style>slot { color: rgb(21, 22, 23); } ::slotted(span) { background-color: rgb(31, 32, 33); }</style><slot></slot>"#,
    );
    dom.resolve_layout();

    let slot = find_in_subtree(&dom, root, "slot");
    let span_color = color_of(&dom, span);
    let slot_color = color_of(&dom, slot);
    assert_eq!(
        span_color, slot_color,
        "slotted content inherits from its slot, not the host"
    );
    let bg = dom
        .computed_style_value(span, "background-color")
        .expect("background color");
    assert!(
        bg.contains("31") || bg.contains("0.12156863"),
        "::slotted() rule from the shadow sheet applies: {bg}"
    );
}

#[test]
fn slot_attribute_change_reassigns() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let span = dom.create_element("span");
    assert!(dom.append_child_node(span, dom.create_text_node("S")));
    assert!(dom.append_child_node(host, span));

    let root = build_slotted_tree(&dom, host, r#"<slot name="a"></slot><slot></slot>"#);
    dom.resolve_layout();

    let named_slot = find_in_subtree(&dom, root, "slot[name=a]");
    let default_slot = find_in_subtree(&dom, root, "slot:not([name])");
    {
        let doc = dom.doc.borrow();
        assert_eq!(
            doc.assigned_slot(internal_id(&dom, span)),
            Some(internal_id(&dom, default_slot)),
            "no slot attr -> default slot"
        );
    }

    assert!(dom.set_attribute(span, "slot", "a"));
    dom.resolve_layout();
    let doc = dom.doc.borrow();
    assert_eq!(
        doc.assigned_slot(internal_id(&dom, span)),
        Some(internal_id(&dom, named_slot)),
        "slot attr flip moves the assignment"
    );
    assert_eq!(
        doc.assigned_nodes(internal_id(&dom, default_slot)),
        Some(&[][..]),
        "old slot loses it"
    );
}

#[test]
fn shadow_ids_never_touch_the_document_id_map() {
    let html = r##"<!DOCTYPE html>
<html><body><div id="host"></div><p id="needle">light</p></body></html>"##;
    let dom = DomHandle::new(html, "https://test.example/");
    let host = host_id(&dom);
    let light = internal_id(
        &dom,
        dom.query_selector("#needle").expect("query ok") as u32,
    );

    let root = dom.attach_shadow(host, "open") as u32;
    let imposter = dom.create_element("span");
    assert!(dom.set_attribute(imposter, "id", "needle"));
    assert!(dom.append_child_node(root, imposter));
    {
        let doc = dom.doc.borrow();
        assert_eq!(
            doc.get_element_by_id("needle"),
            Some(light),
            "shadow imposter must not clobber the light entry"
        );
    }

    assert!(dom.remove_node(imposter));
    {
        let doc = dom.doc.borrow();
        assert_eq!(
            doc.get_element_by_id("needle"),
            Some(light),
            "removing the shadow imposter must not evict the light entry"
        );
    }

    let hidden = dom.create_element("span");
    assert!(dom.set_attribute(hidden, "id", "shadow-only"));
    assert!(dom.append_child_node(root, hidden));
    let doc = dom.doc.borrow();
    assert_eq!(
        doc.get_element_by_id("shadow-only"),
        None,
        "shadow-only ids are invisible to the document id map"
    );
}

#[test]
fn cloned_hosts_do_not_alias_the_original_shadow_tree() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let root = dom.attach_shadow(host, "open");

    let clone = dom.deep_clone_node(host);
    assert!(clone != 0, "clone created");
    assert_eq!(
        dom.shadow_root_id(clone),
        -1,
        "clones never copy (or alias) shadow roots, per spec"
    );
    assert_eq!(dom.shadow_root_id(host), root, "original keeps its root");
}

#[test]
fn comment_text_survives_inner_html_and_clone() {
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><body><div id="host"><!--lit$marker$--></div></body></html>"##,
        "https://test.example/",
    );
    let host = dom.query_selector("#host").expect("q") as u32;
    assert!(
        dom.outer_html(host).contains("lit$marker$"),
        "main parse keeps text"
    );
    let kids = dom.child_ids(host);
    assert_eq!(dom.get_comment_data(kids[0]), "lit$marker$");

    let div = dom.create_element("div");
    let ops = format!(
        r#"[{{"kind":"setInnerHtml","node":{div},"html":"<span><!--lit$inner$--></span>"}}]"#
    );
    dom.apply_ops(&ops).expect("ops");
    let span = dom.child_ids(div)[0];
    let c2 = dom.child_ids(span)[0];
    assert_eq!(
        dom.get_comment_data(c2),
        "lit$inner$",
        "innerHTML-parsed comments keep text"
    );

    let div2 = dom.create_element("div");
    let ops2 = format!(
        r#"[{{"kind":"setInnerHtml","node":{div2},"html":"<p>x<?lit$777$></p><!--tail-->"}}]"#
    );
    dom.apply_ops(&ops2).expect("ops2");
    let p2 = dom.child_ids(div2)[0];
    let bogus = dom.child_ids(p2)[1];
    assert_eq!(
        dom.get_comment_data(bogus),
        "?lit$777$",
        "bogus comments carry data"
    );
    let tail = dom.child_ids(div2)[1];
    assert_eq!(
        dom.get_comment_data(tail),
        "tail",
        "zip stays aligned past bogus comments"
    );

    let clone = dom.deep_clone_node(host);
    let ckids = dom.child_ids(clone);
    assert_eq!(
        dom.get_comment_data(ckids[0]),
        "lit$marker$",
        "cloned comments keep their text (fresh ids, copied entries)"
    );
}

#[test]
fn restyle_inside_a_slotted_subtree_reaches_the_style_traversal() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    build_slotted_tree(
        &dom,
        host,
        r#"<div style="display: flex; flex-direction: column; width: 300px; height: 200px"><slot name="m"></slot></div>"#,
    );
    let slotted = dom.create_element("div");
    assert!(dom.set_attribute(slotted, "slot", "m"));
    assert!(dom.set_attribute(slotted, "style", "display: flex; flex: auto"));
    let child = dom.create_element("div");
    assert!(dom.set_attribute(child, "style", "display: none; width: 50px; height: 20px"));
    assert!(dom.append_child_node(slotted, child));
    assert!(dom.append_child_node(host, slotted));
    dom.resolve_layout();

    assert!(dom.set_attribute(child, "style", "display: block; width: 50px; height: 20px"));
    dom.resolve_layout();
    let display = dom.computed_style_value(child, "display");
    let size = box_size(&dom, child);
    assert_eq!(
        size,
        (50.0, 20.0),
        "revealed child gets its box (display {display:?})"
    );
}

#[test]
fn freeing_a_slot_clears_its_slottables_assigned_slot() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let span = dom.create_element("span");
    let text = dom.create_text_node("hi");
    assert!(dom.append_child_node(span, text));
    assert!(dom.append_child_node(host, span));
    let root = build_slotted_tree(&dom, host, r#"<div id="wrap"><slot></slot></div>"#);
    dom.resolve_layout();

    let wrap = find_in_subtree(&dom, root, "#wrap");
    assert!(dom.drop_node(wrap));
    assert!(dom.set_attribute(span, "class", "y"));
    assert!(dom.set_node_text(text, "changed"));
    dom.resolve_layout();
    let doc = dom.doc.borrow();
    assert_eq!(doc.assigned_slot(internal_id(&dom, span)), None);
}

#[test]
fn restyled_shadow_style_elements_cascade_in_tree_order() {
    const STYLES: u8 = 12;
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let root = dom.attach_shadow(host, "open") as u32;
    let texts: Vec<u32> = (0..STYLES)
        .map(|_| {
            let style = dom.create_element("style");
            let text = dom.create_text_node("");
            assert!(dom.append_child_node(style, text));
            assert!(dom.append_child_node(root, style));
            text
        })
        .collect();
    let span = dom.create_element("span");
    assert!(dom.append_child_node(root, span));
    dom.resolve_layout();

    // All sheets reparse in one resolve, so the last one in tree order must win.
    for (i, text) in texts.iter().enumerate() {
        assert!(dom.set_node_text(*text, &format!("span {{ color: rgb({i}, 0, 0); }}")));
    }
    dom.resolve_layout();
    assert_eq!(
        dom.computed_style_value(span, "color"),
        Some(format!("rgb({}, 0, 0)", STYLES - 1))
    );
}

#[test]
fn restyled_nested_shadow_style_elements_cascade_in_tree_order() {
    const STYLES: u8 = 12;
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let root = dom.attach_shadow(host, "open") as u32;
    let texts: Vec<u32> = (0..STYLES)
        .map(|_| {
            let wrapper = dom.create_element("div");
            let style = dom.create_element("style");
            let text = dom.create_text_node("");
            assert!(dom.append_child_node(style, text));
            assert!(dom.append_child_node(wrapper, style));
            assert!(dom.append_child_node(root, wrapper));
            text
        })
        .collect();
    let span = dom.create_element("span");
    assert!(dom.append_child_node(root, span));
    dom.resolve_layout();

    // The next sheet sits under a later sibling of an ancestor, so the walk climbs to find it.
    for (i, text) in texts.iter().enumerate() {
        assert!(dom.set_node_text(*text, &format!("span {{ color: rgb({i}, 0, 0); }}")));
    }
    dom.resolve_layout();
    assert_eq!(
        dom.computed_style_value(span, "color"),
        Some(format!("rgb({}, 0, 0)", STYLES - 1))
    );
}

#[test]
fn shadow_roots_in_lists_nested_roots_under_the_node_only() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let sibling = dom.query_selector("#sibling").expect("query ok") as u32;
    let outer = u32::try_from(dom.attach_shadow(host, "open")).expect("outer root");
    let nested_host = dom.create_element("div");
    assert!(dom.append_child_node(outer, nested_host));
    let nested = u32::try_from(dom.attach_shadow(nested_host, "closed")).expect("nested root");
    let elsewhere = u32::try_from(dom.attach_shadow(sibling, "open")).expect("sibling root");

    let mut found = dom.shadow_roots_in(host);
    found.sort_unstable();
    let mut expected = vec![outer, nested];
    expected.sort_unstable();
    assert_eq!(found, expected);
    assert!(!dom.shadow_roots_in(host).contains(&elsewhere));
    assert_eq!(dom.shadow_roots_in(outer), vec![nested]);
}

#[test]
fn shadow_roots_in_follows_materialized_template_contents() {
    let dom = DomHandle::new(HTML, "https://test.example/");
    let host = host_id(&dom);
    let template = dom.create_element("template");
    assert!(dom.append_child_node(host, template));
    let inner_host = dom.create_element("div");
    assert!(dom.append_child_node(template, inner_host));
    let root = u32::try_from(dom.attach_shadow(inner_host, "open")).expect("root");
    // What the DOM shim does when a script first reads template.content.
    let contents = dom.create_element("#document-fragment");
    assert!(dom.remove_node(inner_host));
    assert!(dom.append_child_node(contents, inner_host));
    assert!(dom.set_template_contents(template, contents));

    assert_eq!(dom.shadow_roots_in(host), vec![root]);
}

fn descendants_preorder(dom: &DomHandle, root: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut stack: Vec<u32> = dom.child_ids(root).into_iter().rev().collect();
    while let Some(id) = stack.pop() {
        out.push(id);
        let children = dom.child_ids(id);
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    out
}

fn rect_option(dom: &DomHandle, node_id: u32) -> Option<(f32, f32, f32, f32)> {
    let internal = internal_id(dom, node_id);
    let doc = dom.doc_for_test().borrow();
    doc.layout
        .bounding_client_rect(internal)
        .map(|rect| (rect.x, rect.y, rect.width, rect.height))
}

fn assert_matching_tree_layout(
    dom: &DomHandle,
    parsed_root: u32,
    cloned_root: u32,
    parsed_box_origin: u32,
    cloned_box_origin: u32,
    label: &str,
) {
    let parsed_nodes = descendants_preorder(dom, parsed_root);
    let cloned_nodes = descendants_preorder(dom, cloned_root);
    assert_eq!(parsed_nodes.len(), cloned_nodes.len());
    let parsed_origin = rect_option(dom, parsed_box_origin).expect("parsed origin box");
    let cloned_origin = rect_option(dom, cloned_box_origin).expect("cloned origin box");
    let mut boxes_checked = 0usize;
    for (&parsed, &cloned) in parsed_nodes.iter().zip(cloned_nodes.iter()) {
        assert_same_computed_values(dom, parsed, cloned);
        let parsed_rect = rect_option(dom, parsed);
        let cloned_rect = rect_option(dom, cloned);
        assert_eq!(
            parsed_rect.is_some(),
            cloned_rect.is_some(),
            "{label} box presence differs for {parsed} and {cloned}"
        );
        if let (Some(pr), Some(cr)) = (parsed_rect, cloned_rect) {
            boxes_checked += 1;
            assert_eq!(
                (pr.2, pr.3),
                (cr.2, cr.3),
                "{label} box size differs for {parsed} and {cloned}"
            );
            assert_eq!(
                (pr.0 - parsed_origin.0, pr.1 - parsed_origin.1),
                (cr.0 - cloned_origin.0, cr.1 - cloned_origin.1),
                "{label} box offset differs for {parsed} and {cloned}"
            );
        }
    }
    assert!(
        boxes_checked >= 4,
        "{label} expected layout boxes for .card and three .item nodes, got {boxes_checked}"
    );
}

fn assert_same_computed_values(dom: &DomHandle, parsed: u32, cloned: u32) {
    for prop in ["color", "background-color", "width", "height", "margin-top"] {
        assert_eq!(
            dom.computed_style_value(parsed, prop),
            dom.computed_style_value(cloned, prop),
            "property {prop} differs for {parsed} and {cloned}"
        );
    }
}

#[test]
fn cloned_subtree_matches_parsed_copy_in_style_and_layout_boxes() {
    let doc_css = r#"
.card { width: 210px; height: 90px; margin-top: 5px; color: rgb(10, 20, 30); background-color: rgb(40, 50, 60); }
#only { width: 220px; height: 80px; margin-top: 7px; color: rgb(70, 80, 90); background-color: rgb(100, 110, 120); }
[style] { width: 230px; height: 70px; margin-top: 9px; color: rgb(130, 140, 150); background-color: rgb(160, 170, 180); }
.item:nth-child(2) { width: 50px; height: 20px; margin-top: 3px; color: rgb(1, 2, 3); background-color: rgb(4, 5, 6); }
"#;
    let card = r#"<div class="card" id="only" style="padding-top: 7px; color: rgb(1, 2, 3)"><div class="item">one</div><div class="item">two</div><div class="item">three</div></div>"#;
    let html = format!(
        r##"<!DOCTYPE html><html><head><style>{doc_css}</style></head><body><div id="parsed-wrap">{card}</div><div id="clone-wrap"></div><div id="shadow-parsed"></div><div id="shadow-cloned"></div></body></html>"##
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    let parsed_wrap = dom.query_selector("#parsed-wrap").expect("query") as u32;
    let clone_wrap = dom.query_selector("#clone-wrap").expect("query") as u32;
    let shadow_parsed_host = dom.query_selector("#shadow-parsed").expect("query") as u32;
    let shadow_cloned_host = dom.query_selector("#shadow-cloned").expect("query") as u32;
    let light_template = dom.child_ids(parsed_wrap)[0];

    let shadow_css = concat!(
        ".card { width: 190px; height: 60px; margin-top: 4px; color: rgb(20, 30, 40); background-color: rgb(50, 60, 70); } ",
        "#only { width: 200px; height: 50px; margin-top: 6px; color: rgb(80, 90, 100); background-color: rgb(110, 120, 130); } ",
        ".item:nth-child(2) { width: 40px; height: 18px; margin-top: 2px; color: rgb(7, 8, 9); background-color: rgb(10, 11, 12); }",
    );
    let shadow_parsed_root = build_slotted_tree(
        &dom,
        shadow_parsed_host,
        &format!("<style>{shadow_css}</style>{card}"),
    );
    let shadow_cloned_root = dom.attach_shadow(shadow_cloned_host, "open") as u32;
    let shadow_style = dom.create_element("style");
    assert!(dom.append_child_node(shadow_style, dom.create_text_node(shadow_css)));
    assert!(dom.append_child_node(shadow_cloned_root, shadow_style));
    let shadow_template = find_in_subtree(&dom, shadow_parsed_root, ".card");

    let light_clone = dom.deep_clone_node(light_template);
    assert!(light_clone != 0);
    assert!(dom.append_child_node(clone_wrap, light_clone));
    let shadow_clone = dom.deep_clone_node(shadow_template);
    assert!(shadow_clone != 0);
    assert!(dom.append_child_node(shadow_cloned_root, shadow_clone));

    dom.resolve_layout();

    assert_matching_tree_layout(
        &dom,
        parsed_wrap,
        clone_wrap,
        parsed_wrap,
        clone_wrap,
        "light",
    );
    assert_matching_tree_layout(
        &dom,
        shadow_parsed_root,
        shadow_cloned_root,
        shadow_parsed_host,
        shadow_cloned_host,
        "shadow",
    );
}
