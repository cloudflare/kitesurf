// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Differential tests for the paged linear-memory DOM topology table.

use crate::dom::topology::{
    FLAG_CHILDREN_UNMINTED, FLAG_HAS_ATTRS, FLAG_HAS_ID, FLAG_HAS_SHADOW, FLAG_IS_RESOURCE,
    FLAG_IS_TEMPLATE, FLAG_NODE_TYPE_MASK, HDR_EPOCH, HDR_SHADOW_COUNT, OFF_CHILD_COUNT,
    OFF_CHILD_ELEM_COUNT, OFF_FIRST_CHILD, OFF_FLAGS, OFF_LAST_CHILD, OFF_NEXT_SIBLING, OFF_PARENT,
    OFF_PREV_SIBLING, TOPO_NONE, TOPO_PAGE_WORDS, TOPO_UNMINTED,
};
use crate::DomHandle;

fn assert_topology_matches_dom(dom: &DomHandle, ids: &[u32]) {
    assert!(dom.sync_topology_for_test());
    for &id in ids {
        let entry = dom
            .topology_entry_for_test(id)
            .unwrap_or_else(|| panic!("missing topology slot for node {id}"));

        let expected_parent = dom.parent_id(id);
        let actual_parent = if entry[OFF_PARENT] == TOPO_NONE {
            -1
        } else {
            entry[OFF_PARENT] as i32
        };
        assert_eq!(actual_parent, expected_parent, "parent mismatch for {id}");

        let expected_count = dom.child_count(id);
        assert_eq!(
            entry[OFF_CHILD_COUNT], expected_count,
            "childCount for {id}"
        );

        let expected_elem_count = dom.child_element_count(id);
        assert_eq!(
            entry[OFF_CHILD_ELEM_COUNT], expected_elem_count,
            "childElementCount for {id}"
        );

        // Walk children via firstChild -> nextSibling and verify exact match with childIds.
        let expected_kids = dom.child_ids(id);
        let mut walked = Vec::new();
        let mut cur = entry[OFF_FIRST_CHILD];
        let mut prev = TOPO_NONE;
        while cur != TOPO_NONE {
            let c_entry = dom.topology_entry_for_test(cur).expect("child slot");
            assert_eq!(c_entry[OFF_PARENT], id, "child {cur} parent mismatch");
            assert_eq!(c_entry[OFF_PREV_SIBLING], prev, "child {cur} prev mismatch");
            walked.push(cur);
            prev = cur;
            cur = c_entry[OFF_NEXT_SIBLING];
        }
        assert_eq!(walked, expected_kids, "childIds walk mismatch for {id}");
        assert_eq!(entry[OFF_LAST_CHILD], prev, "lastChild mismatch for {id}");

        let has_id = (entry[OFF_FLAGS] & FLAG_HAS_ID) != 0;
        assert_eq!(
            has_id,
            dom.id_attribute(id).is_some(),
            "FLAG_HAS_ID mismatch for {id}"
        );
    }
}

#[test]
fn incremental_mutations_stay_in_sync_without_rebuilds() {
    let dom = DomHandle::new(
        "<!doctype html><html><body><ul id=\"list\"></ul></body></html>",
        "https://example.test/",
    );
    let list = dom.query_selector("#list").unwrap() as u32;
    assert!(dom.sync_topology_for_test());
    let initial_epoch = dom.topology_header_for_test()[HDR_EPOCH];
    assert_ne!(initial_epoch, 0);
    assert_eq!(dom.topology_header_for_test()[HDR_SHADOW_COUNT], 0);

    let li1 = dom.create_element("li");
    let li2 = dom.create_element("li");
    let li3 = dom.create_element("li");
    let txt = dom.create_text_node("hello");
    let cmt = dom.create_comment("note");

    assert!(dom.append_child_node(list, li1));
    assert!(dom.append_child_node(list, txt));
    assert!(dom.append_child_node(list, li3));
    assert!(dom.insert_before_node(list, li2, li3));
    assert!(dom.insert_before_node(list, cmt, li1));

    // All mutations fit in the initial page; epoch stays unchanged (no rebuild).
    assert_eq!(dom.topology_header_for_test()[HDR_EPOCH], initial_epoch);

    let tracked = [0, list, li1, li2, li3, txt, cmt];
    assert_topology_matches_dom(&dom, &tracked);

    // Reparenting li3 to the front updates both old and new sibling links in place.
    assert!(dom.insert_before_node(list, li3, cmt));
    assert_topology_matches_dom(&dom, &tracked);

    // Replacing li2 with a new span unlinks li2 and links span at li2's exact slot.
    let span = dom.create_element("span");
    assert!(dom.replace_child_node(span, li2));
    assert_topology_matches_dom(&dom, &[0, list, li1, li2, li3, txt, cmt, span]);

    // Removing and dropping nodes clears retired entries cleanly.
    assert!(dom.remove_node(cmt));
    assert!(dom.drop_node(txt));
    assert_topology_matches_dom(&dom, &[0, list, li1, li2, li3, cmt, span]);
    let dropped_entry = dom.topology_entry_for_test(txt).unwrap();
    assert_eq!(dropped_entry[OFF_FLAGS] & FLAG_NODE_TYPE_MASK, 0);
    assert_eq!(dropped_entry[OFF_PARENT], TOPO_NONE);
}

#[test]
fn attribute_resource_template_and_shadow_flags() {
    let dom = DomHandle::new(
        "<!doctype html><html><body><div id=\"host\"></div></body></html>",
        "https://example.test/",
    );
    let host = dom.query_selector("#host").unwrap() as u32;
    assert!(dom.sync_topology_for_test());

    let host_flags = dom.topology_entry_for_test(host).unwrap()[OFF_FLAGS];
    assert_ne!(host_flags & FLAG_HAS_ID, 0);
    assert_ne!(host_flags & FLAG_HAS_ATTRS, 0);

    let div = dom.create_element("div");
    let script = dom.create_element("script");
    let tpl = dom.create_element("template");
    assert_eq!(
        dom.topology_entry_for_test(div).unwrap()[OFF_FLAGS] & FLAG_HAS_ATTRS,
        0
    );
    assert_ne!(
        dom.topology_entry_for_test(script).unwrap()[OFF_FLAGS] & FLAG_IS_RESOURCE,
        0
    );
    assert_ne!(
        dom.topology_entry_for_test(tpl).unwrap()[OFF_FLAGS] & FLAG_IS_TEMPLATE,
        0
    );

    assert!(dom.set_attribute(div, "class", "todo"));
    let flags = dom.topology_entry_for_test(div).unwrap()[OFF_FLAGS];
    assert_ne!(flags & FLAG_HAS_ATTRS, 0);
    assert_eq!(flags & FLAG_HAS_ID, 0);

    assert!(dom.set_attribute(div, "id", "item-1"));
    assert_ne!(
        dom.topology_entry_for_test(div).unwrap()[OFF_FLAGS] & FLAG_HAS_ID,
        0
    );

    assert!(dom.remove_attribute(div, "id"));
    assert_eq!(
        dom.topology_entry_for_test(div).unwrap()[OFF_FLAGS] & FLAG_HAS_ID,
        0
    );
    assert_ne!(
        dom.topology_entry_for_test(div).unwrap()[OFF_FLAGS] & FLAG_HAS_ATTRS,
        0
    );

    assert!(dom.remove_attribute(div, "class"));
    assert_eq!(
        dom.topology_entry_for_test(div).unwrap()[OFF_FLAGS] & FLAG_HAS_ATTRS,
        0
    );

    // Shadow root attachment increments the monotonic shadow count and invalidates topology.
    let sr = dom.attach_shadow(host, "open");
    assert!(sr >= 0);
    assert_eq!(dom.topology_header_for_test()[HDR_EPOCH], 0);
    assert_eq!(dom.topology_header_for_test()[HDR_SHADOW_COUNT], 1);
    assert!(dom.sync_topology_for_test());
    assert_eq!(dom.topology_header_for_test()[HDR_SHADOW_COUNT], 1);
    assert_ne!(
        dom.topology_entry_for_test(host).unwrap()[OFF_FLAGS] & FLAG_HAS_SHADOW,
        0
    );
}

#[test]
fn bulk_inner_html_avoids_minting_handles_and_marks_unminted_children() {
    let dom = DomHandle::new(
        "<!doctype html><html><body><div id=\"box\"></div></body></html>",
        "https://example.test/",
    );
    let box_id = dom.query_selector("#box").unwrap() as u32;
    assert!(dom.sync_topology_for_test());
    let before_epoch = dom.topology_header_for_test()[HDR_EPOCH];

    let applied = dom
        .apply_ops(&format!(
            r#"[{{"kind":"setInnerHtml","node":{box_id},"html":"<p id=\"p1\">a</p><span>b</span>"}}]"#
        ))
        .unwrap();
    assert_eq!(applied, 1);
    assert_eq!(dom.topology_header_for_test()[HDR_EPOCH], 0);

    // Rebuilding keeps child counts accurate without minting handles for untouched children.
    assert!(dom.sync_topology_for_test());
    let after_epoch = dom.topology_header_for_test()[HDR_EPOCH];
    assert_ne!(after_epoch, 0);
    assert_ne!(after_epoch, before_epoch);

    let box_entry = dom.topology_entry_for_test(box_id).unwrap();
    assert_eq!(box_entry[OFF_CHILD_COUNT], 2);
    assert_eq!(box_entry[OFF_CHILD_ELEM_COUNT], 2);
    assert_eq!(box_entry[OFF_FIRST_CHILD], TOPO_UNMINTED);
    assert_eq!(box_entry[OFF_LAST_CHILD], TOPO_UNMINTED);
    assert_ne!(box_entry[OFF_FLAGS] & FLAG_CHILDREN_UNMINTED, 0);

    // Once JS touches the children and their text nodes and a rebuild runs, links resolve.
    let kids = dom.child_ids(box_id);
    assert_eq!(kids.len(), 2);
    let p_kids = dom.child_ids(kids[0]);
    let span_kids = dom.child_ids(kids[1]);
    assert_eq!(p_kids.len(), 1);
    assert_eq!(span_kids.len(), 1);
    assert!(dom.force_rebuild_topology_for_test());
    assert_eq!(
        dom.topology_entry_for_test(box_id).unwrap()[OFF_FLAGS] & FLAG_CHILDREN_UNMINTED,
        0
    );
    assert_topology_matches_dom(
        &dom,
        &[0, box_id, kids[0], kids[1], p_kids[0], span_kids[0]],
    );
}

#[test]
fn table_growth_bumps_epoch_and_preserves_links() {
    let dom = DomHandle::new(
        "<!doctype html><html><body><ul id=\"grow\"></ul></body></html>",
        "https://example.test/",
    );
    let ul = dom.query_selector("#grow").unwrap() as u32;
    assert!(dom.sync_topology_for_test());
    let initial_epoch = dom.topology_header_for_test()[HDR_EPOCH];

    // Exceed 256 external IDs so a second page is mapped and the epoch advances.
    let mut created = vec![0, ul];
    for _ in 0..300 {
        let li = dom.create_element("li");
        assert!(dom.append_child_node(ul, li));
        created.push(li);
    }

    let grown_epoch = dom.topology_header_for_test()[HDR_EPOCH];
    assert_ne!(grown_epoch, 0);
    assert_ne!(grown_epoch, initial_epoch);
    assert_topology_matches_dom(&dom, &created);
}

#[test]
fn paged_table_reclaims_dead_pages_after_churn() {
    let dom = DomHandle::new(
        "<!doctype html><html><body><div id=\"stage\"></div></body></html>",
        "https://example.test/",
    );
    let stage = dom.query_selector("#stage").unwrap() as u32;
    assert!(dom.sync_topology_for_test());

    // Create and drop 2,500 elements (> 8 pages) without any bulk mutation; on_drop marks dirty
    // automatically once dead slots cross the compaction threshold.
    for _ in 0..2500 {
        let el = dom.create_element("span");
        assert!(dom.append_child_node(stage, el));
        assert!(dom.drop_node(el));
    }
    assert_eq!(dom.topology_header_for_test()[HDR_EPOCH], 0);
    let survivor = dom.create_element("b");
    assert!(dom.append_child_node(stage, survivor));

    // The normal lazy sync compacts dead pages back down to only live ones.
    assert!(dom.sync_topology_for_test());
    assert!(
        dom.topology_data_words_for_test() <= 2 * TOPO_PAGE_WORDS,
        "expected at most 2 live pages, got {} words",
        dom.topology_data_words_for_test()
    );
    assert_topology_matches_dom(&dom, &[0, stage, survivor]);
}

#[test]
fn shadow_root_remove_and_replace_do_not_corrupt_host_light_children() {
    let dom = DomHandle::new(
        "<!doctype html><html><body><div id=\"host\"><span id=\"a\"></span><span id=\"b\"></span></div></body></html>",
        "https://example.test/",
    );
    let host = dom.query_selector("#host").unwrap() as u32;
    let a = dom.query_selector("#a").unwrap() as u32;
    let b = dom.query_selector("#b").unwrap() as u32;
    let shadow = dom.attach_shadow(host, "open");
    assert!(shadow >= 0);
    let shadow = shadow as u32;
    assert!(dom.sync_topology_for_test());

    // Removing a shadow root must mark dirty rather than unlinking host's light children.
    dom.remove_node(shadow);
    assert_eq!(dom.topology_header_for_test()[HDR_EPOCH], 0);
    assert!(dom.sync_topology_for_test());
    assert_topology_matches_dom(&dom, &[0, host, a, b]);
}

#[test]
fn minted_child_of_unminted_parent_marks_siblings_unminted() {
    let dom = DomHandle::new(
        "<!doctype html><html><body><div id=\"stage\"></div></body></html>",
        "https://example.test/",
    );
    let stage = dom.query_selector("#stage").unwrap() as u32;
    let applied = dom
        .apply_ops(&format!(
            r#"[{{"kind":"setInnerHtml","node":{stage},"html":"<div><span id=\"first\"></span><span id=\"second\"></span></div>"}}]"#
        ))
        .unwrap();
    assert_eq!(applied, 1);
    // Mint only #first so its innerHTML parent <div> stays unminted.
    let first = dom.query_selector("#first").unwrap() as u32;
    assert!(dom.sync_topology_for_test());

    let entry = dom.topology_entry_for_test(first).expect("first slot");
    assert_eq!(entry[OFF_PARENT], TOPO_UNMINTED);
    assert_eq!(entry[OFF_PREV_SIBLING], TOPO_UNMINTED);
    assert_eq!(entry[OFF_NEXT_SIBLING], TOPO_UNMINTED);
}

#[test]
fn select_reinsert_after_option_removal_marks_topology_dirty() {
    let dom = DomHandle::new(
        "<!doctype html><html><body><div id=\"box\"><select id=\"sel\"><option id=\"opt\">One</option></select></div></body></html>",
        "https://example.test/",
    );
    let box_id = dom.query_selector("#box").unwrap() as u32;
    let sel = dom.query_selector("#sel").unwrap() as u32;
    let opt = dom.query_selector("#opt").unwrap() as u32;
    assert!(dom.sync_topology_for_test());

    // Remove the option, then re-insert the select so flush-time sync_select_label_from_attrs
    // detaches the generated label text node without changing doc.tree().len().
    assert!(dom.remove_node(opt));
    assert!(dom.append_child_node(box_id, sel));
    assert_eq!(dom.topology_header_for_test()[HDR_EPOCH], 0);
    assert!(dom.sync_topology_for_test());
    assert_topology_matches_dom(&dom, &[0, box_id, sel]);
}
