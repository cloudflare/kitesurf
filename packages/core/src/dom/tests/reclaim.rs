// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DomHandle;

const FLAG_PENDING: u32 = 1 << 28;
const FLAG_GONE: u32 = 1 << 29;
const FLAG_HAS_NAMES: u32 = 1 << 30;
const FLAG_OVERFLOW: u32 = 1 << 31;
const COUNT_MASK: u32 = 0x0fff_ffff;

fn id(dom: &DomHandle, selector: &str) -> u32 {
    let found = dom.query_selector(selector).ok().unwrap_or(-1);
    u32::try_from(found).unwrap_or_else(|_| panic!("{selector} not found"))
}

fn entries(out: &[u32]) -> (u32, Vec<(u32, u32, Vec<u32>)>) {
    let mut pos = 1;
    let mut result = Vec::new();
    while pos + 1 < out.len() {
        let root = out[pos];
        let meta = out[pos + 1];
        pos += 2;
        if meta & (FLAG_PENDING | FLAG_GONE | FLAG_OVERFLOW) != 0 {
            result.push((root, meta, Vec::new()));
            continue;
        }
        let count = (meta & COUNT_MASK) as usize;
        let ids = out[pos..pos + count].to_vec();
        pos += count;
        result.push((root, meta, ids));
    }
    assert_eq!(pos, out.len(), "wire format is consumed exactly");
    (out[0], result)
}

fn mark_pending_image(dom: &DomHandle, node: u32) {
    let internal = dom.resolve_node_id(node).expect("image node");
    assert!(dom.set_attribute(node, "src", "https://test.example/pending.png"));
    let mut doc = dom.doc.borrow_mut();
    doc.load_image_for_node(internal);
    assert!(doc.node_has_pending_image(internal));
}

#[test]
fn reclaim_candidates_lists_only_existing_handles_and_flags() {
    let dom = DomHandle::new(
        "<body><div id=connected></div><div id=host></div></body>",
        "https://test.example/",
    );
    let connected = id(&dom, "#connected");
    let (processed, list) = entries(&dom.reclaim_candidates(vec![connected], 16_384));
    assert_eq!(processed, 1);
    assert_eq!(list, vec![(connected, FLAG_GONE, Vec::new())]);

    let root = dom.create_element("section");
    let ops = format!(
        r#"[{{"kind":"setInnerHtml","node":{root},"html":"<div><span id=a>text</span><b></b></div>"}}]"#
    );
    dom.apply_ops(&ops).expect("innerHTML applied");
    let existing = u32::try_from(
        dom.query_selector_in_subtree(root, "div")
            .expect("query ok"),
    )
    .expect("existing interior handle");
    let (processed, list) = entries(&dom.reclaim_candidates(vec![root], 16_384));
    assert_eq!(processed, 1);
    let [(emitted_root, meta, ids)] = list.as_slice() else {
        panic!("one root entry expected");
    };
    let named = u32::try_from(dom.query_selector_in_subtree(root, "#a").expect("query ok"))
        .expect("named span handle");
    assert_eq!(*emitted_root, root);
    assert_ne!(*meta & FLAG_HAS_NAMES, 0);
    assert_eq!((*meta & COUNT_MASK) as usize, ids.len());
    let mut got = (*ids).clone();
    got.sort_unstable();
    let mut expected = vec![root, existing, named];
    expected.sort_unstable();
    assert_eq!(got, expected);

    let host = id(&dom, "#host");
    let shadow = u32::try_from(dom.attach_shadow(host, "open")).expect("shadow root");
    let shadow_child = dom.create_element("span");
    assert!(dom.append_child_node(shadow, shadow_child));
    let (_, list) = entries(&dom.reclaim_candidates(vec![shadow], 16_384));
    assert_eq!(list, vec![(shadow, FLAG_GONE, Vec::new())]);
    assert!(dom.remove_node(host));
    let (_, list) = entries(&dom.reclaim_candidates(vec![host], 16_384));
    let [(emitted_root, _, ids)] = list.as_slice() else {
        panic!("one detached host entry expected");
    };
    assert_eq!(*emitted_root, host);
    assert!(ids.contains(&shadow_child));

    let retired = dom.create_element("p");
    assert!(dom.drop_node(retired));
    let (_, list) = entries(&dom.reclaim_candidates(vec![retired], 16_384));
    assert_eq!(list, vec![(retired, FLAG_GONE, Vec::new())]);
}

#[test]
fn reclaim_candidates_bounds_ids_and_signals_overflow() {
    let dom = DomHandle::new(
        "<body><div id=one></div><div id=two><span></span></div></body>",
        "https://test.example/",
    );
    let one = id(&dom, "#one");
    let two = id(&dom, "#two");
    assert!(dom.remove_node(one));
    assert!(dom.remove_node(two));

    let (processed, list) = entries(&dom.reclaim_candidates(vec![one, two], 2));
    assert_eq!(processed, 1);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].0, one);

    let (processed, list) = entries(&dom.reclaim_candidates(vec![two], 1));
    assert_eq!(processed, 1);
    assert_eq!(list, vec![(two, FLAG_OVERFLOW, Vec::new())]);
}

#[test]
fn reclaim_candidates_flags_pending_image() {
    let dom = DomHandle::new(
        r#"<body><div id=root><img src="https://test.example/pending.png"></div></body>"#,
        "https://test.example/",
    );
    let root = id(&dom, "#root");
    let image = id(&dom, "img");
    assert!(dom.remove_node(root));
    mark_pending_image(&dom, image);
    let (processed, list) = entries(&dom.reclaim_candidates(vec![root], 16_384));
    assert_eq!(processed, 1);
    let [(emitted_root, meta, _)] = list.as_slice() else {
        panic!("one pending root expected");
    };
    assert_eq!(*emitted_root, root);
    assert_ne!(*meta & FLAG_PENDING, 0);
    assert_eq!(*meta & FLAG_GONE, 0);
}

#[test]
fn drop_detached_roots_frees_subtrees_and_retires_handles() {
    let dom = DomHandle::new(
        "<body><div id=connected></div></body>",
        "https://test.example/",
    );
    let connected = id(&dom, "#connected");
    // The first parse makes the scratch root that the document keeps for later ones.
    let warm_up = format!(r#"[{{"kind":"setInnerHtml","node":{connected},"html":""}}]"#);
    dom.apply_ops(&warm_up).expect("empty markup applied");
    let baseline = dom.node_count();
    assert!(dom.drop_detached_roots(vec![connected]).is_empty());
    assert!(dom.resolve_node_id(connected).is_some());

    let shadow_host = dom.create_element("div");
    let shadow = u32::try_from(dom.attach_shadow(shadow_host, "open")).expect("shadow root");
    let shadow_child = dom.create_element("span");
    assert!(dom.append_child_node(shadow, shadow_child));
    assert!(dom.drop_detached_roots(vec![shadow]).is_empty());
    assert!(dom.resolve_node_id(shadow).is_some());
    assert!(dom.resolve_node_id(shadow_host).is_some());

    let template_root = dom.create_element("section");
    let ops = format!(
        r#"[{{"kind":"setInnerHtml","node":{template_root},"html":"<template><span id=inner></span></template>"}}]"#
    );
    dom.apply_ops(&ops).expect("template applied");
    let template = u32::try_from(
        dom.query_selector_in_subtree(template_root, "template")
            .expect("query ok"),
    )
    .expect("template handle");
    let contents = dom
        .template_contents_id(template)
        .expect("template contents");
    let inner = u32::try_from(
        dom.query_selector_in_subtree(contents, "span")
            .expect("query ok"),
    )
    .expect("template inner handle");

    let pending_root = dom.create_element("div");
    let pending_image = dom.create_element("img");
    assert!(dom.append_child_node(pending_root, pending_image));
    mark_pending_image(&dom, pending_image);
    assert!(dom.drop_detached_roots(vec![pending_root]).is_empty());
    assert!(dom.resolve_node_id(pending_root).is_some());

    let dropped = dom.drop_detached_roots(vec![
        connected,
        shadow,
        pending_root,
        shadow_host,
        template_root,
    ]);
    assert_eq!(dropped, vec![shadow_host, template_root]);
    for ext in [
        shadow_host,
        shadow,
        shadow_child,
        template_root,
        template,
        contents,
        inner,
    ] {
        assert_eq!(dom.resolve_node_id(ext), None, "handle {ext} retired");
    }
    assert!(dom.resolve_node_id(connected).is_some());
    assert!(dom.resolve_node_id(pending_root).is_some());

    {
        let internal = dom.resolve_node_id(pending_root).expect("pending root");
        let mut doc = dom.doc.borrow_mut();
        doc.on_subtree_detached(internal);
    }
    assert_eq!(
        dom.drop_detached_roots(vec![pending_root]),
        vec![pending_root]
    );
    assert_eq!(dom.resolve_node_id(pending_root), None);
    assert_eq!(dom.node_count(), baseline);
}
