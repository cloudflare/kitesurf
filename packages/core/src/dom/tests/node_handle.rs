// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::{DomHandle, NodeHandleMap, NodeId};

/// Frees a node and its slot, as a script dropping it does; returns whether it
/// was there.
fn remove_and_drop(dom: &DomHandle, id: NodeId) -> bool {
    dom.doc
        .borrow_mut()
        .remove_and_drop_node_with(id, &mut |_: NodeId| {})
}

#[test]
fn external_handle_does_not_alias_a_reused_slot() {
    let dom = DomHandle::new("<p>seed</p>", "https://example.test/");
    assert_eq!(dom.document_node_id(), 0);
    let stale_handle = dom.create_element("div");
    let stale_id = dom.resolve_node_id(stale_handle).expect("mapped node");

    assert!(remove_and_drop(&dom, stale_id));

    let live_handle = dom.create_element("span");
    let live_id = dom
        .resolve_node_id(live_handle)
        .expect("mapped replacement");

    assert_eq!(stale_id.index(), live_id.index());
    assert_ne!(stale_id, live_id);
    assert!(live_handle > stale_handle);
    assert_eq!(
        dom.node_handles
            .borrow()
            .external_for_opaque(live_id.raw() as usize),
        Some(live_handle)
    );

    assert!(dom.set_attribute(live_handle, "data-live", "yes"));
    assert_eq!(
        dom.outer_html(live_handle),
        "<span data-live=\"yes\"></span>"
    );

    assert!(!dom.set_attribute(stale_handle, "data-stale", "no"));
    assert_eq!(dom.outer_html(stale_handle), "");
    assert_eq!(dom.resolve_node_id(stale_handle), Some(stale_id));

    let mut handles = dom.node_handles.borrow_mut();
    assert_eq!(handles.existing_external(stale_id), Some(stale_handle));
    assert_eq!(handles.external_for(stale_id), stale_handle);
    assert_eq!(
        handles.external_for_opaque(live_id.raw() as usize),
        Some(live_handle)
    );
    // An opaque key carries the generation, so a slot-only key names nothing.
    assert_eq!(handles.external_for_opaque(live_id.index() as usize), None);
    handles.retire(live_id);
    assert_eq!(handles.resolve(live_handle), None);
    assert_eq!(handles.resolve(stale_handle), Some(stale_id));
    assert_eq!(handles.existing_external(stale_id), Some(stale_handle));
    assert_eq!(handles.external_for_opaque(live_id.raw() as usize), None);
    assert_eq!(handles.external_for_opaque(stale_id.index() as usize), None);
    assert_eq!(
        handles.external_for_opaque(stale_id.raw() as usize),
        Some(stale_handle)
    );
    handles.retire(stale_id);
    assert_eq!(handles.resolve(stale_handle), None);
}

#[test]
fn retiring_a_displaced_generation_keeps_the_latest_handle_registered() {
    let dom = DomHandle::new("", "https://example.test/");
    let old = dom.create_element("div");
    let old_id = dom.resolve_node_id(old).expect("mapped old node");
    assert!(remove_and_drop(&dom, old_id));

    let live = dom.create_element("span");
    let live_id = dom.resolve_node_id(live).expect("mapped replacement");
    assert_eq!(old_id.index(), live_id.index());

    let mut handles = dom.node_handles.borrow_mut();
    handles.retire(old_id);
    assert_eq!(handles.resolve(old), None);
    assert_eq!(handles.resolve(live), Some(live_id));
    assert_eq!(handles.existing_external(live_id), Some(live));
    assert_eq!(
        handles.external_for_opaque(live_id.raw() as usize),
        Some(live)
    );
}

#[test]
fn seeded_handles_keep_tree_iteration_order_with_dense_storage() {
    let html = "<span>x</span>".repeat(512);
    let dom = DomHandle::new(&html, "https://example.test/");
    let doc = dom.doc.borrow();
    let handles = dom.node_handles.borrow();
    let root = doc.root();
    let expected: Vec<_> = std::iter::once(root)
        .chain(doc.iter_nodes().map(|(id, _)| id).filter(|&id| id != root))
        .collect();

    for (external, id) in expected.into_iter().enumerate() {
        assert_eq!(handles.resolve(external as u32), Some(id));
        assert_eq!(handles.existing_external(id), Some(external as u32));
    }
    assert_eq!(handles.identity.len(), doc.node_count());
    assert!(handles.dynamic_forward.is_empty() && handles.latest_dynamic.is_empty());
}

#[test]
fn seeded_handles_name_their_slots_across_freed_slots() {
    let html = format!("<i id=gap></i>{}", "<span>x</span>".repeat(512));
    let dom = DomHandle::new(&html, "https://example.test/");
    let gap = dom.query_selector("#gap").expect("gap node") as u32;
    assert!(dom.drop_node(gap));
    let doc = dom.doc.borrow();
    let slots = doc.iter_nodes().map(|(id, _)| id.index() as usize).max();
    assert!(slots.expect("document root") + 1 > doc.node_count());

    let handles = NodeHandleMap::seeded(&doc);
    assert_eq!(
        handles.resolve(gap),
        None,
        "the freed slot's handle names nothing"
    );
    for (id, _) in doc.iter_nodes() {
        let external = handles.existing_external(id).expect("seeded node");
        assert_eq!(external, id.index());
        assert_eq!(handles.resolve(external), Some(id));
    }
    assert_eq!(handles.next_dynamic, NodeHandleMap::DYNAMIC_BASE);
    assert!(handles.identity.len() > doc.node_count());
    drop(doc);
}

#[test]
fn seeding_a_slot_past_its_first_version_names_that_version() {
    let html = format!("<i id=gap></i>{}", "<span>x</span>".repeat(64));
    let dom = DomHandle::new(&html, "https://example.test/");
    let gap = dom.query_selector("#gap").expect("gap node") as u32;
    let gap_id = dom.resolve_node_id(gap).expect("seeded id");

    assert!(dom.drop_node(gap));
    let reused = dom.create_element("b");
    let reused_id = dom.resolve_node_id(reused).expect("mapped node");
    assert_eq!(gap_id.index(), reused_id.index(), "the slot is reused");
    assert_ne!(gap_id, reused_id, "at a later version");

    let doc = dom.doc.borrow();
    let mut handles = NodeHandleMap::seeded(&doc);
    for (id, _) in doc.iter_nodes() {
        let external = handles.existing_external(id).expect("seeded node");
        assert_eq!(external, id.index());
        assert_eq!(handles.resolve(external), Some(id));
    }
    assert_eq!(
        handles.identity.other.len(),
        1,
        "only the reused slot is stored apart"
    );

    handles.retire(reused_id);
    assert_eq!(handles.resolve(gap), None);
    assert!(handles.identity.other.is_empty());
    let next = doc
        .iter_nodes()
        .map(|(id, _)| id)
        .find(|&id| id != reused_id && id != doc.root());
    let next = next.expect("another node");
    assert_eq!(handles.resolve(next.index()), Some(next));
    drop(doc);
}

#[test]
fn a_reused_seeded_slot_keeps_both_generations_apart() {
    // An empty element frees one slot, which the next node then reuses.
    let dom = DomHandle::new("<p id=old></p><p>b</p>", "https://example.test/");
    let old = dom.query_selector("#old").expect("seeded node") as u32;
    let old_id = dom.resolve_node_id(old).expect("seeded id");
    assert!(remove_and_drop(&dom, old_id));
    let live = dom.create_element("div");
    let live_id = dom.resolve_node_id(live).expect("mapped replacement");
    assert_eq!(old_id.index(), live_id.index(), "the slot is reused");
    assert_ne!(old, live);

    let mut handles = dom.node_handles.borrow_mut();
    assert_eq!(handles.existing_external(old_id), Some(old));
    assert_eq!(handles.existing_external(live_id), Some(live));
    assert_eq!(
        handles.external_for_opaque(live_id.raw() as usize),
        Some(live)
    );

    handles.retire(live_id);
    assert_eq!(handles.resolve(live), None);
    assert_eq!(handles.resolve(old), Some(old_id));
    assert_eq!(handles.existing_external(old_id), Some(old));
    assert_eq!(
        handles.latest_dynamic(old_id.index() as usize),
        None,
        "the displaced seeded handle does not become the slot's latest again"
    );

    handles.retire(old_id);
    assert_eq!(handles.resolve(old), None);
    assert!(
        handles.latest_dynamic.is_empty()
            && handles.dynamic_forward.is_empty()
            && handles.displaced.is_empty()
    );
}

#[test]
fn untouched_cloned_nodes_return_none_and_touched_gen1_use_identity() {
    let dom = DomHandle::new(
        "<div id=row><span>a</span><b>b</b></div>",
        "https://example.test/",
    );
    let row = dom.query_selector("#row").expect("row") as u32;
    let clone = dom.deep_clone_node(row);
    let clone_id = dom.resolve_node_id(clone).expect("mapped clone");
    let doc = dom.doc.borrow();
    let child = doc
        .links(clone_id)
        .and_then(|links| links.first_child())
        .expect("cloned child");
    let mut handles = dom.node_handles.borrow_mut();
    let seeded = handles.identity.len();

    assert_eq!(handles.existing_external(child), None);
    assert_eq!(handles.resolve(child.index()), None);

    let external = handles.external_for(child);
    assert_eq!(external, child.index());
    assert!(external < NodeHandleMap::DYNAMIC_BASE);
    assert_eq!(handles.resolve(external), Some(child));
    assert_eq!(handles.existing_external(child), Some(external));

    for i in 0..64 {
        let slot = seeded + i * 10;
        let id = NodeId::from_parts(slot as u32, 1).expect("gapped gen-1 id");
        let external = handles.external_for(id);
        assert_eq!(external as usize, slot);
        assert!(external < NodeHandleMap::DYNAMIC_BASE);
        assert_eq!(handles.resolve(external), Some(id));
        assert_eq!(handles.existing_external(id), Some(external));
    }
    assert!(handles.dynamic_forward.is_empty() && handles.latest_dynamic.is_empty());
}

#[test]
fn rolling_million_dynamic_handles_stays_bounded_with_pinned_old_node() {
    let dom = DomHandle::new("", "https://example.test/");
    let mut handles = dom.node_handles.borrow_mut();
    let seeded = handles.identity.len();
    let pinned = NodeId::from_parts(seeded as u32, 2).expect("pinned node id");
    let pinned_ext = handles.external_for(pinned);
    assert_eq!(handles.resolve(pinned_ext), Some(pinned));
    assert_eq!(handles.existing_external(pinned), Some(pinned_ext));

    const RING: usize = 1000;
    let mut active: Vec<Option<(NodeId, u32)>> = vec![None; RING];
    for i in 0..1_000_000usize {
        let index = i % RING;
        if let Some((old_id, old_ext)) = active[index] {
            handles.retire(old_id);
            assert_eq!(handles.resolve(old_ext), None);
        }
        let slot = seeded + 1 + index;
        let generation = (i % 254 + 2) as u8;
        let id = NodeId::from_parts(slot as u32, generation).expect("node id");
        let ext = handles.external_for(id);
        assert!((NodeHandleMap::DYNAMIC_BASE..=NodeHandleMap::MAX_EXTERNAL).contains(&ext));
        assert_eq!(handles.resolve(ext), Some(id));
        assert_eq!(handles.existing_external(id), Some(ext));
        active[index] = Some((id, ext));
    }

    assert_eq!(handles.resolve(pinned_ext), Some(pinned));
    assert_eq!(handles.existing_external(pinned), Some(pinned_ext));
    for (id, ext) in active.into_iter().flatten() {
        assert_eq!(handles.resolve(ext), Some(id));
        assert_eq!(handles.existing_external(id), Some(ext));
    }
    assert!(
        handles.dynamic_bytes() <= 32 * 1024,
        "dynamic handles held {} bytes",
        handles.dynamic_bytes()
    );
}

#[test]
fn unseeded_internal_id_is_a_dynamic_mapping_not_a_seed_tombstone() {
    let dom = DomHandle::new("", "https://example.test/");
    let mut handles = dom.node_handles.borrow_mut();
    let invalid = NodeId::from_raw(1).expect("raw id");
    assert_eq!(invalid.raw(), 1);

    let external = handles.external_for(invalid);
    assert_eq!(handles.resolve(external), Some(invalid));
    assert_eq!(handles.existing_external(invalid), Some(external));

    handles.retire(invalid);
    assert_eq!(handles.resolve(external), None);
}

#[test]
fn out_of_range_slots_do_not_expand_the_dense_reverse_index() {
    let dom = DomHandle::new("", "https://example.test/");
    let mut handles = dom.node_handles.borrow_mut();
    let identity_len = handles.identity.len();
    let slot = (1u32 << 24) - 2;
    let older = NodeId::from_parts(slot, 1).expect("older node id");
    let newer = NodeId::from_parts(slot, 2).expect("newer node id");

    let old_external = handles.external_for(older);
    let new_external = handles.external_for(newer);
    assert_eq!(handles.identity.len(), identity_len);
    assert_eq!(handles.resolve(old_external), Some(older));
    assert_eq!(handles.existing_external(older), Some(old_external));
    assert_eq!(handles.existing_external(newer), Some(new_external));

    handles.retire(newer);
    assert_eq!(handles.resolve(old_external), Some(older));
    assert_eq!(handles.external_for_opaque(slot as usize), None);
    handles.retire(older);
    assert!(handles.latest_dynamic.is_empty());
    assert!(handles.dynamic_forward.is_empty());
    assert!(handles.displaced.is_empty());
}

#[test]
fn stale_handle_matches_and_closest_do_not_error() {
    let dom = DomHandle::new(
        "<div id=host><a id=link>x</a></div>",
        "https://example.test/",
    );
    let link = dom.query_selector("#link").unwrap() as u32;
    let link_id = dom.resolve_node_id(link).expect("mapped link");
    assert!(dom.matches_in_subtree(link, "a").unwrap());

    assert!(remove_and_drop(&dom, link_id));

    assert!(!dom
        .matches_in_subtree(link, "actions-caches-filter")
        .unwrap());
    assert_eq!(dom.closest_in_tree(link, "div").unwrap(), -1);
    assert!(dom
        .query_selector_all_in_subtree(link, "*")
        .unwrap()
        .is_empty());
}

#[test]
fn matches_in_subtree_bytes_decodes_utf8_and_rejects_invalid_bytes() {
    let dom = DomHandle::new(
        "<div id=host><a id=link title=\"caf\u{e9}\">x</a></div>",
        "https://example.test/",
    );
    let link = dom.query_selector("#link").unwrap() as u32;

    assert!(dom.matches_in_subtree_bytes(link, b"a").unwrap());
    assert!(dom
        .matches_in_subtree_bytes(link, "a[title=\"caf\u{e9}\"]".as_bytes())
        .unwrap());
    assert!(!dom.matches_in_subtree_bytes(link, b"div > span").unwrap());
    // Invalid UTF-8 is not a selector, and must not match.
    assert!(!dom.matches_in_subtree_bytes(link, &[0xff, 0xfe]).unwrap());
}

#[test]
fn stale_checkbox_handle_returns_false_before_snapshot() {
    let dom = DomHandle::new("", "https://example.test/");
    let stale_handle = dom.create_element("input");
    let stale_id = dom.resolve_node_id(stale_handle).expect("mapped input");

    assert!(remove_and_drop(&dom, stale_id));

    let replacement = dom.create_element("input");
    let replacement_id = dom
        .resolve_node_id(replacement)
        .expect("mapped replacement");
    assert_eq!(stale_id.index(), replacement_id.index());
    assert_ne!(stale_id, replacement_id);
    assert!(!dom.set_checkbox_checked(stale_handle, true));
    assert!(dom.set_checkbox_checked(replacement, true));
}

#[test]
fn drop_node_frees_unwrapped_text_without_reusing_external_handle() {
    let dom = DomHandle::new("<div id=parent></div>", "https://example.test/");
    let parent = dom.query_selector("#parent").expect("parent found") as u32;
    let text = dom.create_text_node("discarded");
    assert!(dom.append_child_node(parent, text));
    let before_drop = dom.node_count();

    assert!(dom.drop_node(text));
    assert_eq!(dom.node_count(), before_drop - 1);
    assert!(dom.child_ids(parent).is_empty());
    assert!(!dom.drop_node(text), "a dropped external handle is stale");
    assert_eq!(dom.resolve_node_id(text), None);

    let replacement = dom.create_text_node("replacement");
    assert!(replacement > text, "external handles are never reused");
}

#[test]
fn detached_text_survives_until_explicitly_dropped() {
    let dom = DomHandle::new("<div id=parent></div>", "https://example.test/");
    let parent = dom.query_selector("#parent").expect("parent found") as u32;
    let text = dom.create_text_node("held");
    assert!(dom.append_child_node(parent, text));
    let before_remove = dom.node_count();

    assert!(dom.remove_node(text));
    assert_eq!(dom.node_count(), before_remove);
    assert_eq!(dom.text_content(text), "held");
    assert!(dom.drop_node(text));
    assert_eq!(dom.node_count(), before_remove - 1);
}

#[test]
fn dropping_a_subtree_retires_descendant_handle_metadata() {
    let dom = DomHandle::new("", "https://example.test/");
    let parent = dom.create_element("div");
    let child = dom.create_element("span");
    let parent_id = dom.resolve_node_id(parent).expect("mapped parent");
    let child_id = dom.resolve_node_id(child).expect("mapped child");
    assert!(dom.append_child_node(parent, child));

    assert!(dom.drop_node(parent));
    assert_eq!(dom.resolve_node_id(parent), None);
    assert_eq!(dom.resolve_node_id(child), None);
    let handles = dom.node_handles.borrow();
    assert_eq!(handles.existing_external(parent_id), None);
    assert_eq!(handles.existing_external(child_id), None);
    assert_eq!(handles.external_for_opaque(parent_id.raw() as usize), None);
    assert_eq!(handles.external_for_opaque(child_id.raw() as usize), None);
}

#[test]
fn dropping_a_host_retires_shadow_tree_handle_metadata() {
    let dom = DomHandle::new("", "https://example.test/");
    let host = dom.create_element("div");
    let root = dom.attach_shadow(host, "open") as u32;
    let child = dom.create_element("span");
    let root_id = dom.resolve_node_id(root).expect("mapped shadow root");
    let child_id = dom.resolve_node_id(child).expect("mapped shadow child");
    assert!(dom.append_child_node(root, child));

    assert!(dom.drop_node(host));
    assert_eq!(dom.resolve_node_id(root), None);
    assert_eq!(dom.resolve_node_id(child), None);
    let handles = dom.node_handles.borrow();
    assert_eq!(handles.existing_external(root_id), None);
    assert_eq!(handles.existing_external(child_id), None);
}

/// A document whose boxes are laid out, so node drop paths see live layout links.
fn resolved_dom(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

#[test]
fn dropping_a_parent_after_a_child_moved_out_keeps_no_link_to_its_slot() {
    // Moving the child leaves its layout parent pointing at `#p`; dropping `#p` frees that
    // slot, and dropping the child must not read it.
    let dom =
        resolved_dom("<!DOCTYPE html><body><div id=host><div id=p><span id=c>x</span></div></div>");
    let host = dom.query_selector("#host").expect("host") as u32;
    let parent = dom.query_selector("#p").expect("parent") as u32;
    let child = dom.query_selector("#c").expect("child") as u32;

    assert!(dom.insert_before_node(host, child, 0));
    assert!(dom.drop_node(parent));
    assert!(dom.drop_node(child));
}

#[test]
fn removing_a_child_from_an_inline_parent_keeps_no_link_to_its_slot() {
    // The inline layout does not list the child in `layout_children`, so only the removal
    // itself can clear the child's layout parent.
    let dom = resolved_dom("<!DOCTYPE html><body><span id=p><b id=c>x</b></span>");
    let parent = dom.query_selector("#p").expect("parent") as u32;
    let child = dom.query_selector("#c").expect("child") as u32;

    assert!(dom.remove_node(child));
    assert!(dom.drop_node(parent));
    assert!(dom.drop_node(child));
}

#[test]
fn dropping_a_resolved_subtree_keeps_no_link_to_a_freed_slot() {
    // The drop removes the parent before its children, so a child's parent link names a freed
    // slot by then. The text sits in an anonymous block, so its layout parent differs from its
    // DOM parent and the wrapper check reads both.
    let dom = resolved_dom("<!DOCTYPE html><body><div id=p><p style='height:10px'></p>hello</div>");
    let parent = dom.query_selector("#p").expect("parent") as u32;

    assert!(dom.drop_node(parent));
}

#[test]
fn appending_to_a_text_node_that_set_node_text_dropped_returns_false() {
    // set_node_text replaces a non-text node's children, which drops its old text node without
    // retiring the handle, so resolve still yields an id the tree no longer holds.
    let dom = DomHandle::new(
        "<!doctype html><style id=s>a{}</style>",
        "https://example.test/",
    );
    let style = dom.query_selector("#s").expect("style") as u32;
    let text = dom.child_id_at(style, 0) as u32;
    assert!(text > 0);

    assert!(dom.set_node_text(style, "b{}"));
    assert!(!dom.append_node_text(text, "c{}"));
}

#[test]
fn leaf_parent_mutations_return_false_without_panicking_or_orphaning() {
    let dom = DomHandle::new(
        "<p id=p>hi</p><!--c--><b id=b>x</b>",
        "https://example.test/",
    );
    let body = dom.query_selector("body").expect("body") as u32;
    let p = dom.query_selector("#p").expect("p") as u32;
    let text = dom.child_id_at(p, 0) as u32;
    let comment = dom.child_id_at(body, 1) as u32;
    let bold = dom.query_selector("#b").expect("b") as u32;

    assert!(!dom.append_child_node(text, bold));
    assert!(!dom.insert_before_node(text, bold, 0));
    assert!(!dom.append_child_node(comment, bold));
    assert_eq!(dom.parent_id(bold), body as i32);
    assert_eq!(dom.query_selector("#b").unwrap(), bold as i32);

    assert_eq!(dom.parent_id(bold), body as i32);
    assert_eq!(dom.query_selector("#b").unwrap(), bold as i32);
}
