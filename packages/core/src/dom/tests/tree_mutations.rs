// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DomHandle;
use wave_dom::{Damage, NodeId};

fn id(dom: &DomHandle, selector: &str) -> u32 {
    let found = dom.query_selector(selector).ok().unwrap_or(-1);
    u32::try_from(found).unwrap_or_else(|_| panic!("{selector} not found"))
}

#[test]
fn insert_child_node_appends_moves_and_reports_flags() {
    const HAS_NAMES: u32 = 1;
    const HAS_RESOURCES: u32 = 2;
    const WAS_MOVED: u32 = 4;
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");
    let parent = dom.create_element("ul");
    assert!(dom.append_child_node(body, parent));

    let plain = dom.create_element("li");
    assert_eq!(dom.insert_child_node(parent, plain, -1, true, false), 0.0);
    let named = dom.create_element("li");
    assert!(dom.set_attribute(named, "id", "a"));
    assert_eq!(
        dom.insert_child_node(parent, named, -1, true, false),
        f64::from(HAS_NAMES)
    );
    let script = dom.create_element("script");
    assert_eq!(
        dom.insert_child_node(parent, script, -1, true, false),
        f64::from(HAS_RESOURCES)
    );
    assert_eq!(dom.child_ids(parent), vec![plain, named, script]);

    let expected_move = (((u64::from(parent) + 1) << 4) | u64::from(WAS_MOVED)) as f64;
    let intra = dom.insert_child_node(parent, plain, -1, false, false);
    assert_eq!(intra, expected_move);
    assert_eq!(dom.child_ids(parent), vec![named, script, plain]);

    let other = dom.create_element("ol");
    assert!(dom.append_child_node(body, other));
    let cross = dom.insert_child_node(other, named, -1, false, false);
    assert_eq!(cross, expected_move);
    assert_eq!(dom.child_ids(parent), vec![script, plain]);
    assert_eq!(dom.child_ids(other), vec![named]);
    assert_eq!(dom.child_ids(body), vec![parent, other]);
}

#[test]
fn insert_child_node_fallback_and_self_ref() {
    const WAS_MOVED: u32 = 4;
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");
    let parent = dom.create_element("div");
    assert!(dom.append_child_node(body, parent));
    let child = dom.create_element("span");
    assert!(dom.append_child_node(parent, child));

    assert_eq!(dom.insert_child_node(child, parent, -1, false, false), -1.0);
    assert!(dom.child_ids(child).is_empty());
    assert_eq!(dom.child_ids(parent), vec![child]);

    assert_eq!(
        dom.insert_child_node(parent, parent, -1, false, false),
        -1.0
    );
    assert_eq!(dom.child_ids(parent), vec![child]);

    let other = dom.create_element("em");
    assert_eq!(dom.insert_child_node(parent, other, 0, false, false), -1.0);
    assert_eq!(dom.child_ids(parent), vec![child]);
    let stranger = dom.create_element("b");
    assert_eq!(
        dom.insert_child_node(parent, other, stranger as i32, false, false),
        -1.0
    );
    assert_eq!(dom.child_ids(parent), vec![child]);

    let before = dom.create_element("i");
    let after = dom.create_element("u");
    assert!(dom.append_child_node(parent, before));
    assert!(dom.append_child_node(parent, after));
    let result = dom.insert_child_node(parent, child, child as i32, false, false);
    assert_eq!(result as u64 & u64::from(WAS_MOVED), u64::from(WAS_MOVED));
    assert_eq!(dom.child_ids(parent), vec![child, before, after]);
}

#[test]
fn insert_child_node_detached_parent_flag() {
    const WAS_MOVED: u32 = 4;
    const IN_DETACHED_PARENT: u32 = 8;
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");

    let detached = dom.create_element("div");
    let child = dom.create_element("span");
    assert_eq!(
        dom.insert_child_node(detached, child, -1, false, false),
        0.0
    );
    let target = dom.create_element("p");
    let result = dom.insert_child_node(target, child, -1, false, true);
    let bits = result as u64;
    assert_eq!(
        bits & u64::from(IN_DETACHED_PARENT),
        u64::from(IN_DETACHED_PARENT)
    );
    assert_eq!(bits & u64::from(WAS_MOVED), u64::from(WAS_MOVED));

    let connected = dom.create_element("div");
    assert!(dom.append_child_node(body, connected));
    let child = dom.create_element("span");
    assert_eq!(
        dom.insert_child_node(connected, child, -1, false, false),
        0.0
    );
    let target = dom.create_element("p");
    let result = dom.insert_child_node(target, child, -1, false, true);
    let bits = result as u64;
    assert_eq!(bits & u64::from(IN_DETACHED_PARENT), 0);
    assert_eq!(bits & u64::from(WAS_MOVED), u64::from(WAS_MOVED));
}

#[test]
fn remove_child_node_validates_parent_resources_and_flags() {
    const HAS_NAMES: u32 = 1;
    const IN_DETACHED_PARENT: u32 = 8;
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");
    let parent = dom.create_element("div");
    assert!(dom.append_child_node(body, parent));

    let stranger = dom.create_element("span");
    assert_eq!(dom.remove_child_node(parent, stranger, true, false), -1);

    let named = dom.create_element("div");
    assert!(dom.set_attribute(named, "id", "a"));
    assert!(dom.append_child_node(parent, named));
    assert_eq!(
        dom.remove_child_node(parent, named, true, false),
        HAS_NAMES as i32
    );
    assert!(dom.child_ids(parent).is_empty());

    let iframe = dom.create_element("iframe");
    assert!(dom.set_attribute(iframe, "id", "f"));
    assert!(dom.append_child_node(parent, iframe));
    assert_eq!(dom.remove_child_node(parent, iframe, true, false), -1);
    assert_eq!(dom.child_ids(parent), vec![iframe]);

    let detached = dom.create_element("div");
    let child = dom.create_element("span");
    assert!(dom.append_child_node(detached, child));
    let result = dom.remove_child_node(detached, child, false, true);
    assert_eq!(
        result & IN_DETACHED_PARENT as i32,
        IN_DETACHED_PARENT as i32
    );
    assert!(dom.child_ids(detached).is_empty());
}

#[test]
fn insert_and_remove_reject_retired_handles() {
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");
    let parent = dom.create_element("div");
    assert!(dom.append_child_node(body, parent));

    let retired = dom.create_element("span");
    let retired_id = dom
        .resolve_node_id(retired)
        .expect("retired handle resolves");
    assert!(dom.drop_node(retired));
    let live = dom.create_element("em");
    let live_id = dom.resolve_node_id(live).expect("live handle resolves");
    assert_eq!(retired_id.index(), live_id.index());
    assert_ne!(retired_id, live_id);

    assert_eq!(
        dom.insert_child_node(parent, retired, -1, false, false),
        -1.0
    );
    assert!(dom.child_ids(parent).is_empty());
    assert_eq!(
        dom.insert_child_node(parent, live, retired as i32, false, false),
        -1.0
    );
    assert!(dom.child_ids(parent).is_empty());
    assert!(dom.insert_child_node(parent, live, -1, false, false) >= 0.0);
    assert_eq!(dom.child_ids(parent), vec![live]);
    assert_eq!(dom.remove_child_node(parent, retired, false, false), -1);
    assert_eq!(dom.child_ids(parent), vec![live]);
    assert!(dom.remove_child_node(parent, live, false, false) >= 0);
    assert!(dom.child_ids(parent).is_empty());
}

fn parity_document(html: &str, css: Option<&str>) -> DomHandle {
    crate::style::cssom::init_style_prefs();
    let dom = DomHandle::new(html, "https://parity.test/");
    dom.set_viewport(800, 600);
    if let Some(css) = css {
        dom.doc_for_test().borrow_mut().add_author_stylesheet(css);
    }
    dom
}

fn candidate_ids(dom: &DomHandle) -> Vec<String> {
    let doc = dom.doc_for_test().borrow();
    let id_attr = html5ever::local_name!("id");
    let mut ids: Vec<String> = doc
        .iter_nodes()
        .filter_map(|(node, _)| doc.attr(node, &id_attr).map(str::to_owned))
        .collect();
    ids.sort();
    ids.dedup();
    ids.push("__missing__".to_owned());
    ids
}

fn snapshot(dom: &DomHandle, ids: &[String]) -> Vec<String> {
    let nodes: Vec<NodeId> = {
        let doc = dom.doc_for_test().borrow();
        doc.iter_nodes().map(|(node, _)| node).collect()
    };
    let mut out = Vec::new();
    {
        let mut doc = dom.doc_for_test().borrow_mut();
        doc.settle_style_elements();
        out.push(format!("sheets {}", doc.author_stylesheets().count()));
        doc.refresh_base_url();
        out.push(format!(
            "base {} {}",
            doc.base_url().as_str(),
            doc.base_epoch()
        ));
        for &node in &nodes {
            let links = doc.links(node);
            let parent = links.and_then(|links| links.parent).map(NodeId::raw);
            let next = links.and_then(|links| links.next_sibling).map(NodeId::raw);
            let kind = links.map(|links| links.kind);
            let tag = doc.element(node).map(|el| doc.tag_name(el).to_string());
            let text = doc.text(node).map(str::to_owned);
            let rect = doc.layout.bounding_client_rect(node).map(|rect| {
                (
                    rect.x.to_bits(),
                    rect.y.to_bits(),
                    rect.width.to_bits(),
                    rect.height.to_bits(),
                )
            });
            let slot = doc.assigned_slot(node).map(NodeId::raw);
            let assigned = doc
                .assigned_nodes(node)
                .map(|assigned| assigned.iter().map(|id| id.raw()).collect::<Vec<_>>());
            let disabled = doc.stylesheet_disabled(node);
            let state = doc.form_control_state(node).cloned();
            let default_state = doc.default_form_control_state(node);
            out.push(format!(
                "node {} {:?} parent {:?} next {:?} tag {:?} text {:?} rect {:?} slot {:?} assigned {:?} disabled {:?} state {:?} default {:?}",
                node.raw(),
                kind,
                parent,
                next,
                tag,
                text,
                rect,
                slot,
                assigned,
                disabled,
                state,
                default_state
            ));
        }
        for id in ids {
            out.push(format!(
                "id {} {:?}",
                id,
                doc.get_element_by_id(id).map(NodeId::raw)
            ));
        }
    }
    let elements: Vec<NodeId> = {
        let doc = dom.doc_for_test().borrow();
        nodes
            .iter()
            .copied()
            .filter(|&node| doc.element(node).is_some())
            .collect()
    };
    for node in elements {
        let ext = dom.external_node_id(node);
        for prop in [
            "color",
            "margin-left",
            "padding-left",
            "display",
            "width",
            "height",
            "font-size",
            "content",
            "visibility",
        ] {
            out.push(format!(
                "style {} {} {:?}",
                ext,
                prop,
                dom.computed_style_value(ext, prop)
            ));
        }
    }
    out
}

fn parity_case(html: &str, css: Option<&str>, setup: impl Fn(&DomHandle) -> Vec<u32>) {
    let mut snapshots = Vec::new();
    for bulk in [false, true] {
        let dom = parity_document(html, css);
        let containers = setup(&dom);
        dom.resolve_layout();
        let ids = candidate_ids(&dom);
        let internal: Vec<NodeId> = containers
            .iter()
            .map(|&ext| dom.resolve_node_id(ext).expect("container handle is live"))
            .collect();
        let (damage, has_changes) = {
            let cell = dom.doc_for_test();
            let mut doc = cell.borrow_mut();
            for &container in &internal {
                if bulk {
                    doc.detach_all_children(container);
                } else {
                    let children = doc.children(container);
                    for child in children {
                        doc.detach_node(child);
                    }
                }
            }
            for &container in &internal {
                assert_eq!(
                    doc.links(container).and_then(|links| links.first_child()),
                    None,
                    "container must be empty"
                );
            }
            let outcome = (doc.damage(), doc.child_changes().is_some());
            doc.resolve_layout(0.0);
            outcome
        };
        snapshots.push((damage, has_changes, snapshot(&dom, &ids)));
    }
    // With a sheet among the children, one pass restyles after the last child and has no styles
    // left to do. One by one, the children after the sheet ask for styles again.
    let with_style = |damage: Damage| damage.union(Damage::STYLE);
    assert_eq!(
        with_style(snapshots[0].0),
        with_style(snapshots[1].0),
        "damage"
    );
    assert_eq!(snapshots[0].1, snapshots[1].1, "child_changes presence");
    assert_eq!(snapshots[0].2, snapshots[1].2, "snapshot");
}

#[test]
fn detach_all_children_matches_detach_node_parity() {
    let plain = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><div id="container"><p id="row1">one</p><p id="row2">two</p></div><div id="sibling">s</div></div></body></html>"#;
    parity_case(plain, None, |dom| {
        vec![crate::test_support::query_selector_id(dom, "#container")]
    });

    let named = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><div id="container"><p id="row1">one</p><p id="row2">two</p></div><div id="sibling">s</div></div></body></html>"#;
    parity_case(named, None, |dom| {
        vec![crate::test_support::query_selector_id(dom, "#container")]
    });

    let selectors_css = "#container:empty { margin-left: 11px } #container > p:nth-child(2) { color: rgb(1, 2, 3) } #container > p + p { padding-left: 7px } #container + #sibling { color: rgb(4, 5, 6) }";
    parity_case(plain, Some(selectors_css), |dom| {
        vec![crate::test_support::query_selector_id(dom, "#container")]
    });

    let has_html = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><div id="container"><p id="marker" class="marker">m</p><p id="row">r</p></div></div></body></html>"#;
    let has_css = "#ancestor:has(.marker) { color: rgb(9, 8, 7) } #container { margin-left: 5px }";
    parity_case(has_html, Some(has_css), |dom| {
        vec![crate::test_support::query_selector_id(dom, "#container")]
    });

    let styles_html = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><div id="container"><style id="st">p { color: rgb(1, 2, 3) }</style><p id="row">r</p></div><div id="sibling">s</div></div></body></html>"#;
    parity_case(styles_html, None, |dom| {
        let container = crate::test_support::query_selector_id(dom, "#container");
        let link = dom.create_element("link");
        assert!(dom.set_attribute(link, "rel", "stylesheet"));
        assert!(dom.set_attribute(link, "href", "/sheet.css"));
        assert!(dom.append_child_node(container, link));
        vec![container]
    });

    let template_html = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><div id="container"><template id="tpl"><span id="inside-tpl">t</span></template><p id="row">r</p></div><div id="sibling">s</div></div></body></html>"#;
    parity_case(template_html, None, |dom| {
        vec![crate::test_support::query_selector_id(dom, "#container")]
    });

    let shadow_html = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><div id="container"><div id="host"><span id="light">light</span></div><p id="row">r</p></div><div id="sibling">s</div></div></body></html>"#;
    parity_case(shadow_html, None, |dom| {
        let container = crate::test_support::query_selector_id(dom, "#container");
        let host = crate::test_support::query_selector_id(dom, "#host");
        let shadow = dom.attach_shadow(host, "open");
        assert!(shadow >= 0);
        let shadow = shadow as u32;
        let shadow_child = dom.create_element("span");
        assert!(dom.append_child_node(shadow, shadow_child));
        vec![container, host, shadow]
    });

    let controls_html = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><select id="sel"><option id="o1">a</option><option id="o2">b</option></select><select><optgroup id="og"><option id="o3">c</option><option id="o4">d</option></optgroup></select><textarea id="ta">hello</textarea></div></body></html>"#;
    parity_case(controls_html, None, |dom| {
        let ta = crate::test_support::query_selector_id(dom, "#ta");
        let first = dom.create_text_node("one");
        let second = dom.create_text_node("two");
        assert!(dom.append_child_node(ta, first));
        assert!(dom.append_child_node(ta, second));
        vec![
            crate::test_support::query_selector_id(dom, "#sel"),
            crate::test_support::query_selector_id(dom, "#og"),
            ta,
        ]
    });

    let editable_html = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><div id="container"><div id="ce" contenteditable="true"><span id="inner">x</span></div><p id="row">y</p></div><div id="sibling">s</div></div></body></html>"#;
    parity_case(editable_html, None, |dom| {
        vec![crate::test_support::query_selector_id(dom, "#container")]
    });

    let detached_html = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><div id="container"><p id="row">r</p></div></div></body></html>"#;
    parity_case(detached_html, None, |dom| {
        let detached = dom.create_element("div");
        let text = dom.create_text_node("a");
        let child = dom.create_element("span");
        assert!(dom.set_attribute(child, "id", "detached-child"));
        assert!(dom.append_child_node(detached, text));
        assert!(dom.append_child_node(detached, child));
        vec![detached]
    });

    let hidden_html = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><div id="container" style="display:none"><p id="row1">1</p><p id="row2">2</p></div><div id="sibling">s</div></div></body></html>"#;
    parity_case(hidden_html, None, |dom| {
        vec![crate::test_support::query_selector_id(dom, "#container")]
    });

    let base_html = r#"<!DOCTYPE html><html><body style="margin:0"><div id="ancestor"><div id="container"><p id="row1">1</p><p id="row2">2</p></div><div id="sibling">s</div></div></body></html>"#;
    parity_case(base_html, None, |dom| {
        let container = crate::test_support::query_selector_id(dom, "#container");
        let base = dom.create_element("base");
        assert!(dom.set_attribute(base, "href", "/moved/"));
        assert!(dom.append_child_node(container, base));
        vec![container]
    });
}

#[test]
fn clear_children_flags_iframes_and_retired() {
    const HAS_NAMES: u32 = 1;
    const IN_DETACHED_PARENT: u32 = 8;
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");

    let empty = dom.create_element("div");
    assert!(dom.append_child_node(body, empty));
    assert_eq!(dom.clear_children(empty, true, false, false), vec![0]);

    let single_parent = dom.create_element("div");
    assert!(dom.append_child_node(body, single_parent));
    let single = dom.create_element("span");
    assert!(dom.append_child_node(single_parent, single));
    assert_eq!(
        dom.clear_children(single_parent, true, false, false),
        vec![0, single]
    );
    assert!(dom.child_ids(single_parent).is_empty());
    assert!(dom.set_attribute(single, "title", "kept"));
    assert!(dom.append_child_node(body, single));

    let multi = dom.create_element("div");
    assert!(dom.append_child_node(body, multi));
    let a = dom.create_element("i");
    let b = dom.create_element("b");
    assert!(dom.append_child_node(multi, a));
    assert!(dom.append_child_node(multi, b));
    assert_eq!(dom.clear_children(multi, true, false, false), vec![0, a, b]);
    assert!(dom.child_ids(multi).is_empty());
    assert!(dom.set_attribute(a, "title", "a"));
    assert!(dom.set_attribute(b, "title", "b"));

    let named_parent = dom.create_element("div");
    assert!(dom.append_child_node(body, named_parent));
    let named = dom.create_element("span");
    assert!(dom.set_attribute(named, "id", "inside"));
    assert!(dom.append_child_node(named_parent, named));
    let result = dom.clear_children(named_parent, true, false, false);
    assert_eq!(result[0] & HAS_NAMES, HAS_NAMES);
    assert_eq!(result[1..], [named]);

    let plain_parent = dom.create_element("div");
    assert!(dom.append_child_node(body, plain_parent));
    let plain = dom.create_element("span");
    assert!(dom.append_child_node(plain_parent, plain));
    let outside = dom.create_element("span");
    assert!(dom.set_attribute(outside, "id", "outside"));
    assert!(dom.append_child_node(body, outside));
    let result = dom.clear_children(plain_parent, true, false, false);
    assert_eq!(result[0] & HAS_NAMES, 0);
    assert_eq!(result[1..], [plain]);

    let detached = dom.create_element("div");
    let child = dom.create_element("span");
    assert!(dom.append_child_node(detached, child));
    let result = dom.clear_children(detached, false, false, true);
    assert_eq!(result[0] & IN_DETACHED_PARENT, IN_DETACHED_PARENT);
    assert_eq!(result[1..], [child]);

    let parsed = DomHandle::new("<body><iframe></iframe></body>", "https://example.test/");
    let parsed_body = id(&parsed, "body");
    let holder = parsed.create_element("div");
    assert!(parsed.append_child_node(parsed_body, holder));
    let kept = parsed.create_element("span");
    assert!(parsed.append_child_node(holder, kept));
    assert!(parsed.clear_children(holder, true, true, false).is_empty());
    assert_eq!(parsed.child_ids(holder), vec![kept]);

    let cloned = DomHandle::new("<body></body>", "https://example.test/");
    let cloned_body = id(&cloned, "body");
    let iframe = cloned.create_element("iframe");
    assert!(cloned.append_child_node(cloned_body, iframe));
    let clone = cloned.deep_clone_node(iframe);
    assert_ne!(clone, 0);
    let holder = cloned.create_element("div");
    assert!(cloned.append_child_node(cloned_body, holder));
    let kept = cloned.create_element("span");
    assert!(cloned.append_child_node(holder, kept));
    assert!(cloned.clear_children(holder, true, true, false).is_empty());
    assert_eq!(cloned.child_ids(holder), vec![kept]);

    let retired_parent = dom.create_element("div");
    let retired_child = dom.create_element("span");
    assert!(dom.append_child_node(retired_parent, retired_child));
    assert!(dom.drop_node(retired_parent));
    assert!(dom
        .clear_children(retired_parent, true, false, false)
        .is_empty());
}

fn replace_parity_case(
    html: &str,
    css: Option<&str>,
    setup: impl Fn(&DomHandle) -> (i32, u32, u32),
) {
    let mut snapshots = Vec::new();
    for via_handle in [false, true] {
        let dom = parity_document(html, css);
        let (parent_ext, new_ext, old_ext) = setup(&dom);
        dom.resolve_layout();
        let ids = candidate_ids(&dom);
        let new = dom.resolve_node_id(new_ext).expect("new child is live");
        let old = dom.resolve_node_id(old_ext).expect("old child is live");
        let parent = if parent_ext >= 0 {
            dom.resolve_node_id(u32::try_from(parent_ext).expect("parent id is non-negative"))
                .expect("parent is live")
        } else {
            let cell = dom.doc_for_test();
            let doc = cell.borrow();
            doc.links(old)
                .and_then(|links| links.parent)
                .expect("old child has a parent")
        };
        let (damage, has_changes, order) = {
            if via_handle {
                let _ =
                    dom.replace_child_in_parent(parent_ext, new_ext, old_ext, true, true, false);
                let cell = dom.doc_for_test();
                let mut doc = cell.borrow_mut();
                let outcome = (
                    doc.damage(),
                    doc.child_changes().is_some(),
                    doc.children(parent),
                );
                doc.resolve_layout(0.0);
                outcome
            } else {
                let cell = dom.doc_for_test();
                let mut doc = cell.borrow_mut();
                if new != old {
                    doc.insert_before(old, new);
                    doc.detach_node(old);
                }
                let outcome = (
                    doc.damage(),
                    doc.child_changes().is_some(),
                    doc.children(parent),
                );
                doc.resolve_layout(0.0);
                outcome
            }
        };
        snapshots.push((damage, has_changes, order, snapshot(&dom, &ids)));
    }
    assert_eq!(snapshots[0].0, snapshots[1].0, "damage");
    assert_eq!(snapshots[0].1, snapshots[1].1, "child_changes presence");
    assert_eq!(snapshots[0].2, snapshots[1].2, "child order");
    assert_eq!(snapshots[0].3, snapshots[1].3, "snapshot");
}

#[test]
fn replace_child_in_parent_matches_insert_before_plus_detach_parity() {
    let html = r#"<!DOCTYPE html><html><body style="margin:0"><div id="container"><p id="row1" class="row">one</p><p id="row2" class="row">two</p><p id="row3" class="row">three</p><p id="row4" class="row">four</p></div><div id="other"><span id="moved">m</span></div></body></html>"#;
    let css = "#container { width: 200px } #container > .row:first-child { color: rgb(1, 2, 3) } #container > .row:nth-child(2) { margin-left: 9px } #container > .row + .row { padding-left: 4px } #container:has(#row-new) { color: rgb(4, 5, 6) }";

    let fresh = |dom: &DomHandle| {
        let container = crate::test_support::query_selector_id(dom, "#container");
        let old = crate::test_support::query_selector_id(dom, "#row2");
        let new = dom.create_element("p");
        assert!(dom.set_attribute(new, "id", "row-new"));
        assert!(dom.set_attribute(new, "class", "row"));
        (container as i32, new, old)
    };
    replace_parity_case(html, Some(css), fresh);

    replace_parity_case(html, Some(css), |dom| {
        let container = crate::test_support::query_selector_id(dom, "#container");
        let old = crate::test_support::query_selector_id(dom, "#row2");
        let next = crate::test_support::query_selector_id(dom, "#row3");
        (container as i32, next, old)
    });

    replace_parity_case(html, Some(css), |dom| {
        let container = crate::test_support::query_selector_id(dom, "#container");
        let old = crate::test_support::query_selector_id(dom, "#row2");
        let prev = crate::test_support::query_selector_id(dom, "#row1");
        (container as i32, prev, old)
    });

    replace_parity_case(html, Some(css), |dom| {
        let container = crate::test_support::query_selector_id(dom, "#container");
        let old = crate::test_support::query_selector_id(dom, "#row2");
        let moved = crate::test_support::query_selector_id(dom, "#moved");
        (container as i32, moved, old)
    });

    replace_parity_case(html, Some(css), |dom| {
        let container = crate::test_support::query_selector_id(dom, "#container");
        let old = crate::test_support::query_selector_id(dom, "#row2");
        (container as i32, old, old)
    });

    replace_parity_case(html, Some(css), |dom| {
        let container = crate::test_support::query_selector_id(dom, "#container");
        let old = dom.create_text_node("old");
        let left = dom.create_text_node("left");
        let right = dom.create_text_node("right");
        assert!(dom.append_child_node(container, left));
        assert!(dom.append_child_node(container, old));
        assert!(dom.append_child_node(container, right));
        let new = dom.create_text_node("new");
        (container as i32, new, old)
    });

    replace_parity_case(html, Some(css), |dom| {
        let container = crate::test_support::query_selector_id(dom, "#container");
        let old = crate::test_support::query_selector_id(dom, "#row2");
        let new = dom.create_element("p");
        assert!(dom.set_attribute(new, "id", "row-new"));
        assert!(dom.set_attribute(new, "class", "row"));
        (container as i32, new, old)
    });

    replace_parity_case(html, Some(css), |dom| {
        let old = crate::test_support::query_selector_id(dom, "#row2");
        let new = dom.create_element("p");
        assert!(dom.set_attribute(new, "id", "row-new"));
        assert!(dom.set_attribute(new, "class", "row"));
        (-1, new, old)
    });
}

#[test]
fn replace_child_in_parent_flags_and_fallbacks() {
    const HAS_NAMES: u32 = 1;
    const HAS_RESOURCES: u32 = 2;
    const WAS_MOVED: u32 = 4;
    const IN_DETACHED_PARENT: u32 = 8;
    const OLD_HAS_NAMES: u32 = 16;
    const OLD_IN_DETACHED_PARENT: u32 = 32;
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");
    let parent = dom.create_element("div");
    assert!(dom.append_child_node(body, parent));

    let old = dom.create_element("span");
    assert!(dom.set_attribute(old, "id", "old-name"));
    assert!(dom.append_child_node(parent, old));
    let named_new = dom.create_element("span");
    assert!(dom.set_attribute(named_new, "id", "new-name"));
    let packed = dom.replace_child_in_parent(parent as i32, named_new, old, true, true, false);
    assert_eq!(
        packed,
        f64::from(HAS_NAMES | OLD_HAS_NAMES),
        "fresh named child replaces named old"
    );
    assert_eq!(dom.child_ids(parent), vec![named_new]);

    let plain_old = dom.create_element("span");
    assert!(dom.append_child_node(parent, plain_old));
    let script = dom.create_element("script");
    let packed = dom.replace_child_in_parent(parent as i32, script, plain_old, true, true, false);
    assert_eq!(
        packed,
        f64::from(HAS_RESOURCES),
        "fresh script has resources"
    );
    assert_eq!(dom.child_ids(parent), vec![named_new, script]);

    let other = dom.create_element("div");
    assert!(dom.append_child_node(body, other));
    let moved = dom.create_element("em");
    assert!(dom.append_child_node(other, moved));
    let old_plain = dom.create_element("i");
    assert!(dom.append_child_node(parent, old_plain));
    let expected_field = u64::from(other) + 1;
    let packed = dom.replace_child_in_parent(parent as i32, moved, old_plain, true, true, false);
    assert_eq!(
        packed as u64,
        (expected_field << 6) | u64::from(WAS_MOVED),
        "cross-parent move reports old parent field and move flag"
    );
    assert_eq!(dom.child_ids(parent), vec![named_new, script, moved]);
    assert!(dom.child_ids(other).is_empty());

    let intra = dom.create_element("b");
    assert!(dom.append_child_node(parent, intra));
    let packed = dom.replace_child_in_parent(parent as i32, moved, intra, true, true, false);
    assert_eq!(
        packed as u64,
        ((u64::from(parent) + 1) << 6) | u64::from(WAS_MOVED),
        "intra-parent move reports explicit parent field"
    );
    assert_eq!(dom.child_ids(parent), vec![named_new, script, moved]);

    let detached_parent = dom.create_element("section");
    let detached_new = dom.create_element("u");
    assert!(dom.append_child_node(detached_parent, detached_new));
    let target_old = dom.create_element("s");
    assert!(dom.append_child_node(parent, target_old));
    let packed =
        dom.replace_child_in_parent(parent as i32, detached_new, target_old, true, true, true);
    assert_eq!(
        packed as u64,
        ((u64::from(detached_parent) + 1) << 6) | u64::from(WAS_MOVED | IN_DETACHED_PARENT),
        "move out of detached parent reports detached flag"
    );
    assert_eq!(
        dom.child_ids(parent),
        vec![named_new, script, moved, detached_new]
    );

    let detached_target = dom.create_element("div");
    let detached_old = dom.create_element("span");
    assert!(dom.append_child_node(detached_target, detached_old));
    let fresh = dom.create_element("span");
    let packed = dom.replace_child_in_parent(
        detached_target as i32,
        fresh,
        detached_old,
        true,
        true,
        true,
    );
    assert_eq!(
        packed,
        f64::from(OLD_IN_DETACHED_PARENT),
        "replacement inside detached parent reports old detached flag"
    );
    assert_eq!(dom.child_ids(detached_target), vec![fresh]);

    let self_parent = dom.create_element("div");
    assert!(dom.append_child_node(body, self_parent));
    let self_child = dom.create_element("p");
    assert!(dom.append_child_node(self_parent, self_child));
    let packed = dom.replace_child_in_parent(-1, self_child, self_child, true, true, false);
    assert_eq!(
        packed,
        f64::from(WAS_MOVED),
        "self replaceWith keeps move flag"
    );
    assert_eq!(dom.child_ids(self_parent), vec![self_child]);

    let discovered_old = dom.create_element("p");
    assert!(dom.append_child_node(self_parent, discovered_old));
    let discovered_new = dom.create_element("p");
    let packed = dom.replace_child_in_parent(-1, discovered_new, discovered_old, true, true, false);
    assert_eq!(packed, 0.0, "replaceWith discovery with fresh child");
    assert_eq!(dom.child_ids(self_parent), vec![self_child, discovered_new]);

    let detached_old = dom.create_element("p");
    let detached_new = dom.create_element("p");
    assert_eq!(
        dom.replace_child_in_parent(-1, detached_new, detached_old, true, true, false),
        -2.0,
        "replaceWith on detached old child reports no parent"
    );

    let ancestor_old = dom.create_element("p");
    assert!(dom.append_child_node(self_parent, ancestor_old));
    let before_children = dom.child_ids(self_parent);
    assert_eq!(
        dom.replace_child_in_parent(self_parent as i32, body, ancestor_old, true, true, false),
        -1.0,
        "ancestor new child falls back"
    );
    assert_eq!(dom.child_ids(self_parent), before_children);
    assert_eq!(
        dom.replace_child_in_parent(
            self_parent as i32,
            self_parent,
            ancestor_old,
            true,
            true,
            false
        ),
        -1.0,
        "parent as new child falls back"
    );
    assert_eq!(dom.child_ids(self_parent), before_children);

    let non_child = dom.create_element("p");
    assert_eq!(
        dom.replace_child_in_parent(
            self_parent as i32,
            detached_new,
            non_child,
            true,
            true,
            false
        ),
        -1.0,
        "non-child old child falls back"
    );
    assert_eq!(dom.child_ids(self_parent), before_children);

    let with_iframe = dom.create_element("div");
    let iframe = dom.create_element("iframe");
    assert!(dom.append_child_node(with_iframe, iframe));
    assert!(dom.append_child_node(self_parent, with_iframe));
    let after_iframe = dom.child_ids(self_parent);
    assert_eq!(
        dom.replace_child_in_parent(
            self_parent as i32,
            detached_new,
            with_iframe,
            true,
            true,
            false
        ),
        -1.0,
        "old child with iframe falls back"
    );
    assert_eq!(dom.child_ids(self_parent), after_iframe);
    assert_eq!(dom.child_ids(with_iframe), vec![iframe]);

    let root_old = id(&dom, "html");
    assert_eq!(
        dom.replace_child_in_parent(-1, detached_new, root_old, true, true, false),
        -1.0,
        "replaceWith under document falls back"
    );
    {
        let cell = dom.doc_for_test();
        let doc = cell.borrow();
        let old_id = dom.resolve_node_id(root_old).expect("html handle resolves");
        let root_parent = doc
            .links(old_id)
            .and_then(|links| links.parent)
            .expect("html has parent");
        assert!(doc.children(root_parent).contains(&old_id));
    }

    let body_old = id(&dom, "body");
    assert_eq!(
        dom.replace_child_in_parent(-1, detached_new, body_old, true, true, false),
        -1.0,
        "replaceWith under documentElement falls back"
    );
    {
        let cell = dom.doc_for_test();
        let doc = cell.borrow();
        let old_id = dom.resolve_node_id(body_old).expect("body handle resolves");
        let html_id = doc
            .links(old_id)
            .and_then(|links| links.parent)
            .expect("body has parent");
        assert!(doc.children(html_id).contains(&old_id));
    }

    let template = dom.create_element("template");
    assert!(dom.append_child_node(body, template));
    let template_old = dom.create_element("span");
    assert!(dom.append_child_node(template, template_old));
    assert_eq!(
        dom.replace_child_in_parent(-1, detached_new, template_old, true, true, false),
        -1.0,
        "replaceWith under template falls back"
    );
    assert_eq!(dom.child_ids(template), vec![template_old]);

    let retired = dom.create_element("span");
    assert!(dom.drop_node(retired));
    let before_retired = dom.child_ids(self_parent);
    assert_eq!(
        dom.replace_child_in_parent(self_parent as i32, detached_new, retired, true, true, false),
        -1.0,
        "retired old handle falls back"
    );
    assert_eq!(dom.child_ids(self_parent), before_retired);
}
