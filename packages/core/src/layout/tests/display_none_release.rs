// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DomHandle;

fn assert_released(dom: &DomHandle, id: u32) {
    let doc = dom.doc_for_test().borrow();
    let node = dom.resolve_node_id(id).expect("mapped node");
    let tree = doc.layout.fragments();
    assert!(
        tree.fragments_for_node(node).is_empty(),
        "hidden descendant keeps a layout fragment"
    );
    assert!(
        tree.inline_fragment_for_node(node).is_none(),
        "hidden descendant keeps shaped text"
    );
    let marker_has_fragment = doc
        .pe_by_index(node, 2)
        .is_some_and(|marker| !tree.fragments_for_node(marker).is_empty());
    assert!(!marker_has_fragment, "hidden descendant keeps its marker");
    let boxes = doc.layout.boxes();
    let mut stack: Vec<_> = boxes.root().into_iter().collect();
    while let Some(box_id) = stack.pop() {
        assert_ne!(
            boxes.get(box_id).and_then(|b| b.node_id),
            Some(node),
            "hidden descendant keeps box data"
        );
        stack.extend(boxes.children(box_id));
    }
}

/// Hides the subtree that `style_owner` heads, checks `released` gives up its
/// layout, then shows the subtree again and checks the layout comes back.
fn assert_hiding_releases_and_restores(dom: &DomHandle, style_owner: u32, released: u32) {
    let before = dom.test_bounding_rect(released);
    assert!(before.2 > 0.0 && before.3 > 0.0, "precondition: laid out");

    assert!(dom.set_attribute(style_owner, "style", "display:none"));
    dom.resolve_layout();
    assert_released(dom, released);

    assert!(dom.set_attribute(style_owner, "style", ""));
    dom.resolve_layout();
    assert_eq!(dom.test_bounding_rect(released), before);
}

#[test]
fn hidden_descendants_release_boxes_but_still_report_style_and_restore_layout() {
    let dom = DomHandle::new(
        "<!DOCTYPE html><div id=outer>bare text<p id=p>some <b>bold</b> text</p>\
         <ul><li id=item>marker</li></ul></div>",
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let outer = dom.query_selector("#outer").unwrap() as u32;
    let p = dom.query_selector("#p").unwrap() as u32;
    let item = dom.query_selector("#item").unwrap() as u32;
    let before = dom.test_bounding_rect(p);
    assert!(before.2 > 0.0 && before.3 > 0.0);
    assert!(dom.set_attribute(outer, "style", "display:none"));
    dom.resolve_layout();
    assert_released(&dom, p);
    assert_released(&dom, item);
    assert_eq!(dom.computed_style_value(p, "display"), Some("block".into()));
    assert!(dom.set_attribute(outer, "style", ""));
    dom.resolve_layout();
    assert_eq!(dom.test_bounding_rect(p), before);
}

#[test]
fn hiding_a_slot_container_releases_assigned_nodes_and_restores_layout() {
    let dom = DomHandle::new(
        "<!DOCTYPE html><div id=host><p id=p>some <b>slotted</b> text</p></div>",
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    let host = dom.query_selector("#host").unwrap() as u32;
    let p = dom.query_selector("#p").unwrap() as u32;
    let root = dom.attach_shadow(host, "open") as u32;
    dom.apply_ops(&format!(
        r#"[{{"kind":"setInnerHtml","node":{root},"html":"<div id=wrap><slot></slot></div>"}}]"#
    ))
    .unwrap();
    let wrap = dom.query_selector_all_in_subtree(root, "#wrap").unwrap()[0] as u32;
    dom.resolve_layout();

    assert_hiding_releases_and_restores(&dom, wrap, p);
}

#[test]
fn hiding_a_flattened_inline_releases_its_atomic_descendant() {
    let dom = DomHandle::new(
        "<!DOCTYPE html><p>before <span id=outer>inline \
         <span id=p style=display:inline-block>atomic <b>text</b></span></span> after</p>",
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let outer = dom.query_selector("#outer").unwrap() as u32;
    let p = dom.query_selector("#p").unwrap() as u32;
    {
        let doc = dom.doc_for_test().borrow();
        let node = dom.resolve_node_id(outer).expect("mapped node");
        let tree = doc.layout.fragments();
        assert!(
            tree.fragments_for_node(node).is_empty(),
            "the inline owns no fragment"
        );
        assert!(
            tree.inline_fragment_for_node(node).is_some(),
            "the inline is registered on its parent"
        );
    }

    assert_hiding_releases_and_restores(&dom, outer, p);
}

#[test]
fn hiding_an_ancestor_keeps_an_inner_scroll_offset() {
    let dom = DomHandle::new(
        "<!DOCTYPE html><div id=tab><div id=s style='overflow:auto;height:100px'>\
         <div style='height:2000px'></div></div></div>",
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let tab = dom.query_selector("#tab").expect("tab") as u32;
    let scroller = dom.query_selector("#s").expect("scroller") as u32;
    assert!(dom.write_scroll_offset(scroller, 0.0, 500.0).is_some());
    let scroll_offset = || {
        let doc = dom.doc_for_test().borrow();
        let id = dom.resolve_node_id(scroller).expect("scroller id");
        let tree = doc.layout.fragments();
        let frag_id = tree
            .fragments_for_node(id)
            .first()
            .copied()
            .or_else(|| tree.inline_fragment_for_node(id))
            .expect("scroller fragment");
        doc.layout.scroll().get(frag_id).y
    };
    assert_eq!(scroll_offset(), 500.0);

    assert!(dom.set_attribute(tab, "style", "display:none"));
    dom.resolve_layout();
    assert_eq!(scroll_offset(), 500.0, "hiding dropped the scroll offset");

    assert!(dom.set_attribute(tab, "style", ""));
    dom.resolve_layout();
    assert_eq!(scroll_offset(), 500.0, "showing lost the scroll offset");
}

/// A row is consumed by cell collection and a flattened inline by the inline embedder, so neither
/// passes through the child collection that records the display. Both must still read as boxed
/// once the subtree is shown again, which is what the offset reads walk.
#[test]
fn a_shown_row_and_flattened_inline_read_as_boxed_again() {
    let dom = DomHandle::new(
        "<!DOCTYPE html><table><tr id=r><td id=c><div style=\"height:40px\">x</div></td></tr></table>\
         <p><span id=s>inline <span style=\"display:inline-block;width:70px\">atomic</span></span></p>",
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let r = dom.query_selector("#r").unwrap() as u32;
    let s = dom.query_selector("#s").unwrap() as u32;

    assert!(dom.set_attribute(r, "style", "display:none"));
    assert!(dom.set_attribute(s, "style", "display:none"));
    dom.resolve_layout();
    assert!(dom.set_attribute(r, "style", ""));
    assert!(dom.set_attribute(s, "style", ""));
    dom.resolve_layout();

    let doc = dom.doc_for_test().borrow();
    for (id, what) in [(r, "row"), (s, "flattened inline")] {
        let node = dom.resolve_node_id(id).expect("mapped node");
        use ::style::values::specified::box_::{DisplayInside, DisplayOutside};
        let styles = doc
            .primary_styles(node)
            .expect("shown element has computed style");
        let display = *styles.get_box().get_display();
        assert!(
            !(display.outside() == DisplayOutside::None && display.inside() == DisplayInside::None),
            "the shown {what} still records display:none"
        );
    }
}

/// A flattened inline that becomes visible must keep the layout parent the collect gave it. The
/// sweep that cleared dropped links used to run after the collect and took that link away, so
/// every geometry read on the node answered an empty rect.
#[test]
fn a_shown_flattened_inline_keeps_its_layout_parent() {
    let dom = DomHandle::new(
        "<!DOCTYPE html><div id=r><span id=x style=\"display:none\">Hello</span></div>",
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let r = dom.query_selector("#r").unwrap() as u32;
    let x = dom.query_selector("#x").unwrap() as u32;
    assert!(dom.set_attribute(x, "style", ""));
    dom.resolve_layout();

    {
        let doc = dom.doc_for_test().borrow();
        let x_node = dom.resolve_node_id(x).expect("mapped node");
        let r_node = dom.resolve_node_id(r).expect("mapped node");
        let tree = doc.layout.fragments();
        let frag_id = tree
            .inline_fragment_for_node(x_node)
            .expect("the shown inline has an inline fragment");
        let parent = tree.get(frag_id).and_then(|fragment| fragment.node_id);
        assert_eq!(
            parent,
            Some(r_node),
            "the shown inline lost its layout parent"
        );
    }
    let rect = dom.test_bounding_rect(x);
    assert!(
        rect.2 > 0.0 && rect.3 > 0.0,
        "the shown inline reports no geometry: {rect:?}"
    );
}
