use super::{
    Damage, Document, FormControlState, NodeId, NodeKind, SetAttrOutcome, TreeLinks, Viewport,
    NODE_STYLE_DIRTY,
};
use crate::element::{CaretHint, NamespaceId, ShadowRootMode, EL_CONTENTEDITABLE};
use crate::text_buf::TEXT_CHUNK_BYTES;
use markup5ever::{local_name, LocalName, Namespace, Prefix};
use std::mem::size_of;
use stylo_dom::ElementState;
use url::Url;

#[test]
fn size_budgets_hold() {
    assert_eq!(size_of::<NodeId>(), 4);
    assert_eq!(size_of::<Option<NodeId>>(), 4);
    assert_eq!(size_of::<TreeLinks>(), 24);
}

#[test]
fn element_text_and_attr_round_trip() {
    let mut doc = Document::new();
    let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.set_attr(div, LocalName::from("id"), NamespaceId::None, None, "hero");
    doc.set_attr(
        div,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "a b",
    );
    let txt = doc.create_text("hello");
    doc.append_text_in_place(txt, " world");
    doc.append_child(doc.root(), div);
    doc.append_child(div, txt);

    assert_eq!(doc.attr(div, &LocalName::from("id")), Some("hero"));
    assert_eq!(
        doc.element(div)
            .and_then(|e| e.id_str(&doc.attr_pool, &doc.strings)),
        Some("hero")
    );
    assert_eq!(
        doc.element(div).map(|e| e.classes(doc.attr_pool()).len()),
        Some(2)
    );
    assert_eq!(doc.text(txt), Some("hello world"));

    let shadow = doc.attach_shadow(div, ShadowRootMode::Open);
    assert!(shadow.is_some());
    assert_eq!(doc.element(div).and_then(|e| e.shadow_root()), shadow);
}

fn forward_children(doc: &Document, parent: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut cur = doc.links(parent).and_then(|links| links.first_child());
    while let Some(id) = cur {
        out.push(id);
        cur = doc.links(id).and_then(|links| links.next_sibling);
    }
    out
}

fn backward_children(doc: &Document, parent: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut cur = doc.last_child(parent);
    while let Some(id) = cur {
        out.push(id);
        cur = doc.prev_sibling(id);
    }
    out.reverse();
    out
}

fn assert_children(doc: &Document, parent: NodeId, expected: &[NodeId]) {
    assert_eq!(forward_children(doc, parent), expected);
    assert_eq!(backward_children(doc, parent), expected);
    assert_eq!(doc.last_child(parent), expected.last().copied());
    if let Some(&first) = expected.first() {
        assert_eq!(
            doc.links(first).and_then(|links| links.prev_sibling_raw),
            expected.last().copied()
        );
    } else {
        assert_eq!(
            doc.links(parent).and_then(|links| links.first_child()),
            None
        );
    }
    for (index, &child) in expected.iter().enumerate() {
        assert_eq!(
            doc.links(child).and_then(|links| links.parent),
            Some(parent)
        );
        assert_eq!(
            doc.prev_sibling(child),
            index.checked_sub(1).map(|prev| expected[prev])
        );
    }
}

#[test]
fn tree_append_insert_before_and_remove_keep_links_consistent() {
    let mut doc = Document::new();
    let root = doc.root();
    let first = doc.create_node(NodeKind::Element);
    let second = doc.create_node(NodeKind::Element);
    let middle = doc.create_node(NodeKind::Text);
    doc.append_child(root, first);
    doc.append_child(root, second);
    doc.insert_before(second, middle);

    assert_eq!(doc.links(first).and_then(|l| l.next_sibling), Some(middle));
    assert_eq!(doc.links(middle).and_then(|l| l.next_sibling), Some(second));
    assert_eq!(doc.prev_sibling(second), Some(middle));

    doc.remove_node(middle);
    assert_eq!(doc.links(first).and_then(|l| l.next_sibling), Some(second));
    assert!(doc.links(middle).is_none());
}

#[test]
fn circular_child_links_track_append_insert_and_detach() {
    let mut doc = Document::new();
    let root = doc.root();
    assert_children(&doc, root, &[]);
    let a = doc.create_node(NodeKind::Element);
    let b = doc.create_node(NodeKind::Element);
    let c = doc.create_node(NodeKind::Element);
    let d = doc.create_node(NodeKind::Element);
    let e = doc.create_node(NodeKind::Element);

    doc.append_child(root, a);
    assert_children(&doc, root, &[a]);
    assert_eq!(
        doc.links(a).and_then(|links| links.prev_sibling_raw),
        Some(a)
    );
    assert_eq!(doc.prev_sibling(a), None);

    doc.append_child(root, b);
    assert_children(&doc, root, &[a, b]);
    doc.append_child(root, c);
    assert_children(&doc, root, &[a, b, c]);

    doc.insert_before(a, d);
    assert_children(&doc, root, &[d, a, b, c]);
    doc.insert_before(b, e);
    assert_children(&doc, root, &[d, a, e, b, c]);

    doc.append_child(root, d);
    assert_children(&doc, root, &[a, e, b, c, d]);
    doc.insert_before(a, d);
    assert_children(&doc, root, &[d, a, e, b, c]);

    doc.detach_node(d);
    assert_children(&doc, root, &[a, e, b, c]);
    assert_eq!(doc.last_child(d), None);
    assert_eq!(doc.prev_sibling(d), None);
    assert_eq!(doc.links(d).and_then(|links| links.prev_sibling_raw), None);

    doc.remove_node(e);
    assert_children(&doc, root, &[a, b, c]);
    assert!(doc.links(e).is_none());

    doc.detach_node(c);
    assert_children(&doc, root, &[a, b]);
    doc.detach_node(a);
    assert_children(&doc, root, &[b]);
    doc.detach_node(b);
    assert_children(&doc, root, &[]);
}

#[test]
fn circular_child_links_track_remove_node_positions() {
    let mut doc = Document::new();
    let root = doc.root();
    let nodes: Vec<NodeId> = (0..4).map(|_| doc.create_node(NodeKind::Element)).collect();
    for &node in &nodes {
        doc.append_child(root, node);
    }
    assert_children(&doc, root, &nodes);

    doc.remove_node(nodes[0]);
    assert_children(&doc, root, &nodes[1..]);
    doc.remove_node(nodes[2]);
    assert_children(&doc, root, &[nodes[1], nodes[3]]);
    doc.remove_node(nodes[3]);
    assert_children(&doc, root, &[nodes[1]]);
    doc.remove_node(nodes[1]);
    assert_children(&doc, root, &[]);
}

#[test]
fn append_fresh_child_keeps_circular_links_without_damage() {
    let mut doc = Document::new();
    let root = doc.root();
    let nodes: Vec<NodeId> = (0..3).map(|_| doc.create_node(NodeKind::Element)).collect();
    doc.take_damage();
    for &node in &nodes {
        doc.append_fresh_child(root, node);
    }
    assert_children(&doc, root, &nodes);
    assert!(doc.damage().is_empty());
}

#[test]
fn damage_union_and_take() {
    let mut doc = Document::new();
    assert_eq!(doc.take_damage(), Damage::ALL);
    assert!(doc.damage().is_empty());
    doc.mark_damage(Damage::STYLE.union(Damage::PAINT));
    assert!(doc.damage().contains(Damage::STYLE));
    assert!(doc.damage().contains(Damage::PAINT));
    assert!(!doc.damage().contains(Damage::LAYOUT));
}

#[test]
fn node_id_packs_generation_and_index() {
    let id = NodeId::from_parts(0x00AB_CDEF, 7).expect("id fits");
    assert_eq!(id.index(), 0x00AB_CDEF);
    assert_eq!(id.generation(), 7);
    assert_eq!(NodeId::from_raw(id.raw()), Some(id));
    assert_eq!(NodeId::from_index(0).expect("zero index").generation(), 1);
    assert!(NodeId::from_index(0x0100_0000).is_none());
    assert!(NodeId::from_raw(0).is_none());
}

#[test]
fn node_limit_degrades_to_overflow_without_panicking() {
    let mut doc = Document::new();
    doc.set_node_limit(4);
    let ids: Vec<NodeId> = (0..8).map(|_| doc.create_node(NodeKind::Element)).collect();
    assert_eq!(doc.nodes.len(), 4);
    assert!(ids.contains(&NodeId::OVERFLOW));
    assert!(!doc.append_child(doc.root(), NodeId::OVERFLOW));
    doc.append_fresh_child(doc.root(), NodeId::OVERFLOW);
    let frag = doc.parse_fragment(
        "<p><span>x</span></p>",
        markup5ever::LocalName::from("div"),
        crate::element::NamespaceId::Html,
        false,
    );
    assert_eq!(frag, NodeId::OVERFLOW);
    assert!(doc.links(doc.root()).is_some());
    assert!(doc.nodes.len() <= 4);
    assert!(super::MAX_NODES < 0x0100_0000);
}

#[test]
fn removing_slotted_nodes_and_slot_keeps_slot_maps_and_generations_sound() {
    let mut doc = Document::new();
    let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let slot = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
    doc.append_child(shadow, slot);
    let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    doc.append_child(host, child);
    doc.resolve_styles();
    assert_eq!(doc.assigned_slot.get(&child), Some(&slot));
    assert_eq!(doc.slot_assignments.get(&slot), Some(&vec![child]));

    let old_slot_raw = slot.raw();
    let old_child_raw = child.raw();
    doc.remove_node(slot);
    doc.remove_node(child);
    assert!(doc.links(slot).is_none());
    assert!(doc.links(child).is_none());
    assert!(!doc.assigned_slot.contains_key(&child));
    assert!(!doc.slot_assignments.contains_key(&slot));

    let new_a = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let new_b = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    doc.append_child(host, new_a);
    doc.append_child(shadow, new_b);
    doc.resolve_styles();
    assert!(doc.links(slot).is_none());
    assert!(doc.links(child).is_none());
    assert_ne!(new_a.raw(), old_slot_raw);
    assert_ne!(new_b.raw(), old_child_raw);
    assert!(doc.links(new_a).is_some());
    assert!(doc.links(new_b).is_some());
}

#[test]
fn retired_node_slot_rejects_its_last_generation() {
    let mut doc = Document::new();
    let mut last = NodeId::OVERFLOW;
    for _ in 0..255 {
        let id = doc.create_node(NodeKind::Comment);
        doc.remove_node(id);
        // The id that the slot gives out next names no node yet.
        let next = NodeId::from_parts(id.index(), id.generation().wrapping_add(1));
        assert!(next.is_none_or(|next| doc.links(next).is_none()));
        last = id;
    }
    assert_eq!(last.generation(), u8::MAX);
    assert!(doc.links(last).is_none());
    assert!(doc.element(last).is_none());
    let fresh = doc.create_node(NodeKind::Comment);
    assert!(doc.links(fresh).is_some());
    assert_ne!(fresh.index(), last.index());
}

#[test]
fn append_and_insert_reject_cycles_and_non_childable_nodes() {
    let mut doc = Document::new();
    let root = doc.root();
    let parent = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    assert!(doc.append_child(root, parent));
    assert!(doc.append_child(parent, child));
    assert!(!doc.append_child(child, parent));
    assert!(!doc.append_child(parent, parent));
    assert!(!doc.append_child(root, root));
    let shadow = doc
        .attach_shadow(parent, ShadowRootMode::Open)
        .expect("shadow root");
    assert!(!doc.append_child(root, shadow));
    let template = doc.create_element(LocalName::from("template"), NamespaceId::Html, None);
    let contents = doc.create_node(NodeKind::Document);
    doc.element_mut(template)
        .expect("template element")
        .ensure_rare()
        .template_contents = Some(contents);
    assert!(doc.append_child(root, template));
    assert!(!doc.append_child(root, contents));
    let other = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
    assert!(doc.append_child(parent, other));
    assert!(!doc.insert_before(other, parent));
    assert!(!doc.insert_before(other, shadow));
    let inserted = doc.create_element(LocalName::from("em"), NamespaceId::Html, None);
    assert!(doc.insert_before(other, inserted));
    assert_eq!(doc.prev_sibling(other), Some(inserted));
}

#[test]
fn layout_dirty_bits_propagate_and_clear_only_dirty_nodes() {
    let mut doc = Document::new();
    let parent = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    let clean = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
    doc.append_child(doc.root(), parent);
    doc.append_child(parent, child);
    doc.append_child(parent, clean);
    doc.clear_all_layout_dirty();
    assert!(!doc.is_layout_dirty(child));
    assert!(!doc.has_dirty_layout_descendants(parent));
    assert!(!doc.is_layout_dirty(clean));

    doc.mark_layout_dirty(child);
    assert!(doc.is_layout_dirty(child));
    assert!(doc.has_dirty_layout_descendants(parent));
    assert!(doc.has_dirty_layout_descendants(doc.root()));
    assert!(!doc.is_layout_dirty(parent));
    assert!(!doc.is_layout_dirty(clean));
    assert!(!doc.has_dirty_layout_descendants(clean));

    doc.clear_all_layout_dirty();
    assert!(!doc.is_layout_dirty(child));
    assert!(!doc.has_dirty_layout_descendants(parent));
    assert!(!doc.has_dirty_layout_descendants(doc.root()));
    assert!(!doc.is_layout_dirty(clean));

    doc.mark_node_dirty(parent, false, true);
    assert!(doc.is_layout_dirty(parent));
    doc.clear_all_layout_dirty();
    assert!(!doc.is_layout_dirty(parent));
}

#[test]
fn a_changed_child_list_flags_the_parent_without_making_it_dirty() {
    let mut doc = Document::new();
    let element = |doc: &mut Document, name: &str| {
        doc.create_element(LocalName::from(name), NamespaceId::Html, None)
    };
    let body = element(&mut doc, "body");
    let [old, new] = [(); 2].map(|()| element(&mut doc, "div"));
    let [first, last, child] = [(); 3].map(|()| element(&mut doc, "p"));
    doc.append_child(doc.root(), body);
    for (parent, node) in [(body, old), (body, new), (old, first), (new, last)] {
        doc.append_child(parent, node);
    }
    let mut change = |label: &str, parents: &[NodeId], run: &dyn Fn(&mut Document)| {
        doc.clear_all_layout_dirty();
        run(&mut doc);
        for node in [body, old, new] {
            let is_flagged = node == body || parents.contains(&node);
            assert_eq!(
                doc.has_dirty_layout_descendants(node),
                is_flagged,
                "{label}"
            );
            assert!(!doc.is_layout_dirty(node), "{label}");
        }
        assert!(!doc.is_layout_dirty(first), "{label}");
        assert!(!doc.is_layout_dirty(last), "{label}");
    };
    change("append", &[old], &|doc| {
        doc.append_child(old, child);
    });
    change("move", &[old, new], &|doc| {
        doc.insert_before(last, child);
    });
    change("detach", &[new], &|doc| doc.detach_node(child));
    change("insert", &[old], &|doc| {
        doc.insert_before(first, child);
    });
    change("remove", &[old], &|doc| doc.remove_node(child));
}

#[test]
fn a_changed_child_list_makes_a_shadow_host_dirty() {
    let mut doc = Document::new();
    let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(doc.root(), host);
    doc.attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let child = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
    doc.clear_all_layout_dirty();
    doc.append_child(host, child);
    assert!(doc.is_layout_dirty(host));
    doc.clear_all_layout_dirty();
    doc.remove_node(child);
    assert!(doc.is_layout_dirty(host));
}

#[test]
fn compact_pools_reclaims_dead_text_and_attr_bytes_keeping_live_data() {
    let mut doc = Document::new();
    let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let text = doc.create_text("start");
    doc.append_child(doc.root(), div);
    doc.append_child(div, text);
    for i in 0..5000 {
        let attr_value = format!("value-{i:04}-padding-padding-padding");
        doc.set_attr(
            div,
            LocalName::from("data-i"),
            NamespaceId::None,
            None,
            &attr_value,
        );
        // Text that fits takes the place of the old one, so the old one has to go first.
        doc.set_text(text, "");
        let text_value = format!("text-{i:04}-padding-padding-padding");
        doc.set_text(text, &text_value);
    }
    doc.set_attr(
        div,
        LocalName::from("id"),
        NamespaceId::None,
        None,
        "live-id",
    );
    doc.set_text(text, "live text");
    let text_before = doc.text_buf.total_bytes();
    let strings_before = doc.strings.total_bytes();
    let attrs_before = doc.attr_pool.attrs.len();
    assert!(text_before > 50_000, "text_before={text_before}");
    assert!(strings_before > 100_000, "strings_before={strings_before}");

    doc.compact_text_buffer();
    doc.compact_attr_and_string_pools();

    assert_eq!(doc.text(text), Some("live text"));
    assert_eq!(doc.attr(div, &LocalName::from("id")), Some("live-id"));
    let data_i = doc
        .attr(div, &LocalName::from("data-i"))
        .expect("data-i live");
    assert!(data_i.starts_with("value-4999-"));
    assert_eq!(doc.attr_pool.attrs.len(), attrs_before);
    let text_after = doc.text_buf.total_bytes();
    let strings_after = doc.strings.total_bytes();
    assert!(text_after < 1024, "text_after={text_after}");
    assert!(strings_after < 1024, "strings_after={strings_after}");
    assert!(text_after * 10 < text_before);
    assert!(strings_after * 10 < strings_before);
    assert!(doc.outer_html(div).contains("live text"));
}

#[test]
fn a_parsed_page_is_copied_only_if_its_texts_reserve_far_more_than_they_need() {
    let row = "<p class='a b' title='a title of more than thirty-two bytes'>text</p>";
    let mut doc = Document::from_html(&row.repeat(3_000));
    let places = |doc: &Document| {
        let texts = doc
            .iter_nodes()
            .filter_map(|(_, links)| links.text_span())
            .map(|span| doc.text_buf.get(span).as_ptr())
            .collect::<Vec<_>>();
        (texts, doc.attr_pool.attrs.as_ptr())
    };
    let parsed = places(&doc);
    doc.settle_parsed_pools();
    assert!(places(&doc) == parsed, "nothing moved");
    assert_eq!(doc.attr_pool.added_bytes, 0);

    // The parser hands on a long text in pieces, and each may double what is reserved for it.
    // Large inline scripts are common, so this space is worth a copy.
    let script = "call(1);".repeat(150_000);
    let mut doc = Document::from_html(&format!("<script>{script}</script>{row}"));
    doc.settle_parsed_pools();
    let limit = script.len() + script.len() / 4 + 2 * super::TEXT_CHUNK_BYTES;
    let reserved = doc.text_buf.reserved_bytes();
    assert!(reserved <= limit, "{reserved} bytes for {}", script.len());
    let found = doc.query_selector(doc.root(), "script").expect("selector");
    let text = doc.last_child(found.expect("script")).expect("text");
    assert_eq!(doc.text(text), Some(script.as_str()));
}

/// What the pools of a small document may hold between compactions: the growth that is left
/// alone, a chunk that is being filled, and the live data.
const POOL_BOUND: usize = super::MIN_POOL_GROWTH + 2 * super::TEXT_CHUNK_BYTES;

fn write_attr(doc: &mut Document, node: NodeId, name: &str, value: &str) {
    assert!(doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value));
}

fn two_paragraphs() -> (Document, NodeId, NodeId) {
    let doc = Document::from_html(
        "<!doctype html><body>\
             <p id=target class='a b' title='a title of more than thirty-two bytes'>x</p>\
             <p id=other style='color: rgb(1, 2, 3); width: 10px'>y</p></body>",
    );
    let target = doc.get_element_by_id("target").expect("target");
    let other = doc.get_element_by_id("other").expect("other");
    (doc, target, other)
}

fn assert_two_paragraphs(doc: &Document, target: NodeId, other: NodeId) {
    assert_eq!(doc.get_element_by_id("target"), Some(target));
    assert_eq!(doc.get_element_by_id("other"), Some(other));
    let read = |node, name: &str| doc.attr(node, &LocalName::from(name));
    assert_eq!(
        read(target, "title"),
        Some("a title of more than thirty-two bytes")
    );
    assert_eq!(
        read(other, "style"),
        Some("color: rgb(1, 2, 3); width: 10px")
    );
    let found = doc.query_selector(doc.root(), "#other[style]");
    assert_eq!(found, Ok(Some(other)));
}

#[test]
fn style_writes_keep_the_string_pool_bounded() {
    let (mut doc, target, other) = two_paragraphs();
    let writes = 100_000;
    let (mut added, mut compactions) = (0, 0);
    for i in 0..writes {
        let value = format!("transform: translate({i}px, 0px); opacity: 0.5");
        let before = doc.strings.total_bytes();
        write_attr(&mut doc, target, "style", &value);
        added += value.len() + size_of::<super::TextSpan>();
        assert_eq!(
            doc.attr(target, &LocalName::from("style")),
            Some(value.as_str())
        );
        let reserved = doc.strings.reserved_bytes();
        assert!(reserved <= POOL_BOUND, "write {i}: {reserved} bytes");
        if doc.strings.total_bytes() < before {
            compactions += 1;
            assert_two_paragraphs(&doc, target, other);
            let classes = doc.query_selector(doc.root(), "#target.a.b");
            assert_eq!(classes, Ok(Some(target)));
        }
    }
    assert!(compactions > 0);
    let allowed = added / super::MIN_POOL_GROWTH + 1;
    assert!(compactions <= allowed, "{compactions} > {allowed}");
}

#[test]
fn class_and_presence_writes_keep_the_attribute_pool_bounded() {
    let (mut doc, target, other) = two_paragraphs();
    let hidden = LocalName::from("hidden");
    for i in 0..50_000 {
        let class = if i % 2 == 0 { "c d e" } else { "f g h" };
        write_attr(&mut doc, target, "class", class);
        write_attr(&mut doc, target, "hidden", "");
        assert!(doc.remove_attr(target, &hidden, NamespaceId::None));
        let bytes = doc.attr_pool_bytes();
        assert!(bytes <= POOL_BOUND, "write {i}: {bytes} bytes");
    }
    assert_two_paragraphs(&doc, target, other);
    let classes = doc.query_selector(doc.root(), "#target.f.g.h:not(.a, .c)");
    assert_eq!(classes, Ok(Some(target)));
    assert_eq!(doc.attr(target, &hidden), None);
}

#[test]
fn unchanged_writes_store_nothing_but_still_count_as_writes() {
    let (mut doc, target, other) = two_paragraphs();
    let style = "color: rgb(1, 2, 3); width: 10px";
    doc.resolve_styles();
    let bytes = doc.attr_pool_bytes();
    for _ in 0..1_000 {
        doc.take_damage();
        write_attr(&mut doc, other, "style", style);
        assert!(doc.damage().contains(Damage::STYLE));
        write_attr(&mut doc, target, "class", "a b");
        write_attr(&mut doc, target, "id", "target");
    }
    assert_eq!(doc.attr_pool_bytes(), bytes);
    doc.resolve_styles();
    assert_eq!(
        computed_color(&doc, other),
        style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0)
    );
    assert_two_paragraphs(&doc, target, other);
}

#[test]
fn pools_that_are_mostly_live_are_not_copied() {
    let mut doc = Document::new();
    let mut nodes = Vec::new();
    let mut stored = 0;
    for i in 0..10_000 {
        let node = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        write_attr(&mut doc, node, "title", &format!("{i:0100}"));
        let bytes = doc.strings.total_bytes();
        assert_eq!(bytes, stored + 100, "write {i}");
        stored = bytes;
        nodes.push(node);
    }
    for (i, &node) in nodes.iter().enumerate() {
        let title = doc.attr(node, &LocalName::from("title"));
        assert_eq!(title, Some(format!("{i:0100}").as_str()));
    }
}

#[test]
fn joined_texts_do_not_keep_a_chunk_each() {
    let mut doc = Document::new();
    let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(doc.root(), div);
    let joins = 200;
    let mut nodes = Vec::new();
    for i in 0..joins {
        let text = doc.create_text(&i.to_string());
        doc.append_child(div, text);
        nodes.push(text);
    }
    let mut compactions = 0;
    for &node in &nodes {
        assert!(doc.append_text_in_place(node, " more"));
        let joined = doc.text_buf.reserved_bytes();
        doc.release_scratch();
        let reserved = doc.text_buf.reserved_bytes();
        assert!(reserved <= super::MIN_POOL_GROWTH, "{reserved} bytes");
        compactions += usize::from(reserved < joined);
    }
    assert!(compactions <= joins / 3, "{compactions} compactions");
    for (i, &node) in nodes.iter().enumerate() {
        assert_eq!(doc.text(node), Some(format!("{i} more").as_str()));
    }
}

#[test]
fn document_remove_attr_updates_state_damage_and_inline_style() {
    use stylo_dom::ElementState;
    let mut doc = Document::new();
    let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
    doc.append_child(doc.root(), input);
    doc.set_attr(
        input,
        LocalName::from("required"),
        NamespaceId::None,
        None,
        "",
    );
    doc.set_attr(
        input,
        LocalName::from("style"),
        NamespaceId::None,
        None,
        "color: red",
    );
    doc.take_damage();
    assert!(doc.remove_attr(input, &LocalName::from("required"), NamespaceId::None));
    let damage = doc.damage();
    assert!(damage.contains(Damage::STYLE));
    assert!(damage.contains(Damage::CONSTRUCT_BOX));
    assert!(!damage.contains(Damage::COUNTERS));
    assert!(!damage.contains(Damage::SLOTS));
    let state = doc.element(input).expect("element").state();
    assert!(!state.contains(ElementState::REQUIRED));
    assert!(state.contains(ElementState::OPTIONAL_));

    doc.resolve_styles();
    assert!(doc
        .element(input)
        .expect("element")
        .inline_style()
        .is_some());
    assert!(doc.remove_attr(input, &LocalName::from("style"), NamespaceId::None));
    assert!(doc
        .element(input)
        .expect("element")
        .inline_style()
        .is_none());
    assert!(!doc.remove_attr(input, &LocalName::from("style"), NamespaceId::None));
}

#[test]
fn empty_text_set_text_toggles_construct_box() {
    let mut doc = Document::new();
    let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let text = doc.create_text("   ");
    doc.append_child(doc.root(), div);
    doc.append_child(div, text);
    doc.take_damage();
    assert!(doc.set_text(text, "hello"));
    assert!(doc.damage().contains(Damage::CONSTRUCT_BOX));
    doc.take_damage();
    assert!(doc.set_text(text, "world"));
    assert!(!doc.damage().contains(Damage::CONSTRUCT_BOX));
    doc.take_damage();
    assert!(doc.set_text(text, ""));
    assert!(doc.damage().contains(Damage::CONSTRUCT_BOX));
}

#[test]
fn only_text_in_the_place_of_other_text_keeps_the_boxes() {
    let mut doc = Document::new();
    let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let [first, second, third] = ["one", "two", "three"].map(|text| doc.create_text(text));
    doc.append_child(doc.root(), div);
    doc.append_child(div, first);
    doc.take_damage();
    let builds_boxes = |doc: &Document| {
        let damage = doc.damage();
        assert!(damage.contains(Damage::STYLE | Damage::LAYOUT | Damage::PAINT));
        damage.contains(Damage::CONSTRUCT_BOX) || damage.contains(Damage::COUNTERS)
    };
    doc.detach_node(first);
    assert!(builds_boxes(&doc), "the text is gone");
    doc.append_child(div, second);
    assert!(!builds_boxes(&doc), "another text took its place");
    doc.remove_node(second);
    doc.append_child(div, third);
    assert!(!builds_boxes(&doc));
    assert!(doc.replaced_texts().eq([(first, third)]));

    doc.detach_node(third);
    assert_eq!(doc.take_damage(), Damage::ALL);
    doc.append_child(div, first);
    assert!(builds_boxes(&doc), "a layout may have run without any text");
    doc.take_damage();
    doc.append_child(div, third);
    doc.take_damage();
    doc.detach_node(third);
    assert!(builds_boxes(&doc), "it was not the only child");
}

#[test]
fn dirty_nodes_are_found_once_and_only_in_the_document() {
    let mut doc = Document::from_html("<div><p>slotted</p></div>");
    let find = |doc: &Document, selector: &str| {
        let found = doc.query_selector(doc.root(), selector);
        found.expect("selector").expect("element")
    };
    let (host, slotted) = (find(&doc, "div"), find(&doc, "p"));
    let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
    assert!(doc.set_inner_html(shadow.expect("shadow"), "<section><slot></slot></section>"));
    doc.resolve_styles();
    doc.clear_all_layout_dirty();
    assert!(doc.layout_dirty_nodes().is_empty());
    let outside = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
    doc.mark_layout_dirty(outside);
    doc.mark_layout_dirty(slotted);
    assert_eq!(doc.layout_dirty_nodes(), [slotted]);
}

#[test]
fn lazy_style_subtree_dirty_defers_expansion_until_collection() {
    use crate::{NODE_STYLE_DESCENDANT_DIRTY, NODE_STYLE_DIRTY, NODE_STYLE_SUBTREE_DIRTY};
    let mut doc = Document::new();
    let mut parent = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(doc.root(), parent);
    let mut children = Vec::new();
    for _ in 0..64 {
        let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
        doc.append_child(parent, child);
        children.push(child);
        parent = child;
    }
    doc.clear_style_dirty();
    let top = doc
        .links(doc.root())
        .and_then(|links| links.first_child())
        .expect("top div");
    doc.mark_style_subtree_dirty(top);
    let top_flags = doc.links(top).expect("top").flags();
    assert_ne!(top_flags & NODE_STYLE_SUBTREE_DIRTY, 0);
    assert_ne!(top_flags & NODE_STYLE_DIRTY, 0);
    assert_ne!(
        doc.links(doc.root()).expect("root").flags() & NODE_STYLE_DESCENDANT_DIRTY,
        0
    );
    let deepest = *children.last().expect("deepest");
    assert_eq!(
        doc.links(deepest).expect("deepest").flags() & NODE_STYLE_DIRTY,
        0
    );
    let dirty = doc.collect_style_dirty_elements();
    assert_eq!(dirty.len(), 65);
    assert_ne!(
        doc.links(deepest).expect("deepest").flags() & NODE_STYLE_DIRTY,
        0
    );
    assert_eq!(
        doc.links(deepest).expect("deepest").flags() & NODE_STYLE_SUBTREE_DIRTY,
        0
    );
    doc.clear_style_dirty();
    assert_eq!(
        doc.links(deepest).expect("deepest").flags() & NODE_STYLE_DIRTY,
        0
    );
}

#[test]
fn template_contents_cleared_when_freed_directly() {
    let mut doc = Document::new();
    let template = doc.create_element(LocalName::from("template"), NamespaceId::Html, None);
    doc.append_child(doc.root(), template);
    let contents = doc.create_node(NodeKind::Document);
    doc.set_template_contents(template, Some(contents));
    assert_eq!(
        doc.element(template).and_then(|el| el.template_contents()),
        Some(contents)
    );
    doc.remove_node(contents);
    assert_eq!(
        doc.element(template).and_then(|el| el.template_contents()),
        None
    );
}

#[test]
fn contenteditable_and_fieldset_disabled_refresh_descendants() {
    use stylo_dom::ElementState;
    let mut doc = Document::new();
    let fieldset = doc.create_element(LocalName::from("fieldset"), NamespaceId::Html, None);
    let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
    doc.append_child(doc.root(), fieldset);
    doc.append_child(fieldset, input);
    doc.set_attr(
        fieldset,
        LocalName::from("disabled"),
        NamespaceId::None,
        None,
        "",
    );
    assert!(doc
        .element(input)
        .expect("input")
        .state()
        .contains(ElementState::DISABLED));
    assert!(doc.remove_attr(fieldset, &LocalName::from("disabled"), NamespaceId::None));
    assert!(doc
        .element(input)
        .expect("input")
        .state()
        .contains(ElementState::ENABLED));

    let editable = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let span = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    doc.append_child(doc.root(), editable);
    doc.append_child(editable, span);
    doc.set_attr(
        editable,
        LocalName::from("contenteditable"),
        NamespaceId::None,
        None,
        "true",
    );
    assert!(doc
        .element(span)
        .expect("span")
        .state()
        .contains(ElementState::READWRITE));
    assert!(doc.remove_attr(
        editable,
        &LocalName::from("contenteditable"),
        NamespaceId::None
    ));
    assert!(doc
        .element(span)
        .expect("span")
        .state()
        .contains(ElementState::READONLY));
}

#[test]
fn contenteditable_removed_last_attr_and_late_child_text_len() {
    let mut doc = Document::new();
    let body = doc.create_element(LocalName::from("body"), NamespaceId::Html, None);
    doc.append_child(doc.root(), body);
    let editable = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(body, editable);
    doc.set_attr(
        editable,
        LocalName::from("contenteditable"),
        NamespaceId::None,
        None,
        "true",
    );
    let late = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    doc.append_child(editable, late);
    assert!(doc.element(late).expect("late").flags & EL_CONTENTEDITABLE != 0);
    assert!(doc.remove_attr(
        editable,
        &LocalName::from("contenteditable"),
        NamespaceId::None
    ));
    assert!(!doc.has_contenteditable_attr());
    let after = doc.create_element(LocalName::from("em"), NamespaceId::Html, None);
    doc.append_child(editable, after);
    assert_eq!(
        doc.element(after).expect("after").flags & EL_CONTENTEDITABLE,
        0
    );
    assert_eq!(
        doc.element(late).expect("late").flags & EL_CONTENTEDITABLE,
        0
    );
    let short = doc.create_text("hi");
    let long = doc.create_text("more than seven bytes");
    assert_eq!(doc.text_len(short), 2);
    assert_eq!(doc.text_len(long), 21);
    assert_eq!(doc.text_len(editable), 0);
}

#[test]
fn fieldset_disabled_reaches_deep_descendant() {
    use stylo_dom::ElementState;
    let mut doc = Document::new();
    let fieldset = doc.create_element(LocalName::from("fieldset"), NamespaceId::Html, None);
    let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
    doc.append_child(doc.root(), fieldset);
    let mut parent = fieldset;
    for _ in 0..300 {
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(parent, div);
        parent = div;
    }
    doc.append_child(parent, input);
    doc.set_attr(
        fieldset,
        LocalName::from("disabled"),
        NamespaceId::None,
        None,
        "",
    );
    assert!(doc
        .element(input)
        .expect("input")
        .state()
        .contains(ElementState::DISABLED));
}

#[test]
fn style_epoch_tracks_every_stylesheet_mutation() {
    let mut doc = Document::new();
    let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
    let text = doc.create_text("p { color: red; }");
    doc.append_child(doc.root(), style);
    doc.append_child(style, text);
    let mut epoch = doc.style_epoch();
    doc.add_author_stylesheet("p { color: blue; }");
    assert!(doc.style_epoch() > epoch);
    epoch = doc.style_epoch();
    assert!(doc.set_text(text, "@font-face { font-family: a; src: url(a) }"));
    doc.settle_style_elements();
    assert!(doc.style_epoch() > epoch);
    epoch = doc.style_epoch();
    doc.add_shadow_stylesheet(shadow, "span { display: block; }");
    assert!(doc.style_epoch() > epoch);
    epoch = doc.style_epoch();
    let link = doc.create_element(LocalName::from("link"), NamespaceId::Html, None);
    doc.append_child(doc.root(), link);
    doc.add_linked_stylesheet(link, "em { color: green; }", None);
    assert!(doc.style_epoch() > epoch);
    epoch = doc.style_epoch();
    assert!(doc.remove_stylesheet_for_node(link));
    assert!(doc.style_epoch() > epoch);
    epoch = doc.style_epoch();
    doc.set_viewport(Viewport {
        width: 1024.0,
        height: 768.0,
        hidpi_scale: 1.0,
    });
    assert_eq!(doc.style_epoch(), epoch);
}

#[test]
fn has_style_elements_tracks_connected_styles() {
    let mut doc = Document::new();
    assert!(!doc.has_style_elements());
    let style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
    assert!(!doc.has_style_elements());
    doc.append_child(doc.root(), style);
    assert!(doc.has_style_elements());
    doc.detach_node(style);
    assert!(!doc.has_style_elements());
    doc.append_child(doc.root(), style);
    assert!(doc.has_style_elements());
    doc.remove_node(style);
    assert!(!doc.has_style_elements());

    let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let shadow_style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
    doc.append_child(shadow, shadow_style);
    assert!(doc.has_style_elements());
    doc.remove_node(host);
    assert!(!doc.has_style_elements());
}

#[test]
fn subtree_style_count_counts_leaf_nested_and_shadow_styles() {
    let mut doc = Document::new();
    let connected = |doc: &Document| {
        doc.rare_doc
            .as_ref()
            .map_or(0, |rare| rare.connected_style_elements)
    };
    let style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
    doc.append_child(doc.root(), style);
    assert_eq!(connected(&doc), 1);
    let outer = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let inner = doc.create_element(LocalName::from("section"), NamespaceId::Html, None);
    let nested = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
    doc.append_child(doc.root(), outer);
    doc.append_child(outer, inner);
    doc.append_child(inner, nested);
    assert_eq!(connected(&doc), 2);
    let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let shadow_style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
    doc.append_child(shadow, shadow_style);
    assert_eq!(connected(&doc), 3);
    doc.remove_node(host);
    assert_eq!(connected(&doc), 2);
}

#[test]
fn style_with_two_text_children_joins_rules() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body><div id='a'>a</div><div id='b'>b</div>\
             <div id='c'>c</div></body></html>",
    );
    let style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
    doc.append_child(doc.root(), style);
    let pad = "a{}\n".repeat(60);
    let first = doc.create_text(&format!("{pad}#a {{ color: rgb(1, 2, 3); }} #c {{ color:"));
    let second = doc.create_text(&format!(
        " rgb(1, 2, 3); }}\n{pad}#b {{ color: rgb(1, 2, 3); }}"
    ));
    doc.append_child(style, first);
    doc.append_child(style, second);
    assert!(doc.text(first).expect("first").len() >= 256);
    assert!(doc.text(second).expect("second").len() >= 256);
    doc.settle_style_elements();
    doc.resolve_styles();
    let color = style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0);
    for id in ["a", "b", "c"] {
        let node = doc.get_element_by_id(id).expect("element");
        assert_eq!(computed_color(&doc, node), color);
    }
}

#[test]
fn detached_contenteditable_and_disabled_fieldset_insert_refresh_descendants() {
    use stylo_dom::ElementState;
    let mut doc = Document::new();
    let body = doc.create_element(LocalName::from("body"), NamespaceId::Html, None);
    doc.append_child(doc.root(), body);

    let editable = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(body, editable);
    let detached = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let span = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    doc.append_child(detached, span);
    assert!(doc
        .element(span)
        .expect("span")
        .state()
        .contains(ElementState::READONLY));
    doc.set_attr(
        editable,
        LocalName::from("contenteditable"),
        NamespaceId::None,
        None,
        "true",
    );
    assert!(doc.append_child(editable, detached));
    assert!(doc
        .element(span)
        .expect("span")
        .state()
        .contains(ElementState::READWRITE));
    assert!(doc.remove_attr(
        editable,
        &LocalName::from("contenteditable"),
        NamespaceId::None
    ));
    assert!(doc
        .element(span)
        .expect("span")
        .state()
        .contains(ElementState::READONLY));

    let detached_editable = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let child_span = doc.create_element(LocalName::from("em"), NamespaceId::Html, None);
    doc.append_child(detached_editable, child_span);
    doc.set_attr(
        detached_editable,
        LocalName::from("contenteditable"),
        NamespaceId::None,
        None,
        "true",
    );
    assert!(doc
        .element(child_span)
        .expect("child")
        .state()
        .contains(ElementState::READWRITE));

    let fieldset = doc.create_element(LocalName::from("fieldset"), NamespaceId::Html, None);
    doc.append_child(body, fieldset);
    doc.set_attr(
        fieldset,
        LocalName::from("disabled"),
        NamespaceId::None,
        None,
        "",
    );
    let wrapper = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
    doc.append_child(wrapper, input);
    assert!(doc.append_child(fieldset, wrapper));
    assert!(doc
        .element(input)
        .expect("input")
        .state()
        .contains(ElementState::DISABLED));

    let detached_fieldset =
        doc.create_element(LocalName::from("fieldset"), NamespaceId::Html, None);
    let detached_input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
    doc.append_child(detached_fieldset, detached_input);
    doc.set_attr(
        detached_fieldset,
        LocalName::from("disabled"),
        NamespaceId::None,
        None,
        "",
    );
    assert!(doc.append_child(body, detached_fieldset));
    assert!(doc
        .element(detached_input)
        .expect("detached input")
        .state()
        .contains(ElementState::DISABLED));
}

#[test]
fn runtime_select_and_textarea_updates_refresh_owner_states() {
    use stylo_dom::ElementState;
    let mut doc = Document::new();
    let body = doc.create_element(LocalName::from("body"), NamespaceId::Html, None);
    doc.append_child(doc.root(), body);
    let select = doc.create_element(LocalName::from("select"), NamespaceId::Html, None);
    doc.set_attr(
        select,
        LocalName::from("required"),
        NamespaceId::None,
        None,
        "",
    );
    doc.append_child(body, select);
    assert!(doc
        .element(select)
        .expect("select")
        .state()
        .contains(ElementState::INVALID));
    let option = doc.create_element(LocalName::from("option"), NamespaceId::Html, None);
    let text = doc.create_text("a");
    doc.append_child(option, text);
    doc.append_child(select, option);
    let select_state = doc.element(select).expect("select").state();
    assert!(select_state.contains(ElementState::VALID));
    assert!(doc
        .element(option)
        .expect("option")
        .state()
        .contains(ElementState::CHECKED));

    let textarea = doc.create_element(LocalName::from("textarea"), NamespaceId::Html, None);
    doc.set_attr(
        textarea,
        LocalName::from("required"),
        NamespaceId::None,
        None,
        "",
    );
    doc.set_attr(
        textarea,
        LocalName::from("placeholder"),
        NamespaceId::None,
        None,
        "p",
    );
    doc.append_child(body, textarea);
    assert!(doc
        .element(textarea)
        .expect("textarea")
        .state()
        .contains(ElementState::PLACEHOLDER_SHOWN));
    let content = doc.create_text("hello");
    doc.append_child(textarea, content);
    let textarea_state = doc.element(textarea).expect("textarea").state();
    assert!(textarea_state.contains(ElementState::VALID));
    assert!(!textarea_state.contains(ElementState::PLACEHOLDER_SHOWN));
}

fn node_validity(doc: &Document, node: NodeId) -> (bool, bool) {
    let matches = |selector: &str| {
        crate::stylo_bridge::matches_selector(doc, node, selector).expect("selector")
    };
    (matches(":valid"), matches(":invalid"))
}

fn validity_flags(doc: &Document, id: &str) -> (bool, bool) {
    node_validity(doc, doc.get_element_by_id(id).expect("element"))
}

fn assert_form_validity(doc: &Document, id: &str, fresh_html: &str, invalid: bool) {
    let fresh = Document::from_html(fresh_html);
    let got = validity_flags(doc, id);
    assert_eq!(got, validity_flags(&fresh, id), "{fresh_html} #{id}");
    assert_eq!(got, (!invalid, invalid), "{fresh_html} #{id}");
}

#[test]
fn form_and_fieldset_validity_follow_their_controls() {
    let cases: &[(&str, &[(&str, bool)])] = &[
        (
            "<form id=f></form><fieldset id=s></fieldset>",
            &[("f", false), ("s", false)],
        ),
        ("<form id=f><input></form>", &[("f", false)]),
        ("<form id=f><input required></form>", &[("f", true)]),
        (
            "<form id=f><div><input required disabled></div></form>",
            &[("f", false)],
        ),
        (
            "<form id=f><fieldset id=s><input required></fieldset></form>",
            &[("f", true), ("s", true)],
        ),
        (
            "<form id=f><fieldset id=s disabled><input required></fieldset></form>",
            &[("f", false), ("s", false)],
        ),
        ("<form id=f></form><input required form=f>", &[("f", true)]),
        (
            "<form id=f><input type=hidden required></form>",
            &[("f", false)],
        ),
        (
            "<form id=f><input type=number value=3 max=2></form>",
            &[("f", true)],
        ),
        (
            "<form id=f><select required><option value></select></form>",
            &[("f", true)],
        ),
        (
            "<form id=f><select multiple required><option value selected></select></form>",
            &[("f", false)],
        ),
        (
            "<form id=f><select required size=4><option value selected></select></form>",
            &[("f", false)],
        ),
        (
            "<form id=f><select required><option>a<option value selected></select></form>",
            &[("f", false)],
        ),
        (
            "<form id=f><select required><optgroup><option value></optgroup></select></form>",
            &[("f", false)],
        ),
        (
            "<form id=f><textarea required></textarea></form>",
            &[("f", true)],
        ),
        (
            "<form id=f><input readonly required></form>",
            &[("f", false)],
        ),
        (
            "<fieldset id=s><fieldset id=s2><input required></fieldset></fieldset>",
            &[("s", true), ("s2", true)],
        ),
        (
            "<form id=f><input type=email value=x></form>",
            &[("f", true)],
        ),
    ];
    for (html, expected) in cases {
        let doc = Document::from_html(&format!("<!doctype html>{html}"));
        for &(id, invalid) in *expected {
            assert_eq!(
                validity_flags(&doc, id),
                (!invalid, invalid),
                "{html} #{id}"
            );
        }
    }
}

#[test]
fn form_validity_follows_control_edits_like_a_fresh_parse() {
    let mut doc = Document::from_html("<!doctype html><form id=f><input id=i required></form>");
    let input = doc.get_element_by_id("i").expect("input");
    assert!(doc.set_text_input_value(input, "x"));
    doc.resolve_styles();
    assert_form_validity(
        &doc,
        "f",
        "<!doctype html><form id=f><input id=i required value=x></form>",
        false,
    );

    let mut doc = Document::from_html("<!doctype html><form id=f><input id=i required></form>");
    let input = doc.get_element_by_id("i").expect("input");
    doc.remove_node(input);
    doc.resolve_styles();
    assert_form_validity(&doc, "f", "<!doctype html><form id=f></form>", false);

    let mut doc = Document::from_html(
        "<!doctype html><form id=a><input id=i required></form><form id=b></form>",
    );
    let input = doc.get_element_by_id("i").expect("input");
    let second = doc.get_element_by_id("b").expect("second form");
    assert!(doc.append_child(second, input));
    doc.resolve_styles();
    let fresh = "<!doctype html><form id=a></form><form id=b><input id=i required></form>";
    assert_form_validity(&doc, "a", fresh, false);
    assert_form_validity(&doc, "b", fresh, true);

    let mut doc = Document::from_html(
        "<!doctype html><form id=a><div id=d><input id=i required></div></form><form id=b></form>",
    );
    let div = doc.get_element_by_id("d").expect("div");
    let second = doc.get_element_by_id("b").expect("second form");
    assert!(doc.append_child(second, div));
    doc.resolve_styles();
    let fresh =
        "<!doctype html><form id=a></form><form id=b><div id=d><input id=i required></div></form>";
    assert_form_validity(&doc, "a", fresh, false);
    assert_form_validity(&doc, "b", fresh, true);

    let mut doc = Document::from_html("<!doctype html><form id=f><input id=i required></form>");
    let form = doc.get_element_by_id("f").expect("form");
    doc.detach_node(form);
    doc.resolve_styles();
    assert_eq!(node_validity(&doc, form), (false, true));

    let mut doc = Document::from_html("<!doctype html><form id=f><input required></form>");
    let form = doc.get_element_by_id("f").expect("form");
    let clone = doc.deep_clone_node(form);
    doc.resolve_styles();
    assert_eq!(node_validity(&doc, clone), (false, true));

    let mut doc =
        Document::from_html("<!doctype html><form id=g></form><input id=i required form=f>");
    let form = doc.get_element_by_id("g").expect("form");
    assert!(doc.set_attr(form, LocalName::from("id"), NamespaceId::None, None, "f"));
    doc.resolve_styles();
    let fresh = "<!doctype html><form id=f></form><input id=i required form=f>";
    assert_form_validity(&doc, "f", fresh, true);

    let mut doc = Document::from_html(
        "<!doctype html><form id=f><fieldset id=s><input id=i required></fieldset></form>",
    );
    let fieldset = doc.get_element_by_id("s").expect("fieldset");
    assert!(doc.set_attr(
        fieldset,
        LocalName::from("disabled"),
        NamespaceId::None,
        None,
        "",
    ));
    doc.resolve_styles();
    let fresh =
        "<!doctype html><form id=f><fieldset id=s disabled><input id=i required></fieldset></form>";
    assert_form_validity(&doc, "f", fresh, false);
    assert_form_validity(&doc, "s", fresh, false);
    assert!(doc.remove_attr(fieldset, &LocalName::from("disabled"), NamespaceId::None));
    doc.resolve_styles();
    let fresh = "<!doctype html><form id=f><fieldset id=s><input id=i required></fieldset></form>";
    assert_form_validity(&doc, "f", fresh, true);
    assert_form_validity(&doc, "s", fresh, true);
}

#[test]
fn form_validity_pass_visits_each_ancestor_once() {
    let mut html = String::from("<!doctype html><body>");
    for _ in 0..2_000 {
        html.push_str("<div></div>");
    }
    html.push_str("<form><input required></form></body>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let body = doc
        .query_selector(doc.root(), "body")
        .expect("selector")
        .expect("body");
    crate::FORM_VALIDITY_VISITED_ANCESTORS.with(|count| count.set(0));
    for _ in 0..200 {
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        assert!(doc.append_child(body, div));
        doc.refresh_form_validity();
    }
    let visited = crate::FORM_VALIDITY_VISITED_ANCESTORS.with(|count| count.get());
    assert!(visited < 2_000, "visited {visited} ancestors");
}

#[test]
fn moving_slot_out_of_shadow_purges_assignments() {
    let mut doc = Document::new();
    let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let slot = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
    doc.append_child(shadow, slot);
    let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    doc.append_child(host, child);
    doc.resolve_styles();
    assert_eq!(doc.assigned_slot.get(&child), Some(&slot));
    let elsewhere = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.append_child(doc.root(), elsewhere);
    assert!(doc.append_child(elsewhere, slot));
    assert!(!doc.assigned_slot.contains_key(&child));
    assert!(!doc.slot_assignments.contains_key(&slot));
}

fn test_el(doc: &mut Document, tag: &str) -> NodeId {
    doc.create_element(LocalName::from(tag), NamespaceId::Html, None)
}

#[test]
fn static_prefs_are_enabled() {
    let _ = Document::new();
    let prefs = [
        "layout.css.writing-mode.enabled",
        "layout.css.writing-mode.text-orientation.enabled",
        "layout.css.grid-template-subgrid-value.enabled",
        "layout.css.appearance.enabled",
        "layout.css.appearance-base.enabled",
        "dom.select.customizable_select.enabled",
        "layout.css.text-overflow.enabled",
        "layout.css.zoom.enabled",
        "layout.css.word-break.break-word.enabled",
        "layout.css.background-clip.text.enabled",
        "layout.css.webkit-text-fill-color.enabled",
        "layout.css.at-scope.enabled",
        "layout.css.starting-style-at-rules.enabled",
        "layout.css.style-queries.enabled",
        "layout.css.columns.enabled",
        "layout.css.masking.enabled",
        "layout.css.overscroll-behavior.enabled",
        "layout.css.scroll-behavior.enabled",
        "layout.css.font-size-adjust.enabled",
        "layout.css.text-underline-position.enabled",
        "layout.css.text-decoration-inset.enabled",
        "layout.css.ruby.enabled",
        "layout.css.display-ruby.enabled",
        "layout.css.text-box.enabled",
        "layout.css.scrollbar-styling.enabled",
        "layout.css.forced-color-adjust.enabled",
        "layout.css.math-properties.enabled",
        "layout.css.motion-path.enabled",
        "layout.css.view-transitions.enabled",
        "layout.css.scroll-driven-animations.enabled",
    ];
    for pref in prefs {
        assert!(pref_enabled(pref), "{pref}");
    }
}

fn pref_enabled(name: &str) -> bool {
    match name {
        "layout.css.writing-mode.enabled" => {
            stylo_static_prefs::pref!("layout.css.writing-mode.enabled")
        }
        "layout.css.writing-mode.text-orientation.enabled" => {
            stylo_static_prefs::pref!("layout.css.writing-mode.text-orientation.enabled")
        }
        "layout.css.grid-template-subgrid-value.enabled" => {
            stylo_static_prefs::pref!("layout.css.grid-template-subgrid-value.enabled")
        }
        "layout.css.appearance.enabled" => {
            stylo_static_prefs::pref!("layout.css.appearance.enabled")
        }
        "layout.css.appearance-base.enabled" => {
            stylo_static_prefs::pref!("layout.css.appearance-base.enabled")
        }
        "dom.select.customizable_select.enabled" => {
            stylo_static_prefs::pref!("dom.select.customizable_select.enabled")
        }
        "layout.css.text-overflow.enabled" => {
            stylo_static_prefs::pref!("layout.css.text-overflow.enabled")
        }
        "layout.css.zoom.enabled" => stylo_static_prefs::pref!("layout.css.zoom.enabled"),
        "layout.css.word-break.break-word.enabled" => {
            stylo_static_prefs::pref!("layout.css.word-break.break-word.enabled")
        }
        "layout.css.background-clip.text.enabled" => {
            stylo_static_prefs::pref!("layout.css.background-clip.text.enabled")
        }
        "layout.css.webkit-text-fill-color.enabled" => {
            stylo_static_prefs::pref!("layout.css.webkit-text-fill-color.enabled")
        }
        "layout.css.at-scope.enabled" => {
            stylo_static_prefs::pref!("layout.css.at-scope.enabled")
        }
        "layout.css.starting-style-at-rules.enabled" => {
            stylo_static_prefs::pref!("layout.css.starting-style-at-rules.enabled")
        }
        "layout.css.style-queries.enabled" => {
            stylo_static_prefs::pref!("layout.css.style-queries.enabled")
        }
        "layout.css.columns.enabled" => {
            stylo_static_prefs::pref!("layout.css.columns.enabled")
        }
        "layout.css.masking.enabled" => {
            stylo_static_prefs::pref!("layout.css.masking.enabled")
        }
        "layout.css.overscroll-behavior.enabled" => {
            stylo_static_prefs::pref!("layout.css.overscroll-behavior.enabled")
        }
        "layout.css.scroll-behavior.enabled" => {
            stylo_static_prefs::pref!("layout.css.scroll-behavior.enabled")
        }
        "layout.css.font-size-adjust.enabled" => {
            stylo_static_prefs::pref!("layout.css.font-size-adjust.enabled")
        }
        "layout.css.text-underline-position.enabled" => {
            stylo_static_prefs::pref!("layout.css.text-underline-position.enabled")
        }
        "layout.css.text-decoration-inset.enabled" => {
            stylo_static_prefs::pref!("layout.css.text-decoration-inset.enabled")
        }
        "layout.css.ruby.enabled" => stylo_static_prefs::pref!("layout.css.ruby.enabled"),
        "layout.css.display-ruby.enabled" => {
            stylo_static_prefs::pref!("layout.css.display-ruby.enabled")
        }
        "layout.css.text-box.enabled" => {
            stylo_static_prefs::pref!("layout.css.text-box.enabled")
        }
        "layout.css.scrollbar-styling.enabled" => {
            stylo_static_prefs::pref!("layout.css.scrollbar-styling.enabled")
        }
        "layout.css.forced-color-adjust.enabled" => {
            stylo_static_prefs::pref!("layout.css.forced-color-adjust.enabled")
        }
        "layout.css.math-properties.enabled" => {
            stylo_static_prefs::pref!("layout.css.math-properties.enabled")
        }
        "layout.css.motion-path.enabled" => {
            stylo_static_prefs::pref!("layout.css.motion-path.enabled")
        }
        "layout.css.view-transitions.enabled" => {
            stylo_static_prefs::pref!("layout.css.view-transitions.enabled")
        }
        "layout.css.scroll-driven-animations.enabled" => {
            stylo_static_prefs::pref!("layout.css.scroll-driven-animations.enabled")
        }
        other => panic!("unknown pref {other}"),
    }
}

#[test]
fn attribute_change_does_not_restyle_clean_siblings() {
    let mut doc = Document::new();
    let body = test_el(&mut doc, "body");
    let changed = test_el(&mut doc, "div");
    let changed_child = test_el(&mut doc, "span");
    let clean = test_el(&mut doc, "div");
    let clean_child = test_el(&mut doc, "span");
    doc.append_child(doc.root(), body);
    doc.append_child(body, changed);
    doc.append_child(changed, changed_child);
    doc.append_child(body, clean);
    doc.append_child(clean, clean_child);
    doc.add_author_stylesheet("#a.hot { color: red; }");
    doc.resolve_styles();
    let clean_before = computed_color(&doc, clean);
    let clean_child_before = computed_color(&doc, clean_child);
    doc.clear_style_dirty();
    doc.set_attr(changed, LocalName::from("id"), NamespaceId::None, None, "a");
    doc.set_attr(
        changed,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "hot",
    );
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, changed), red());
    assert_eq!(computed_color(&doc, changed_child), red());
    assert_eq!(computed_color(&doc, clean), clean_before);
    assert_eq!(computed_color(&doc, clean_child), clean_child_before);
}

#[test]
fn select_selected_attr_transitions_and_fast_option_append() {
    use crate::stylo_bridge::matches_selector;
    use std::time::Instant;
    let mut doc = Document::from_html(
        "<!doctype html><html><body>\
             <select id=\"s\"><option id=\"a\">a</option>\
             <option id=\"b\">b</option><option id=\"c\">c</option></select>\
             <select id=\"s2\"><option id=\"d\">d</option>\
             <option id=\"e\" selected>e</option></select>\
             </body></html>",
    );
    let find = |doc: &Document, id: &str| {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector parses")
            .expect("element exists")
    };
    let select = find(&doc, "s");
    let a = find(&doc, "a");
    let b = find(&doc, "b");
    let c = find(&doc, "c");
    let select2 = find(&doc, "s2");
    let d = find(&doc, "d");
    let e = find(&doc, "e");
    let selected_of = |doc: &Document, select: NodeId| {
        doc.element(select)
            .and_then(|el| el.rare())
            .and_then(|rare| rare.selected_option)
    };
    assert_eq!(selected_of(&doc, select), Some(a));
    assert_eq!(matches_selector(&doc, a, ":checked"), Ok(true));
    assert_eq!(selected_of(&doc, select2), Some(e));
    assert!(doc.set_attr(b, LocalName::from("selected"), NamespaceId::None, None, ""));
    assert_eq!(selected_of(&doc, select), Some(b));
    assert_eq!(matches_selector(&doc, a, ":checked"), Ok(false));
    assert_eq!(matches_selector(&doc, b, ":checked"), Ok(true));
    assert_eq!(matches_selector(&doc, c, ":checked"), Ok(false));
    assert!(doc.remove_attr(b, &LocalName::from("selected"), NamespaceId::None));
    assert_eq!(selected_of(&doc, select), Some(a));
    assert_eq!(matches_selector(&doc, a, ":checked"), Ok(true));
    assert_eq!(matches_selector(&doc, b, ":checked"), Ok(false));
    assert!(doc.set_attr(d, LocalName::from("selected"), NamespaceId::None, None, ""));
    assert_eq!(selected_of(&doc, select2), Some(d));
    assert_eq!(matches_selector(&doc, d, ":checked"), Ok(true));
    assert_eq!(matches_selector(&doc, e, ":checked"), Ok(false));

    let mut fast = Document::new();
    let select = test_el(&mut fast, "select");
    fast.append_child(fast.root(), select);
    let mut created = Vec::with_capacity(20_000);
    let started = Instant::now();
    for _ in 0..20_000 {
        created.push(test_el(&mut fast, "option"));
    }
    let create_elapsed = started.elapsed();
    let started = Instant::now();
    let mut first = None;
    for option in created {
        if first.is_none() {
            first = Some(option);
        }
        fast.append_child(select, option);
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() < 500,
        "option append took {elapsed:?} (create {create_elapsed:?})"
    );
    assert_eq!(
        matches_selector(&fast, first.expect("first"), ":checked"),
        Ok(true)
    );
}

#[test]
fn contenteditable_shadow_boundary_and_detach_cleanup() {
    use crate::stylo_bridge::matches_selector;
    let mut doc = Document::new();
    let body = test_el(&mut doc, "body");
    let host = test_el(&mut doc, "div");
    doc.append_child(doc.root(), body);
    doc.append_child(body, host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let shadow_child = test_el(&mut doc, "span");
    doc.append_child(shadow, shadow_child);
    let light_child = test_el(&mut doc, "span");
    doc.append_child(host, light_child);
    doc.set_attr(
        host,
        LocalName::from("contenteditable"),
        NamespaceId::None,
        None,
        "true",
    );
    assert_eq!(matches_selector(&doc, light_child, ":read-write"), Ok(true));
    assert_eq!(
        matches_selector(&doc, shadow_child, ":read-write"),
        Ok(false)
    );
    let wrapper = test_el(&mut doc, "div");
    let leaf = test_el(&mut doc, "span");
    doc.append_child(host, wrapper);
    doc.append_child(wrapper, leaf);
    assert_eq!(matches_selector(&doc, leaf, ":read-write"), Ok(true));
    doc.detach_node(wrapper);
    assert_eq!(matches_selector(&doc, wrapper, ":read-write"), Ok(false));
    assert_eq!(matches_selector(&doc, leaf, ":read-write"), Ok(false));
    let leaf2 = test_el(&mut doc, "span");
    doc.append_child(host, leaf2);
    assert_eq!(matches_selector(&doc, leaf2, ":read-write"), Ok(true));
    doc.detach_node(leaf2);
    assert_eq!(matches_selector(&doc, leaf2, ":read-write"), Ok(false));
}

fn red() -> style::color::AbsoluteColor {
    style::color::AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
}

fn computed_color(doc: &Document, node: NodeId) -> style::color::AbsoluteColor {
    *crate::stylo_bridge::computed_style(doc, node)
        .expect("style")
        .get_color()
}

#[test]
fn option_checked_restyles_previous_option() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body><select id=\"s\">\
             <option id=\"a\">a</option><option id=\"b\">b</option>\
             </select></body></html>",
    );
    doc.add_author_stylesheet("option:checked { color: rgb(255, 0, 0); }");
    doc.resolve_styles();
    let find = |doc: &Document, id: &str| {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector parses")
            .expect("element exists")
    };
    let a = find(&doc, "a");
    let b = find(&doc, "b");
    assert_eq!(computed_color(&doc, a), red());
    assert_ne!(computed_color(&doc, b), red());
    doc.set_attr(b, LocalName::from("selected"), NamespaceId::None, None, "");
    doc.resolve_styles();
    assert_ne!(computed_color(&doc, a), red());
    assert_eq!(computed_color(&doc, b), red());
}

#[test]
fn select_valid_plus_sibling_invalidates() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body>\
             <select id=\"s\" required></select><span id=\"t\">t</span>\
             </body></html>",
    );
    doc.add_author_stylesheet(
        "select:valid + span { color: rgb(255, 0, 0); } \
             select:valid option { color: rgb(0, 128, 0); }",
    );
    doc.resolve_styles();
    let find = |doc: &Document, id: &str| {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector parses")
            .expect("element exists")
    };
    let select = find(&doc, "s");
    let span = find(&doc, "t");
    assert_ne!(computed_color(&doc, span), red());
    let option = test_el(&mut doc, "option");
    let label = doc.create_text("a");
    doc.append_child(option, label);
    doc.append_child(select, option);
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, span), red());
    assert_eq!(
        computed_color(&doc, option),
        style::color::AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
    );
}

#[test]
fn disabled_selected_option_stays_selected() {
    use crate::stylo_bridge::matches_selector;
    let mut doc = Document::from_html(
        "<!doctype html><html><body><select id=\"s\">\
             <option id=\"a\">a</option><option id=\"b\" selected>b</option>\
             </select></body></html>",
    );
    let find = |doc: &Document, id: &str| {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector parses")
            .expect("element exists")
    };
    let select = find(&doc, "s");
    let a = find(&doc, "a");
    let b = find(&doc, "b");
    let selected_of = |doc: &Document, select: NodeId| {
        doc.element(select)
            .and_then(|el| el.rare())
            .and_then(|rare| rare.selected_option)
    };
    assert_eq!(selected_of(&doc, select), Some(b));
    assert!(doc.set_attr(b, LocalName::from("disabled"), NamespaceId::None, None, ""));
    assert_eq!(selected_of(&doc, select), Some(b));
    assert_eq!(matches_selector(&doc, b, ":checked"), Ok(true));
    assert_eq!(matches_selector(&doc, a, ":checked"), Ok(false));

    let parsed = Document::from_html(
        "<!doctype html><html><body><select id=\"s\">\
             <option id=\"a\" disabled selected>a</option><option id=\"b\">b</option>\
             </select></body></html>",
    );
    let select = find(&parsed, "s");
    let a = find(&parsed, "a");
    assert_eq!(selected_of(&parsed, select), Some(a));
    assert_eq!(matches_selector(&parsed, a, ":checked"), Ok(true));
}

#[test]
fn nth_last_child_of_stale_preceding_sibling() {
    let mut doc = Document::new();
    let body = test_el(&mut doc, "body");
    doc.append_child(doc.root(), body);
    let a = test_el(&mut doc, "div");
    let b = test_el(&mut doc, "div");
    doc.set_attr(a, LocalName::from("id"), NamespaceId::None, None, "a");
    doc.set_attr(a, LocalName::from("class"), NamespaceId::None, None, "c");
    doc.set_attr(b, LocalName::from("class"), NamespaceId::None, None, "c");
    doc.append_child(body, a);
    doc.append_child(body, b);
    doc.add_author_stylesheet("#a:nth-last-child(2 of .c) { color: rgb(255, 0, 0); }");
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, a), red());
    doc.set_attr(b, LocalName::from("class"), NamespaceId::None, None, "");
    doc.resolve_styles();
    assert_ne!(computed_color(&doc, a), red());
}

#[test]
fn dir_auto_sibling_restyles_on_descendant_text_change() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body>\
             <div id=\"d\" dir=\"auto\"><span id=\"s\"></span></div>\
             <p id=\"p\">p</p></body></html>",
    );
    doc.add_author_stylesheet("[dir=\"auto\"]:dir(rtl) + p { color: rgb(255, 0, 0); }");
    doc.resolve_styles();
    let find = |doc: &Document, id: &str| {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector parses")
            .expect("element exists")
    };
    let s = find(&doc, "s");
    let p = find(&doc, "p");
    assert_ne!(computed_color(&doc, p), red());
    let text = doc.create_text("שלום");
    doc.append_child(s, text);
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, p), red());
}

#[test]
fn unicode_bidi_ua_rules_isolate_the_expected_elements() {
    use style::values::computed::UnicodeBidi;
    let mut doc = Document::from_html(
        "<!doctype html><html><body>\
             <span id=\"invalid\" dir=\"INVALID\">x</span>\
             <span id=\"ltr\" dir=\"LTR\">x</span>\
             <span id=\"rtl\" dir=\"rtl\">x</span>\
             <span id=\"auto\" dir=\"auto\">x</span>\
             <bdo id=\"bdo\" dir=\"rtl\">x</bdo><bdo id=\"bdo_plain\">x</bdo>\
             <div id=\"div\">x</div><bdi id=\"bdi\">x</bdi>\
             <output id=\"output\">x</output>\
             <textarea id=\"ta\" dir=\"auto\">x</textarea>\
             <pre id=\"pre\" dir=\"auto\">x</pre>\
             <input id=\"search\" type=\"search\" dir=\"auto\">\
             <input id=\"tel\" type=\"tel\" dir=\"auto\">\
             <input id=\"url\" type=\"url\" dir=\"auto\">\
             <input id=\"email\" type=\"email\" dir=\"auto\">\
             <input id=\"text\" type=\"text\" dir=\"auto\">\
             </body></html>",
    );
    doc.resolve_styles();
    let find = |doc: &Document, id: &str| {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector parses")
            .expect("element exists")
    };
    let bidi = |doc: &Document, id: &str| {
        let node = find(doc, id);
        *crate::stylo_bridge::computed_style(doc, node)
            .expect("style")
            .get_unicode_bidi()
    };
    assert_eq!(bidi(&doc, "invalid"), UnicodeBidi::Normal);
    assert_eq!(bidi(&doc, "ltr"), UnicodeBidi::Isolate);
    assert_eq!(bidi(&doc, "rtl"), UnicodeBidi::Isolate);
    assert_eq!(bidi(&doc, "auto"), UnicodeBidi::Isolate);
    assert_eq!(bidi(&doc, "bdo"), UnicodeBidi::IsolateOverride);
    assert_eq!(bidi(&doc, "bdo_plain"), UnicodeBidi::IsolateOverride);
    assert_eq!(bidi(&doc, "div"), UnicodeBidi::Isolate);
    assert_eq!(bidi(&doc, "bdi"), UnicodeBidi::Isolate);
    assert_eq!(bidi(&doc, "output"), UnicodeBidi::Isolate);
    assert_eq!(bidi(&doc, "ta"), UnicodeBidi::Plaintext);
    assert_eq!(bidi(&doc, "pre"), UnicodeBidi::Plaintext);
    assert_eq!(bidi(&doc, "search"), UnicodeBidi::Plaintext);
    assert_eq!(bidi(&doc, "tel"), UnicodeBidi::Plaintext);
    assert_eq!(bidi(&doc, "url"), UnicodeBidi::Plaintext);
    assert_eq!(bidi(&doc, "email"), UnicodeBidi::Plaintext);
    assert_eq!(bidi(&doc, "text"), UnicodeBidi::Isolate);
}

#[test]
fn document_size_and_element_size_budgets_hold() {
    #[cfg(target_pointer_width = "32")]
    assert!(
        size_of::<Document>() <= 512,
        "Document is {} bytes",
        size_of::<Document>()
    );
    #[cfg(all(not(debug_assertions), target_pointer_width = "64"))]
    assert!(size_of::<crate::element::ElementData>() <= 48);
    #[cfg(all(not(debug_assertions), target_pointer_width = "32"))]
    assert!(size_of::<crate::element::ElementData>() <= 56);
}

#[test]
fn animation_set_is_exposed_and_resolves_at_time() {
    let mut doc = Document::from_html("<html><body><div id='a'></div></body></html>");
    let div = doc.get_element_by_id("a").expect("div");
    assert!(!doc.has_active_animations());
    assert!(doc.animations().sets.read().is_empty());
    let key = style::animation::AnimationSetKey::new_for_non_pseudo(style::dom::OpaqueNode(
        div.raw() as usize,
    ));
    doc.animations().sets.write().insert(
        key.clone(),
        style::animation::ElementAnimationSet::default(),
    );
    assert!(doc.animations().sets.read().contains_key(&key));
    assert!(!doc.has_active_animations());
    doc.resolve_styles_at(1.25);
    assert!(doc.primary_styles(div).is_some());
    let el = doc.element_mut(div).expect("element");
    assert!(!el.may_have_animations());
    el.set_may_have_animations();
    assert!(el.may_have_animations());
    crate::stylo_bridge::with_doc(&doc, |scope| {
        assert_eq!(scope.node(div).node_id(), div);
    });
}

#[test]
fn set_url_updates_target_pseudo_class() {
    let mut doc = Document::parse_html(
        "<!doctype html><html><body><div id='a'>a</div><div id='b'>b</div></body></html>",
        Url::parse("https://example.test/page").expect("url"),
        Viewport::default(),
    );
    let a = doc.get_element_by_id("a").expect("a");
    let b = doc.get_element_by_id("b").expect("b");
    let m = |doc: &Document, node, sel| crate::stylo_bridge::matches_selector(doc, node, sel);
    assert_eq!(m(&doc, a, ":target"), Ok(false));
    doc.set_url(Url::parse("https://example.test/page#a").expect("url"));
    assert_eq!(m(&doc, a, ":target"), Ok(true));
    assert_eq!(m(&doc, b, ":target"), Ok(false));
    doc.set_url(Url::parse("https://example.test/page#b").expect("url"));
    assert_eq!(m(&doc, a, ":target"), Ok(false));
    assert_eq!(m(&doc, b, ":target"), Ok(true));
    doc.set_url(Url::parse("https://example.test/page").expect("url"));
    assert_eq!(m(&doc, b, ":target"), Ok(false));
}

#[test]
fn checkbox_toggle_reports_paint_damage_without_layout() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body><input id='c' type='checkbox'></body></html>",
    );
    let c = doc.get_element_by_id("c").expect("checkbox");
    doc.resolve_styles();
    doc.take_damage();
    assert!(doc.set_checkbox_checked(c, true));
    let damage = doc.take_damage();
    assert!(damage.contains(Damage::PAINT));
    assert!(!damage.contains(Damage::LAYOUT));
    assert!(!damage.contains(Damage::CONSTRUCT_BOX));
    assert!(doc.set_checkbox_checked(c, true));
    assert!(!doc.take_damage().contains(Damage::PAINT));
}

#[test]
fn set_checkbox_checked_overrides_checked_attribute() {
    let mut doc = Document::from_html(
            "<!doctype html><html><body><input id='c' type='checkbox'><label id='l'></label></body></html>",
        );
    let c = doc.get_element_by_id("c").expect("checkbox");
    let m = |doc: &Document, node, sel| crate::stylo_bridge::matches_selector(doc, node, sel);
    assert_eq!(m(&doc, c, ":checked"), Ok(false));
    assert!(doc.set_checkbox_checked(c, true));
    assert_eq!(m(&doc, c, ":checked"), Ok(true));
    assert!(doc
        .element(c)
        .expect("element")
        .state()
        .contains(ElementState::CHECKED));
    assert!(doc.set_checkbox_checked(c, false));
    assert_eq!(m(&doc, c, ":checked"), Ok(false));
    let state = doc.form_control_state_mut(c).expect("form state");
    if let FormControlState::Checkbox { indeterminate, .. } = state {
        *indeterminate = true;
    }
    doc.refresh_element_state(c);
    assert_eq!(m(&doc, c, ":indeterminate"), Ok(true));
    assert_eq!(m(&doc, c, ":checked"), Ok(false));
}

#[test]
fn range_value_uses_bounds_set_after_control_creation() {
    let mut doc = Document::from_html("<input id='r' type='range'>");
    let r = doc.get_element_by_id("r").expect("range");
    assert!(doc.set_range_input_value(r, 50.0));
    for (attr, raw) in [("min", "1"), ("max", "10"), ("step", "0.5")] {
        doc.set_attr(r, LocalName::from(attr), NamespaceId::None, None, raw);
    }
    assert!(doc.set_range_input_value(r, 2.5));
    let Some(FormControlState::Range {
        value,
        min,
        max,
        step,
    }) = doc.form_control_state(r)
    else {
        panic!("expected range state");
    };
    assert_eq!((*value, *min, *max, *step), (2.5, 1.0, 10.0, 0.5));
}

#[test]
fn set_text_input_value_updates_live_state_and_placeholder() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body><input id='i' placeholder='hint'></body></html>",
    );
    let i = doc.get_element_by_id("i").expect("input");
    let m = |doc: &Document, node, sel| crate::stylo_bridge::matches_selector(doc, node, sel);
    assert_eq!(m(&doc, i, ":placeholder-shown"), Ok(true));
    assert!(doc.set_text_input_value(i, "hello"));
    match doc.form_control_state(i).expect("form state") {
        FormControlState::TextInput {
            value,
            value_dirty,
            selection,
            ..
        } => {
            assert_eq!(value, "hello");
            assert!(*value_dirty);
            assert_eq!(*selection, (5, 5));
        }
        _ => panic!("expected text input state"),
    }
    assert_eq!(m(&doc, i, ":placeholder-shown"), Ok(false));
    assert!(doc.set_text_input_value(i, ""));
    assert_eq!(m(&doc, i, ":placeholder-shown"), Ok(true));
    assert!(doc.set_text_input_selection(i, 1, 3));
    match doc.form_control_state(i).expect("form state") {
        FormControlState::TextInput { selection, .. } => assert_eq!(*selection, (0, 0)),
        _ => panic!("expected text input state"),
    }
}

#[test]
fn text_input_selection_snaps_to_a_char_boundary() {
    let mut doc = Document::from_html("<!doctype html><input id='i'>");
    let i = doc.get_element_by_id("i").expect("input");
    assert!(doc.set_text_input_value(i, "aéb"));
    let selection = |doc: &Document| match doc.form_control_state(i).expect("state") {
        FormControlState::TextInput { selection, .. } => *selection,
        _ => panic!("expected text input state"),
    };
    assert!(doc.set_text_input_selection(i, 2, 3));
    assert_eq!(selection(&doc), (1, 3));
}

#[test]
fn what_a_field_shows_leaves_the_boxes_alone() {
    let mut doc = Document::from_html(
        "<!doctype html><input id='a' placeholder='hint'><textarea id='b'>Will</textarea>\
             <input id='c' type='submit'>",
    );
    let [a, b, c] = ["a", "b", "c"].map(|id| doc.get_element_by_id(id).expect("control"));
    doc.resolve_styles();
    let settle = |doc: &mut Document| {
        doc.clear_all_layout_dirty();
        doc.clear_unstyled_change();
        let _ = doc.take_damage();
        doc.take_changed_fields()
    };
    let set = |doc: &mut Document, node: NodeId, name: &str, value: &str| {
        doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value);
    };
    settle(&mut doc);
    type Change<'a> = &'a dyn Fn(&mut Document);
    let changes: [(NodeId, Change<'_>); 7] = [
        (a, &|doc| set(doc, a, "value", "Will")),
        (a, &|doc| set(doc, a, "placeholder", "other")),
        (a, &|doc| assert!(doc.set_text_input_value(a, "Willi"))),
        (a, &|doc| assert!(doc.set_text_input_selection(a, 1, 1))),
        (b, &|doc| {
            let text = doc.children(b)[0];
            assert!(doc.set_text(text, "Will\niii"));
        }),
        (b, &|doc| {
            let text = doc.children(b)[0];
            assert!(doc.append_text_in_place(text, "\nmmm"));
        }),
        (b, &|doc| {
            let text = doc.children(b)[0];
            doc.remove_node(text);
            let text = doc.create_text("no");
            assert!(doc.append_child(b, text));
        }),
    ];
    for (index, (node, change)) in changes.into_iter().enumerate() {
        change(&mut doc);
        assert!(doc.layout_dirty_nodes().is_empty(), "change {index}");
        assert!(!doc.has_unstyled_change(), "change {index}");
        for damage in [Damage::CONSTRUCT_BOX, Damage::LAYOUT] {
            assert!(!doc.damage().contains(damage), "change {index}");
        }
        assert_eq!(settle(&mut doc), [node], "change {index}");
    }
    set(&mut doc, c, "value", "a button is as wide as its label");
    assert_eq!(doc.layout_dirty_nodes(), [c]);
    assert!(doc.has_unstyled_change());
}

#[test]
fn a_caret_hint_lasts_until_something_else_moves_the_caret() {
    let mut doc = Document::from_html("<textarea id='a'>Will iii</textarea><input id='b'>");
    let [a, b] = ["a", "b"].map(|id| doc.get_element_by_id(id).expect("field"));
    let hint = CaretHint {
        ends_line: true,
        goal_x: Some(4.0),
    };
    let keep = |doc: &mut Document| {
        doc.keep_caret_hint(a, 5, hint);
        assert_eq!(doc.caret_hint(a), CaretHint::default(), "not there yet");
        assert!(doc.set_text_input_selection(a, 2, 5));
        assert_eq!(doc.caret_hint(a), hint);
        assert_eq!(doc.caret_hint(b), CaretHint::default());
    };
    keep(&mut doc);
    assert!(doc.set_text_input_selection(a, 5, 2));
    assert!(doc.set_text_input_selection(a, 5, 5));
    assert_eq!(doc.caret_hint(a), CaretHint::default(), "it was elsewhere");
    assert!(doc.set_text_input_selection(a, 0, 0));
    keep(&mut doc);
    assert!(doc.set_text_input_value(a, "Will ooo"));
    assert!(doc.set_text_input_selection(a, 5, 5));
    assert_eq!(doc.caret_hint(a), CaretHint::default(), "the text is new");
}

#[test]
fn set_focus_to_tracks_focus_and_focus_within() {
    let mut doc = Document::from_html(
        "<html><body><div id='wrap'><input id='i'><button id='b'></button></div></body></html>",
    );
    let wrap = doc.get_element_by_id("wrap").expect("wrap");
    let i = doc.get_element_by_id("i").expect("input");
    let b = doc.get_element_by_id("b").expect("button");
    let m = |doc: &Document, node, sel| crate::stylo_bridge::matches_selector(doc, node, sel);
    assert_eq!(m(&doc, i, ":focus"), Ok(false));
    assert!(doc.set_focus_to(i));
    assert_eq!(doc.get_focussed_node_id(), Some(i));
    assert_eq!(m(&doc, i, ":focus"), Ok(true));
    assert_eq!(m(&doc, wrap, ":focus-within"), Ok(true));
    assert!(doc.set_focus_to(b));
    assert_eq!(m(&doc, i, ":focus"), Ok(false));
    assert_eq!(m(&doc, b, ":focus"), Ok(true));
    doc.clear_focus();
    assert_eq!(doc.get_focussed_node_id(), None);
    assert_eq!(m(&doc, b, ":focus"), Ok(false));
    assert_eq!(m(&doc, wrap, ":focus-within"), Ok(false));
}

#[test]
fn set_stylesheet_disabled_removes_and_restores_cascade() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style id='s'>div { color: rgb(255, 0, 0); }</style></head>\
             <body><div id='d'></div></body></html>",
    );
    let s = doc.get_element_by_id("s").expect("style");
    let d = doc.get_element_by_id("d").expect("div");
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, d), red());
    assert_eq!(doc.stylesheet_disabled(s), Some(false));
    assert!(doc.set_stylesheet_disabled(s, true));
    assert_eq!(doc.stylesheet_disabled(s), Some(true));
    doc.resolve_styles();
    assert_ne!(computed_color(&doc, d), red());
    assert!(doc.set_stylesheet_disabled(s, false));
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, d), red());
}

#[test]
fn counter_style_rules_follow_sheet_media_and_disabled_state() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head>\
             <style id='a'>@counter-style one { system: extends disc; }</style>\
             <style media='print'>@counter-style two { system: extends circle; }</style>\
             </head><body></body></html>",
    );
    doc.resolve_styles();
    let defines = |doc: &Document, name: &str| {
        let name = style::Atom::from(name);
        doc.counter_style_tree(&name, doc.root()).is_some()
    };
    assert!(defines(&doc, "one"));
    assert!(!defines(&doc, "two"));
    let a = doc.get_element_by_id("a").expect("style");
    assert!(doc.set_stylesheet_disabled(a, true));
    doc.resolve_styles();
    assert!(!doc.has_counter_style_rules());
    doc.set_media_type(true);
    doc.resolve_styles();
    assert!(defines(&doc, "two"));
}

#[test]
fn deep_clone_copies_attrs_style_and_children_but_not_shadow_or_target() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body>\
             <div id='host' style='color: rgb(0, 128, 0);' data-x='1'><span>hi</span></div>\
             </body></html>",
    );
    let host = doc.get_element_by_id("host").expect("host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_url(Url::parse("https://example.test/#host").expect("url"));
    assert_eq!(
        crate::stylo_bridge::matches_selector(&doc, host, ":target"),
        Ok(true)
    );
    doc.resolve_styles();
    let clone = doc.deep_clone_node(host);
    assert_ne!(clone, host);
    assert!(doc.is_in_document(host));
    assert!(!doc.is_in_document(clone));
    assert_eq!(doc.attr(clone, &LocalName::from("data-x")), Some("1"));
    assert_eq!(
        doc.attr(clone, &LocalName::from("style")),
        Some("color: rgb(0, 128, 0);")
    );
    assert!(doc.element(clone).expect("clone").inline_style().is_some());
    assert!(doc.attached_shadow_root_id(clone).is_none());
    assert_eq!(doc.attached_shadow_root_id(host), Some(shadow));
    assert_eq!(doc.child_count(clone), 1);
    let span = doc.child_at(clone, 0).expect("span clone");
    let text = doc.child_at(span, 0).expect("text clone");
    assert_eq!(doc.text(text), Some("hi"));
    assert!(!doc
        .element(clone)
        .expect("clone")
        .state()
        .contains(ElementState::URLTARGET));
    assert_eq!(
        crate::stylo_bridge::matches_selector(&doc, clone, ":target"),
        Ok(false)
    );
}

#[test]
fn remove_and_drop_node_with_reports_every_freed_node() {
    let mut doc = Document::from_html(
        "<html><body><div id='r'><p><span>x</span></p></div><div id='keep'></div></body></html>",
    );
    let r = doc.get_element_by_id("r").expect("r");
    let keep = doc.get_element_by_id("keep").expect("keep");
    let before = doc.node_count();
    let mut dropped = Vec::new();
    assert!(doc.remove_and_drop_node_with(r, &mut |id| dropped.push(id)));
    assert!(!dropped.is_empty());
    assert!(dropped.contains(&r));
    assert_eq!(dropped.len(), before - doc.node_count());
    for id in &dropped {
        assert!(doc.links(*id).is_none());
    }
    assert!(doc.get_element_by_id("r").is_none());
    assert!(doc.links(keep).is_some());
}

#[test]
fn get_element_by_id_returns_first_connected_in_tree_order() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body><p id='dup'>first</p><div id='dup'>second</div></body></html>",
    );
    let first = doc.get_element_by_id("dup").expect("first");
    assert!(doc.is_html_tag(first, &local_name!("p")));
    let all = doc.query_selector_all(doc.root(), "#dup").expect("query");
    assert_eq!(all.len(), 2);
    let second = all[1];
    let detached = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc.set_attr(
        detached,
        LocalName::from("id"),
        NamespaceId::None,
        None,
        "dup",
    );
    assert_eq!(doc.get_element_by_id("dup"), Some(first));
    doc.remove_node(first);
    assert_eq!(doc.get_element_by_id("dup"), Some(second));
}

#[test]
fn many_duplicate_ids_use_the_first_in_tree_order() {
    let mut doc = Document::from_html("<!doctype html><body><div id=host></div></body>");
    doc.set_url(Url::parse("https://example.test/page#dup").expect("url"));
    let host = doc.get_element_by_id("host").expect("host");
    let mut nodes = Vec::new();
    for _ in 0..40 {
        let node = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        assert!(doc.set_attr(node, local_name!("id"), NamespaceId::None, None, "dup"));
        nodes.push(node);
    }
    for &node in nodes.iter().rev() {
        assert!(doc.append_child(host, node));
    }
    assert_eq!(doc.get_element_by_id("dup"), Some(nodes[39]));
    doc.resolve_styles();
    assert_eq!(
        crate::stylo_bridge::matches_selector(&doc, nodes[39], ":target"),
        Ok(true)
    );
    assert!(!doc
        .element(nodes[0])
        .expect("last")
        .state()
        .contains(ElementState::URLTARGET));
}

#[test]
fn set_media_type_and_color_scheme_rebuild_device() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>\
             @media print { #x { color: rgb(255, 0, 0); } }\
             @media screen { #x { color: rgb(0, 0, 255); } }\
             @media (prefers-color-scheme: dark) { #x { color: rgb(0, 128, 0); } }\
             </style></head><body><div id='x'></div></body></html>",
    );
    let x = doc.get_element_by_id("x").expect("x");
    let blue = style::color::AbsoluteColor::srgb_legacy(0, 0, 255, 1.0);
    let green = style::color::AbsoluteColor::srgb_legacy(0, 128, 0, 1.0);
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, x), blue);
    assert!(!doc.is_print_media());
    doc.set_media_type(true);
    assert!(doc.is_print_media());
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, x), red());
    doc.set_media_type(false);
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, x), blue);
    doc.set_color_scheme(true);
    assert!(doc.is_dark_color_scheme());
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, x), green);
}

#[test]
fn equal_attr_write_returns_unchanged_and_skips_dirty() {
    let mut doc = Document::from_html(
        "<!doctype html><style>.a { color: red; }</style>\
             <div id=\"x\" class=\"a\" title=\"t\"></div>",
    );
    doc.resolve_styles();
    doc.clear_all_layout_dirty();
    let div = doc.get_element_by_id("x").expect("div");
    for (name, value) in [
        (local_name!("id"), "x"),
        (local_name!("class"), "a"),
        (local_name!("title"), "t"),
    ] {
        assert_eq!(
            doc.set_attr_outcome(div, name, NamespaceId::None, None, None, value),
            SetAttrOutcome::Unchanged
        );
        assert_eq!(
            doc.links(div).expect("links").flags.get() & NODE_STYLE_DIRTY,
            0
        );
        assert!(!doc.is_layout_dirty(div));
    }
    assert_eq!(
        doc.set_attr_outcome(
            div,
            local_name!("class"),
            NamespaceId::None,
            None,
            None,
            "b"
        ),
        SetAttrOutcome::Changed
    );
    assert_ne!(
        doc.links(div).expect("links").flags.get() & NODE_STYLE_DIRTY,
        0
    );

    let blue = style::color::AbsoluteColor::srgb_legacy(0, 0, 255, 1.0);
    for _ in 0..2 {
        assert_eq!(
            doc.set_attr_outcome(
                div,
                local_name!("style"),
                NamespaceId::None,
                None,
                None,
                "color: blue"
            ),
            SetAttrOutcome::Changed
        );
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, div), blue);
    }

    let custom = Namespace::from("urn:test:a");
    let local = LocalName::from("custom");
    assert_eq!(
        doc.set_attr_outcome(
            div,
            local.clone(),
            NamespaceId::Custom,
            Some(Prefix::from("a")),
            Some(&custom),
            "v"
        ),
        SetAttrOutcome::Changed
    );
    assert_eq!(
        doc.set_attr_outcome(
            div,
            local.clone(),
            NamespaceId::Custom,
            Some(Prefix::from("a")),
            Some(&custom),
            "v"
        ),
        SetAttrOutcome::Unchanged
    );
    assert_eq!(
        doc.set_attr_outcome(
            div,
            local.clone(),
            NamespaceId::Custom,
            Some(Prefix::from("b")),
            Some(&custom),
            "v"
        ),
        SetAttrOutcome::Changed
    );
    let index = doc
        .element(div)
        .expect("element")
        .attrs(&doc.attr_pool)
        .iter()
        .position(|attr| doc.attr_pool.names.name(attr.name) == &local)
        .expect("custom attr");
    assert_eq!(doc.attr_prefix(div, index), Some(&Prefix::from("b")));
}

#[test]
fn id_change_updates_fragment_index_without_losing_duplicates() {
    let mut doc = Document::from_html("<div id=\"dup\"></div><span id=\"dup\"></span>");
    let div = doc
        .query_selector(doc.root(), "div")
        .expect("selector")
        .expect("div");
    let span = doc
        .query_selector(doc.root(), "span")
        .expect("selector")
        .expect("span");
    assert_eq!(
        doc.set_attr_outcome(
            div,
            local_name!("id"),
            NamespaceId::None,
            None,
            None,
            "moved"
        ),
        SetAttrOutcome::Changed
    );
    assert_eq!(doc.get_element_by_id("moved"), Some(div));
    assert_eq!(doc.get_element_by_id("dup"), Some(span));

    let long_a = "a".repeat(80);
    let long_b = "b".repeat(80);
    assert_eq!(
        doc.set_attr_outcome(
            div,
            local_name!("id"),
            NamespaceId::None,
            None,
            None,
            &long_a
        ),
        SetAttrOutcome::Changed
    );
    assert_eq!(doc.get_element_by_id(&long_a), Some(div));
    assert_eq!(
        doc.set_attr_outcome(
            div,
            local_name!("id"),
            NamespaceId::None,
            None,
            None,
            &long_b
        ),
        SetAttrOutcome::Changed
    );
    assert_eq!(doc.get_element_by_id(&long_b), Some(div));
    assert_eq!(doc.get_element_by_id("dup"), Some(span));
}

#[test]
fn styled_element_detached_changed_and_reinserted_restyles() {
    let mut doc = Document::from_html(
        "<!doctype html><style>.hot { color: rgb(1, 2, 3); } \
             .warm { color: rgb(4, 5, 6); }</style>\
             <body><div id=\"p\"><span id=\"c\">x</span></div></body>",
    );
    doc.resolve_styles();
    doc.clear_all_layout_dirty();
    let p = doc.get_element_by_id("p").expect("p");
    let c = doc.get_element_by_id("c").expect("c");
    let body = doc
        .query_selector(doc.root(), "body")
        .expect("selector")
        .expect("body");
    doc.detach_node(p);
    assert_eq!(
        doc.set_attr_outcome(
            c,
            local_name!("class"),
            NamespaceId::None,
            None,
            None,
            "hot"
        ),
        SetAttrOutcome::Changed
    );
    assert_eq!(
        doc.set_attr_outcome(
            p,
            local_name!("class"),
            NamespaceId::None,
            None,
            None,
            "warm"
        ),
        SetAttrOutcome::Changed
    );
    assert_eq!(
        doc.set_attr_outcome(
            p,
            local_name!("align"),
            NamespaceId::None,
            None,
            None,
            "center"
        ),
        SetAttrOutcome::Changed
    );
    assert!(doc.append_child(body, p));
    assert!(doc.is_layout_dirty(p));
    assert!(doc.has_dirty_layout_descendants(doc.root()));
    doc.resolve_styles();
    assert_eq!(
        computed_color(&doc, c),
        style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0)
    );
    assert_eq!(
        computed_color(&doc, p),
        style::color::AbsoluteColor::srgb_legacy(4, 5, 6, 1.0)
    );
}

#[test]
fn attr_change_between_style_pass_and_layout_pass_keeps_marks() {
    let run = |clear_layout: bool| {
        let mut doc = Document::from_html(
            "<!doctype html><style>.a { color: rgb(10, 20, 30); }</style>\
                 <div id=\"d\" title=\"t1\">x</div>",
        );
        doc.resolve_styles();
        let d = doc.get_element_by_id("d").expect("d");
        assert_eq!(
            doc.links(d).expect("links").flags.get() & NODE_STYLE_DIRTY,
            0
        );
        if clear_layout {
            doc.clear_all_layout_dirty();
            doc.resolve_styles();
        }
        assert_eq!(
            doc.set_attr_outcome(d, local_name!("class"), NamespaceId::None, None, None, "a"),
            SetAttrOutcome::Changed
        );
        assert_eq!(
            doc.set_attr_outcome(d, local_name!("title"), NamespaceId::None, None, None, "t2"),
            SetAttrOutcome::Changed
        );
        assert_ne!(
            doc.links(d).expect("links").flags.get() & NODE_STYLE_DIRTY,
            0
        );
        assert!(doc.is_layout_dirty(d));
        assert!(doc.has_dirty_layout_descendants(doc.root()));
        doc.resolve_styles();
        assert_eq!(
            computed_color(&doc, d),
            style::color::AbsoluteColor::srgb_legacy(10, 20, 30, 1.0)
        );
    };
    run(false);
    run(true);

    let mut doc = Document::from_html(
        "<!doctype html><html><body>\
             <div id=\"connected\" title=\"old\">x</div>\
             <div id=\"host\"><span id=\"slotted\" title=\"old\">s</span></div>\
             </body></html>",
    );
    let connected = doc.get_element_by_id("connected").expect("connected");
    let host = doc.get_element_by_id("host").expect("host");
    let slotted = doc.get_element_by_id("slotted").expect("slotted");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    let in_shadow = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    doc.set_attr(
        in_shadow,
        LocalName::from("id"),
        NamespaceId::None,
        None,
        "in-shadow",
    );
    doc.set_attr(
        in_shadow,
        LocalName::from("title"),
        NamespaceId::None,
        None,
        "old",
    );
    let slot = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
    doc.append_child(shadow, slot);
    doc.append_child(shadow, in_shadow);
    doc.add_author_stylesheet(
        "#connected[title=\"new\"] { color: rgb(1, 2, 3); } \
             #slotted[title=\"new\"] { color: rgb(4, 5, 6); }",
    );
    doc.add_shadow_stylesheet(shadow, "#in-shadow[title=\"new\"] { color: rgb(7, 8, 9); }");
    doc.resolve_styles();
    assert_eq!(doc.assigned_slot.get(&slotted), Some(&slot));
    doc.clear_all_layout_dirty();
    doc.request_full_restyle();
    for node in [connected, in_shadow, slotted] {
        assert_eq!(
            doc.set_attr_outcome(
                node,
                local_name!("title"),
                NamespaceId::None,
                None,
                None,
                "new"
            ),
            SetAttrOutcome::Changed
        );
        assert!(doc.is_layout_dirty(node));
        assert!(doc.has_dirty_layout_descendants(doc.root()));
    }
    doc.resolve_styles();
    assert_eq!(
        computed_color(&doc, connected),
        style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0)
    );
    assert_eq!(
        computed_color(&doc, in_shadow),
        style::color::AbsoluteColor::srgb_legacy(7, 8, 9, 1.0)
    );
    assert_eq!(
        computed_color(&doc, slotted),
        style::color::AbsoluteColor::srgb_legacy(4, 5, 6, 1.0)
    );
}

fn preorder_nodes(doc: &Document, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        out.push(id);
        let children = doc.children(id);
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    out
}

fn deep_clone_slow(doc: &mut Document, node: NodeId) -> NodeId {
    let kind = doc.links(node).expect("node").kind;
    let clone = match kind {
        NodeKind::Text => {
            let text = doc.text(node).unwrap_or("").to_owned();
            doc.create_text(&text)
        }
        NodeKind::Comment => {
            let text = doc.text(node).unwrap_or("").to_owned();
            doc.create_comment(&text)
        }
        NodeKind::Element => doc
            .clone_element_slow(node, crate::CloneOptions::DOM)
            .expect("element clone"),
        NodeKind::DocumentType => {
            let info = doc.doctype_info(node).expect("doctype").clone();
            doc.create_document_type(&info.name, &info.public_id, &info.system_id)
        }
        NodeKind::ProcessingInstruction => {
            let info = doc.pi_info(node).expect("pi").clone();
            doc.create_processing_instruction(&info.target, &info.data)
        }
        NodeKind::Document => doc.create_node(NodeKind::Document),
        NodeKind::ShadowRoot => return node,
    };
    let template_contents = doc.element(node).and_then(|el| {
        (el.ns().is_html() && &**doc.tag_name(el) == "template")
            .then(|| el.template_contents())
            .flatten()
    });
    if let Some(src_contents) = template_contents {
        let dst_contents = doc.create_node(NodeKind::Document);
        doc.set_template_contents(clone, Some(dst_contents));
        for child in doc.children(src_contents) {
            let child_clone = deep_clone_slow(doc, child);
            doc.append_fresh_child(dst_contents, child_clone);
        }
    }
    for child in doc.children(node) {
        let child_clone = deep_clone_slow(doc, child);
        doc.append_fresh_child(clone, child_clone);
    }
    clone
}

fn remove_style_property(doc: &mut Document, node: NodeId, name: &str) -> bool {
    let id = style::properties::PropertyId::parse_enabled_for_all_content(name).expect("property");
    doc.change_inline_style(node, |block, _| {
        let first = block.first_declaration_to_remove(&id)?;
        let mut changed = block.clone();
        changed.remove_property(&id, first);
        Some(changed)
    })
}

fn assert_same_computed_style(doc: &Document, a: NodeId, b: NodeId) {
    match (doc.computed_style(a), doc.computed_style(b)) {
        (Some(a), Some(b)) => {
            assert_eq!(a.get_color(), b.get_color());
            assert_eq!(a.get_background(), b.get_background());
            assert_eq!(a.get_box(), b.get_box());
            assert_eq!(a.get_position(), b.get_position());
            assert_eq!(a.get_margin(), b.get_margin());
            assert_eq!(a.get_padding(), b.get_padding());
            assert_eq!(a.get_inherited_text(), b.get_inherited_text());
        }
        (None, None) => {}
        _ => panic!("one node has computed style and the other does not"),
    }
}

#[test]
fn fast_clone_matches_slow_set_attr_clone_parity() {
    let html = r##"<!doctype html>
<html><head><style>
.col-md-1 { width: 11px; }
.glyphicon.glyphicon-remove { width: 12px; }
#row-id { width: 13px; }
[aria-hidden="true"] { width: 14px; }
a:link { color: rgb(2, 3, 4); }
[width="12"] { width: 15px; }
</style></head><body>
<div id="row-id" class="row" style="color: rgb(10, 20, 30)" data-long="012345678901234567890123456789012345">
  <div class="col-md-1">1</div>
  <div class="col-md-4"><a class="lbl" href="#x" name="anc">Label</a></div>
  <div class="col-md-1"><a class="glyphicon glyphicon-remove" aria-hidden="true"></a></div>
  <div class="col-md-6" width="12"><span>more text here</span></div>
  <svg class="icon"><use xlink:href="#icon"></use></svg>
  <!--a long comment-->
</div>
</body></html>"##;
    let mut doc = Document::from_html(html);
    let row = doc.get_element_by_id("row-id").expect("row");
    let body = doc
        .query_selector(doc.root(), "body")
        .expect("query")
        .expect("body");
    let svg_use = doc
        .query_selector(doc.root(), "use")
        .expect("query")
        .expect("use");
    let custom_ns = Namespace::from("urn:custom");
    assert!(doc.set_attr_with_custom_ns(
        svg_use,
        LocalName::from("mark"),
        NamespaceId::Custom,
        Some(Prefix::from("c")),
        Some(&custom_ns),
        "custom-value",
    ));
    let deferred_el = doc
        .query_selector(row, ".col-md-1")
        .expect("query")
        .expect("col-md-1");
    assert!(doc.set_attr(
        deferred_el,
        local_name!("style"),
        NamespaceId::None,
        None,
        "color: rgb(5, 6, 7); margin-top: 1px;",
    ));
    doc.resolve_styles();
    assert!(doc.change_inline_style(deferred_el, |block, _| Some(block.clone())));
    let unparsed_el = doc
        .query_selector(row, "[width=\"12\"]")
        .expect("query")
        .expect("width");
    assert!(doc.set_attr(
        unparsed_el,
        local_name!("style"),
        NamespaceId::None,
        None,
        "margin-top: 4px",
    ));
    let huge_text = doc.create_text(&"z".repeat(TEXT_CHUNK_BYTES * 4 + 16));
    assert!(doc.append_child(row, huge_text));
    doc.set_url(Url::parse("https://example.test/page#row-id").expect("url"));
    // No rule reads `:hover`, so this reports that no restyle is needed.
    assert!(!doc.set_hover_node(deferred_el));
    assert!(doc
        .element(row)
        .expect("row")
        .state()
        .contains(ElementState::URLTARGET));
    assert!(doc
        .element(deferred_el)
        .expect("deferred")
        .state()
        .contains(ElementState::HOVER));

    let baseline_live = doc.live_node_count();
    let baseline_attrs = doc.attr_pool.attrs.len();
    let baseline_classes = doc.attr_pool.classes.len();
    let baseline_deferred = doc.strings.deferred_count();
    let baseline_text = doc.text_buf.total_bytes();

    let classes_before = doc.attr_pool.classes.len();
    let text_before = doc.text_buf.total_bytes();
    let fast = doc.deep_clone_node(row);
    assert_eq!(
        doc.attr_pool.classes.len(),
        classes_before,
        "fast clone adds no class tokens"
    );
    assert_eq!(
        doc.text_buf.total_bytes(),
        text_before,
        "fast clone copies no text bytes"
    );
    let slow = deep_clone_slow(&mut doc, row);

    let fast_wrap = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let slow_wrap = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    assert!(doc.append_child(body, fast_wrap));
    assert!(doc.append_child(body, slow_wrap));
    assert!(doc.append_child(fast_wrap, fast));
    assert!(doc.append_child(slow_wrap, slow));

    assert_eq!(doc.outer_html(fast), doc.outer_html(slow));

    let selectors = [
        ".col-md-1",
        ".glyphicon.glyphicon-remove",
        "#row-id",
        "[aria-hidden=\"true\"]",
        "a[href=\"#x\"]",
    ];
    let fast_order = preorder_nodes(&doc, fast_wrap);
    let slow_order = preorder_nodes(&doc, slow_wrap);
    assert_eq!(fast_order.len(), slow_order.len());
    let fast_pos = |nodes: &[NodeId], id: NodeId| {
        nodes
            .iter()
            .position(|&node| node == id)
            .expect("in preorder")
    };
    for selector in selectors {
        let fast_all = doc.query_selector_all(fast_wrap, selector).expect("query");
        let slow_all = doc.query_selector_all(slow_wrap, selector).expect("query");
        let fast_positions: Vec<usize> = fast_all
            .iter()
            .map(|&id| fast_pos(&fast_order, id))
            .collect();
        let slow_positions: Vec<usize> = slow_all
            .iter()
            .map(|&id| fast_pos(&slow_order, id))
            .collect();
        assert_eq!(
            fast_positions, slow_positions,
            "selector {selector} matches identically"
        );
        let fast_one = doc
            .query_selector(fast_wrap, selector)
            .expect("query")
            .map(|id| fast_pos(&fast_order, id));
        let slow_one = doc
            .query_selector(slow_wrap, selector)
            .expect("query")
            .map(|id| fast_pos(&slow_order, id));
        assert_eq!(
            fast_one, slow_one,
            "first match for {selector} matches identically"
        );
    }

    doc.resolve_styles();
    let fast_nodes = preorder_nodes(&doc, fast);
    let slow_nodes = preorder_nodes(&doc, slow);
    assert_eq!(fast_nodes.len(), slow_nodes.len());
    for (&a, &b) in fast_nodes.iter().zip(slow_nodes.iter()) {
        assert_same_computed_style(&doc, a, b);
    }
    for &node in fast_nodes.iter().chain(slow_nodes.iter()) {
        let state = doc
            .element(node)
            .map_or(ElementState::empty(), |el| el.state());
        assert!(!state.intersects(
            ElementState::HOVER
                | ElementState::ACTIVE
                | ElementState::FOCUS
                | ElementState::URLTARGET
                | ElementState::VISITED
        ));
    }

    let src_class = doc
        .query_selector(row, ".col-md-1")
        .expect("query")
        .expect("src class");
    let fast_class = doc
        .query_selector(fast, ".col-md-1")
        .expect("query")
        .expect("fast class");
    assert_eq!(
        doc.attr(fast_class, &local_name!("class")),
        Some("col-md-1")
    );
    assert!(doc.set_attr(
        src_class,
        local_name!("class"),
        NamespaceId::None,
        None,
        "src-changed",
    ));
    assert_eq!(
        doc.attr(fast_class, &local_name!("class")),
        Some("col-md-1")
    );
    assert!(doc.set_attr(
        fast_class,
        local_name!("class"),
        NamespaceId::None,
        None,
        "fast-changed",
    ));
    assert_eq!(
        doc.attr(src_class, &local_name!("class")),
        Some("src-changed")
    );

    let src_style_before = doc
        .attr(src_class, &local_name!("style"))
        .expect("src style")
        .to_owned();
    let fast_style_before = doc
        .attr(fast_class, &local_name!("style"))
        .expect("fast style")
        .to_owned();
    assert_eq!(src_style_before, fast_style_before);
    assert!(remove_style_property(&mut doc, src_class, "margin-top"));
    let src_style_after = doc
        .attr(src_class, &local_name!("style"))
        .expect("src style")
        .to_owned();
    assert_ne!(src_style_after, src_style_before);
    assert_eq!(
        doc.attr(fast_class, &local_name!("style")),
        Some(fast_style_before.as_str())
    );
    assert!(remove_style_property(&mut doc, fast_class, "color"));
    let fast_style_after = doc
        .attr(fast_class, &local_name!("style"))
        .expect("fast style")
        .to_owned();
    assert_ne!(fast_style_after, fast_style_before);
    assert_eq!(
        doc.attr(src_class, &local_name!("style")),
        Some(src_style_after.as_str())
    );

    let src_span = doc
        .query_selector(row, "span")
        .expect("query")
        .expect("src span");
    let fast_span = doc
        .query_selector(fast, "span")
        .expect("query")
        .expect("fast span");
    let src_text = doc.child_at(src_span, 0).expect("src text");
    let fast_text = doc.child_at(fast_span, 0).expect("fast text");
    assert_eq!(doc.text(src_text), Some("more text here"));
    assert!(doc.set_text(src_text, "short"));
    assert_eq!(doc.text(fast_text), Some("more text here"));
    assert!(doc.set_text(fast_text, "tiny"));
    assert_eq!(doc.text(src_text), Some("short"));

    let src_anchor = doc
        .query_selector(row, ".glyphicon.glyphicon-remove")
        .expect("query")
        .expect("src anchor");
    let fast_anchor = doc
        .query_selector(fast, ".glyphicon.glyphicon-remove")
        .expect("query")
        .expect("fast anchor");
    assert!(doc.remove_attr(src_anchor, &local_name!("aria-hidden"), NamespaceId::None,));
    assert_eq!(
        doc.attr(fast_anchor, &local_name!("aria-hidden")),
        Some("true")
    );
    let src_width = doc
        .query_selector(row, "[width=\"12\"]")
        .expect("query")
        .expect("src width");
    let fast_width = doc
        .query_selector(fast, "[width=\"12\"]")
        .expect("query")
        .expect("fast width");
    assert!(doc.remove_attr(fast_width, &local_name!("width"), NamespaceId::None,));
    assert_eq!(doc.attr(src_width, &local_name!("width")), Some("12"));

    doc.remove_node(fast);
    doc.remove_node(slow);
    doc.remove_node(fast_wrap);
    doc.remove_node(slow_wrap);
    doc.release_scratch();
    assert!(doc.live_node_count() <= baseline_live);
    assert!(doc.attr_pool.attrs.len() <= baseline_attrs);
    // Elements with equal class text share one range, so the baseline has no spare tokens to drop.
    assert!(
        doc.attr_pool.classes.len() <= baseline_classes + 1,
        "{} class tokens, {baseline_classes} before",
        doc.attr_pool.classes.len()
    );
    assert!(doc.strings.deferred_count() <= baseline_deferred);
    assert!(doc.text_buf.total_bytes() <= baseline_text);
}

#[test]
fn append_text_in_place_on_shared_span_keeps_both_nodes_independent() {
    fn run_case(original: &str) {
        for source_first in [true, false] {
            let mut doc = Document::new();
            let src = doc.create_text(original);
            let dst = doc.deep_clone_node(src);
            assert_eq!(doc.text(dst), Some(original));
            let src_expected = format!("{original}-src");
            let dst_expected = format!("{original}-dst");
            if source_first {
                assert!(doc.append_text_in_place(src, "-src"));
                assert_eq!(doc.text(dst), Some(original));
                assert!(doc.append_text_in_place(dst, "-dst"));
            } else {
                assert!(doc.append_text_in_place(dst, "-dst"));
                assert_eq!(doc.text(src), Some(original));
                assert!(doc.append_text_in_place(src, "-src"));
            }
            assert_eq!(doc.text(src), Some(src_expected.as_str()));
            assert_eq!(doc.text(dst), Some(dst_expected.as_str()));
        }
    }
    run_case("hello world!");
    run_case(&"x".repeat(TEXT_CHUNK_BYTES + 16));
}

#[test]
fn shared_class_and_text_accounting_compacts_after_drops_and_preserves_sharing() {
    let mut doc = Document::new();
    let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    assert!(doc.set_attr(
        div,
        local_name!("class"),
        NamespaceId::None,
        None,
        "a b c d e f",
    ));
    let text = doc.create_text("shared text");
    assert!(doc.append_child(div, text));
    let classes_before = doc.attr_pool.classes.len();
    let text_before = doc.text_buf.total_bytes();
    assert_eq!(classes_before, 6);
    assert_eq!(text_before, "shared text".len());

    let clones: Vec<NodeId> = (0..200).map(|_| doc.deep_clone_node(div)).collect();
    assert_eq!(doc.attr_pool.classes.len(), classes_before);
    assert_eq!(doc.text_buf.total_bytes(), text_before);

    for &clone in &clones[..180] {
        doc.remove_node(clone);
    }
    assert!(doc.dead_attrs_exceed_live());
    doc.compact_attr_and_string_pools();
    doc.compact_text_buffer();

    assert_eq!(doc.attr_pool.classes.len(), 6);
    assert_eq!(doc.text_buf.total_bytes(), "shared text".len());
    let expected = [
        style::values::AtomIdent::from("a"),
        style::values::AtomIdent::from("b"),
        style::values::AtomIdent::from("c"),
        style::values::AtomIdent::from("d"),
        style::values::AtomIdent::from("e"),
        style::values::AtomIdent::from("f"),
    ];
    for &clone in &clones[180..] {
        let el = doc.element(clone).expect("clone element");
        assert_eq!(el.classes(&doc.attr_pool), &expected);
        let text_node = doc.child_at(clone, 0).expect("text child");
        assert_eq!(doc.text(text_node), Some("shared text"));
    }
}

#[test]
fn clone_falls_back_for_iframe_form_fieldset_and_contenteditable() {
    let mut doc = Document::new();
    let iframe = doc.create_element(LocalName::from("iframe"), NamespaceId::Html, None);
    let before = doc.rare_doc.as_ref().map_or(0, |rare| rare.iframe_elements);
    let iframe_clone = doc.deep_clone_node(iframe);
    let after = doc.rare_doc.as_ref().map_or(0, |rare| rare.iframe_elements);
    assert_eq!(after, before + 1);
    assert!(doc.has_iframe_elements());
    assert_ne!(iframe_clone, iframe);
    let upper = doc.create_element(LocalName::from("IFRAME"), NamespaceId::Xml, None);
    let before = doc.rare_doc.as_ref().map_or(0, |rare| rare.iframe_elements);
    let upper_clone = doc.deep_clone_node(upper);
    let after = doc.rare_doc.as_ref().map_or(0, |rare| rare.iframe_elements);
    assert_eq!(after, before + 1);
    assert_ne!(upper_clone, upper);

    let form = doc.create_element(LocalName::from("form"), NamespaceId::Html, None);
    assert!(!doc.can_fast_clone_element(doc.element(form).expect("form")));
    let form_clone = doc.deep_clone_node(form);
    assert_ne!(form_clone, form);

    let mut field_doc = Document::from_html(
        "<html><body><fieldset id='fs' disabled><input></fieldset></body></html>",
    );
    let fieldset = field_doc.get_element_by_id("fs").expect("fieldset");
    assert!(!field_doc.can_fast_clone_element(field_doc.element(fieldset).expect("fieldset")));
    assert_eq!(
        field_doc
            .rare_doc
            .as_ref()
            .map_or(0, |rare| rare.disabled_container_attr_count),
        1
    );
    let fieldset_clone = field_doc.deep_clone_node(fieldset);
    assert_eq!(
        field_doc
            .rare_doc
            .as_ref()
            .map_or(0, |rare| rare.disabled_container_attr_count),
        2
    );
    assert_eq!(field_doc.child_count(fieldset_clone), 1);
    field_doc.remove_node(fieldset_clone);
    assert_eq!(
        field_doc
            .rare_doc
            .as_ref()
            .map_or(0, |rare| rare.disabled_container_attr_count),
        1
    );
    field_doc.remove_node(fieldset);
    assert_eq!(
        field_doc
            .rare_doc
            .as_ref()
            .map_or(0, |rare| rare.disabled_container_attr_count),
        0
    );

    let mut ce_doc = Document::from_html(
        "<html><body><div id='ce' contenteditable='true'><span id='leaf'>a</span></div>\
             <div id='cef' contenteditable='false'></div></body></html>",
    );
    let ce = ce_doc.get_element_by_id("ce").expect("ce");
    let leaf = ce_doc.get_element_by_id("leaf").expect("leaf");
    let cef = ce_doc.get_element_by_id("cef").expect("cef");
    assert_eq!(
        ce_doc
            .rare_doc
            .as_ref()
            .map_or(0, |rare| rare.contenteditable_attr_count),
        2
    );
    assert!(!ce_doc.can_fast_clone_element(ce_doc.element(ce).expect("ce")));
    assert!(!ce_doc.can_fast_clone_element(ce_doc.element(leaf).expect("leaf")));
    assert!(!ce_doc.can_fast_clone_element(ce_doc.element(cef).expect("cef")));
    assert!(ce_doc.element(leaf).expect("leaf").flags & EL_CONTENTEDITABLE != 0);

    let leaf_clone = ce_doc.deep_clone_node(leaf);
    assert_eq!(
        ce_doc.element(leaf_clone).expect("leaf clone").flags & EL_CONTENTEDITABLE,
        0
    );
    assert_eq!(
        ce_doc
            .rare_doc
            .as_ref()
            .map_or(0, |rare| rare.contenteditable_attr_count),
        2
    );
    let ce_clone = ce_doc.deep_clone_node(ce);
    assert_eq!(
        ce_doc
            .rare_doc
            .as_ref()
            .map_or(0, |rare| rare.contenteditable_attr_count),
        3
    );
    assert_eq!(ce_doc.child_count(ce_clone), 1);
    let cef_clone = ce_doc.deep_clone_node(cef);
    assert_eq!(
        ce_doc
            .rare_doc
            .as_ref()
            .map_or(0, |rare| rare.contenteditable_attr_count),
        4
    );
    assert_eq!(
        ce_doc.element(cef_clone).expect("cef clone").flags & EL_CONTENTEDITABLE,
        0
    );
    ce_doc.remove_node(leaf_clone);
    ce_doc.remove_node(ce_clone);
    ce_doc.remove_node(cef_clone);
    assert_eq!(
        ce_doc
            .rare_doc
            .as_ref()
            .map_or(0, |rare| rare.contenteditable_attr_count),
        2
    );
    ce_doc.remove_node(ce);
    ce_doc.remove_node(cef);
    assert_eq!(
        ce_doc
            .rare_doc
            .as_ref()
            .map_or(0, |rare| rare.contenteditable_attr_count),
        0
    );
}

#[test]
fn equal_attribute_write_leaves_no_damage() {
    let mut doc = Document::from_html("<!doctype html><div id=d data-k=1></div>");
    let div = doc.get_element_by_id("d").expect("div");
    doc.resolve_styles();
    doc.take_damage();
    assert_eq!(
        doc.set_attr_outcome(
            div,
            LocalName::from("data-k"),
            NamespaceId::None,
            None,
            None,
            "1",
        ),
        SetAttrOutcome::Unchanged
    );
    assert!(doc.damage().is_empty());
    assert_eq!(doc.links(div).expect("links").flags() & NODE_STYLE_DIRTY, 0);
    assert!(doc.set_attr(
        div,
        local_name!("style"),
        NamespaceId::None,
        None,
        "color: red"
    ));
    doc.take_damage();
    assert_eq!(
        doc.set_attr_outcome(
            div,
            local_name!("style"),
            NamespaceId::None,
            None,
            None,
            "color: red",
        ),
        SetAttrOutcome::Changed
    );
    assert!(doc.damage().contains(Damage::STYLE));
}

#[test]
fn changed_attribute_restyles_through_a_late_selector() {
    let mut doc = Document::from_html("<!doctype html><div id=d></div>");
    let div = doc.get_element_by_id("d").expect("div");
    doc.resolve_styles();
    assert!(doc.set_attr(div, LocalName::from("data-k"), NamespaceId::None, None, "1"));
    doc.resolve_styles();
    let default = computed_color(&doc, div);
    doc.add_author_stylesheet("[data-k=\"1\"] { color: rgb(1, 2, 3) }");
    doc.resolve_styles();
    let matched = style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0);
    assert_ne!(default, matched);
    assert_eq!(computed_color(&doc, div), matched);
    assert!(doc.set_attr(div, LocalName::from("data-k"), NamespaceId::None, None, "2"));
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, div), default);
    assert!(doc.set_attr(div, LocalName::from("data-k"), NamespaceId::None, None, "1"));
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, div), matched);
}

#[test]
fn changed_id_leaves_the_old_id_unindexed() {
    let mut doc = Document::from_html("<!doctype html><div id=old></div>");
    let div = doc.get_element_by_id("old").expect("div");
    assert!(doc.set_attr(div, local_name!("id"), NamespaceId::None, None, "new"));
    assert_eq!(doc.get_element_by_id("old"), None);
    assert_eq!(doc.get_element_by_id("new"), Some(div));
    assert!(doc.remove_attr(div, &local_name!("id"), NamespaceId::None));
    assert_eq!(doc.get_element_by_id("new"), None);
}

#[test]
fn set_text_equal_text_keeps_damage_and_shares_stay_intact() {
    let mut doc = Document::from_html("<!doctype html><div id=d>héllo wörld</div>");
    let div = doc.get_element_by_id("d").expect("div");
    let text = doc.child_at(div, 0).expect("text");
    doc.resolve_styles();
    doc.take_damage();
    assert!(doc.set_text(text, "héllo wörld"));
    assert!(doc.damage().is_empty());
    let clone = doc.deep_clone_node(text);
    assert!(doc.set_text(text, "héllo wö"));
    assert_eq!(doc.text(text), Some("héllo wö"));
    assert_eq!(doc.text(clone), Some("héllo wörld"));
    assert!(doc.set_text(clone, "a much longer replacement"));
    assert_eq!(doc.text(clone), Some("a much longer replacement"));
    assert_eq!(doc.text(text), Some("héllo wö"));
}

#[test]
fn listed_tag_predicates_need_html_elements_with_the_listed_tag() {
    let mut doc = Document::new();
    for (ns, tag, want) in [
        (NamespaceId::Html, "select", true),
        (NamespaceId::Html, "textarea", true),
        (NamespaceId::Html, "div", false),
        (NamespaceId::Svg, "select", false),
    ] {
        let node = doc.create_element(LocalName::from(tag), ns, None);
        assert_eq!(doc.owns_descendant_state(node), want, "{tag} {ns:?}");
    }
    for (ns, tag, attr, want) in [
        (NamespaceId::Html, "li", "value", true),
        (NamespaceId::Html, "ol", "start", true),
        (NamespaceId::Html, "ol", "reversed", true),
        (NamespaceId::Html, "div", "value", false),
        (NamespaceId::Svg, "li", "value", false),
    ] {
        let node = doc.create_element(LocalName::from(tag), ns, None);
        let local = LocalName::from(attr);
        let got = doc.attr_affects_generated_content(node, &local, NamespaceId::None);
        assert_eq!(got, want, "{tag} {attr} {ns:?}");
    }
    for (ns, tag, attr, want) in [
        (NamespaceId::Html, "input", "value", true),
        (NamespaceId::Html, "input", "placeholder", true),
        (NamespaceId::Html, "textarea", "placeholder", true),
        (NamespaceId::Html, "textarea", "value", false),
        (NamespaceId::Html, "div", "value", false),
        (NamespaceId::Svg, "input", "value", false),
    ] {
        let node = doc.create_element(LocalName::from(tag), ns, None);
        let local = LocalName::from(attr);
        let got = doc.attr_is_shown_text(node, &local, NamespaceId::None);
        assert_eq!(got, want, "{tag} {attr} {ns:?}");
    }
    for (ns, tag, want) in [
        (NamespaceId::Html, "img", true),
        (NamespaceId::Html, "div", false),
        (NamespaceId::Svg, "img", false),
    ] {
        let node = doc.create_element(LocalName::from(tag), ns, None);
        let got = doc.image_without_picture(node);
        assert_eq!(got, want, "{tag} {ns:?}");
    }
}

#[test]
fn attribute_tag_lists_match_only_listed_html_elements() {
    for (ns, tag, want) in [
        (NamespaceId::Html, "fieldset", 1u32),
        (NamespaceId::Html, "optgroup", 1),
        (NamespaceId::Html, "div", 0),
        (NamespaceId::Svg, "fieldset", 0),
    ] {
        let mut doc = Document::new();
        let node = doc.create_element(LocalName::from(tag), ns, None);
        doc.set_attr(node, local_name!("disabled"), NamespaceId::None, None, "");
        let rare = doc.rare_doc.as_deref();
        let count = rare.map_or(0, |rare| rare.disabled_container_attr_count);
        assert_eq!(count, want, "set_attr {tag} {ns:?}");
        let mut doc = Document::new();
        let node = doc.create_element(LocalName::from(tag), ns, None);
        doc.push_fresh_attr(node, local_name!("disabled"), NamespaceId::None, None, "");
        let name = local_name!("contenteditable");
        doc.push_fresh_attr(node, name, NamespaceId::None, None, "");
        let rare = doc.rare_doc.as_deref();
        let disabled = rare.map_or(0, |rare| rare.disabled_container_attr_count);
        assert_eq!(disabled, want, "push_fresh_attr {tag} {ns:?}");
        let editable = rare.map_or(0, |rare| rare.contenteditable_attr_count);
        assert_eq!(editable, u32::from(ns.is_html()), "ce {tag} {ns:?}");
    }
}

#[test]
fn base_link_and_option_tag_lists_need_their_html_tags() {
    let url = Url::parse("https://start.test/page").expect("URL");
    let mut doc = Document::parse_html(
        "<!doctype html><html><head id=h></head><body id=b></body></html>",
        url,
        Viewport::default(),
    );
    let head = doc.get_element_by_id("h").expect("head");
    for (ns, tag, moves) in [
        (NamespaceId::Svg, "base", false),
        (NamespaceId::Html, "div", false),
        (NamespaceId::Html, "base", true),
    ] {
        let node = doc.create_element(LocalName::from(tag), ns, None);
        doc.append_child(head, node);
        let href = local_name!("href");
        doc.set_attr(node, href, NamespaceId::None, None, "https://moved.test/");
        let moved = doc.base_url().as_str() == "https://moved.test/";
        assert_eq!(moved, moves, "base {tag} {ns:?}");
    }
    for (ns, tag, dropped) in [
        (NamespaceId::Svg, "link", false),
        (NamespaceId::Html, "div", false),
        (NamespaceId::Html, "link", true),
    ] {
        let node = doc.create_element(LocalName::from(tag), ns, None);
        doc.append_child(head, node);
        let rare = doc.rare_doc.as_deref_mut().expect("rare document data");
        rare.linked_stylesheet_urls
            .insert(node, "sheet.css".to_owned());
        doc.set_attr(
            node,
            local_name!("href"),
            NamespaceId::None,
            None,
            "new.css",
        );
        let kept = doc
            .rare_doc
            .as_deref()
            .is_some_and(|rare| rare.linked_stylesheet_urls.contains_key(&node));
        assert_eq!(!kept, dropped, "link {tag} {ns:?}");
    }
    let body = doc.get_element_by_id("b").expect("body");
    let select = doc.create_element(LocalName::from("select"), NamespaceId::Html, None);
    doc.append_child(body, select);
    for (ns, tag, chosen) in [
        (NamespaceId::Svg, "option", false),
        (NamespaceId::Html, "div", false),
        (NamespaceId::Html, "option", true),
    ] {
        let node = doc.create_element(LocalName::from(tag), ns, None);
        doc.append_child(select, node);
        let selected_attr = local_name!("selected");
        doc.set_attr(node, selected_attr, NamespaceId::None, None, "");
        let el = doc.element(select).expect("select");
        let selected = el.rare().and_then(|rare| rare.selected_option);
        assert_eq!(selected, chosen.then_some(node), "option {tag} {ns:?}");
    }
}
fn required_input(doc: &mut Document) -> NodeId {
    let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
    doc.set_attr(input, local_name!("required"), NamespaceId::None, None, "");
    input
}
#[test]
fn a_late_select_hears_of_its_options_and_a_search_box_costs_no_checks() {
    let mut doc = Document::from_html("<body><form><input required></form></body>");
    assert!(!doc.has_state_from_children());
    let select = doc.create_element(LocalName::from("select"), NamespaceId::Html, None);
    let option = doc.create_element(LocalName::from("option"), NamespaceId::Html, None);
    assert!(doc.has_state_from_children());
    doc.append_fresh_child(select, option);
    let rare = doc.rare_doc.as_deref().expect("rare data");
    assert!(rare.dirty_controls.contains(&select));
}
#[test]
fn control_around_fieldset_and_moved_subtree_updates_validity() {
    let mut doc = Document::from_html("<form id=f><fieldset id=s></fieldset></form>");
    let form = doc.get_element_by_id("f").expect("form");
    let fieldset = doc.get_element_by_id("s").expect("fieldset");
    let before = required_input(&mut doc);
    assert!(doc.insert_before(fieldset, before));
    doc.resolve_styles();
    let fresh = "<form id=f><input required><fieldset id=s></fieldset></form>";
    assert_form_validity(&doc, "f", fresh, true);
    assert_form_validity(&doc, "s", fresh, false);
    let wrapper = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let inner = required_input(&mut doc);
    assert!(doc.append_child(wrapper, inner));
    assert!(doc.append_child(fieldset, wrapper));
    doc.resolve_styles();
    let fresh =
        "<form id=f><input required><fieldset id=s><div><input required></div></fieldset></form>";
    assert_form_validity(&doc, "f", fresh, true);
    assert_form_validity(&doc, "s", fresh, true);
    let last = required_input(&mut doc);
    assert!(doc.append_child(form, last));
    doc.resolve_styles();
    let fresh = "<form id=f><input required><fieldset id=s><div><input required></div></fieldset><input required></form>";
    assert_form_validity(&doc, "f", fresh, true);
    assert_form_validity(&doc, "s", fresh, true);
}
#[test]
fn removing_a_focused_subtree_clears_focus_within_on_its_ancestors() {
    let mut doc = Document::from_html(
        "<!doctype html><style>div:focus-within{color:rgb(255,0,0)}</style>\
             <div id=d><input id=i><span id=s></span></div><div id=d2><input id=i2></div>",
    );
    doc.resolve_styles();
    let d = doc.get_element_by_id("d").expect("d");
    let i = doc.get_element_by_id("i").expect("i");
    let s = doc.get_element_by_id("s").expect("s");
    let d2 = doc.get_element_by_id("d2").expect("d2");
    let i2 = doc.get_element_by_id("i2").expect("i2");
    assert!(doc.set_focus_to(i));
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, d), red());
    doc.remove_node(s);
    doc.resolve_styles();
    assert_eq!(
        computed_color(&doc, d),
        red(),
        "a sibling going keeps focus"
    );
    assert_eq!(doc.get_focussed_node_id(), Some(i));
    doc.remove_node(i);
    doc.resolve_styles();
    assert_ne!(
        computed_color(&doc, d),
        red(),
        "focus-within clears with its input"
    );
    assert_eq!(doc.get_focussed_node_id(), None);
    assert!(doc.set_focus_to(i2));
    doc.resolve_styles();
    assert_eq!(computed_color(&doc, d2), red());
}
