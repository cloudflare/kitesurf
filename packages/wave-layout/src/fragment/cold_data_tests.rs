// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fragments with the same cold data share one record of it. No fragment may ever see a change that
//! was meant for another one.

use std::collections::HashMap;

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::{DenseNodeFragments, FragmentInit, FragmentTree, SlotKind};
use crate::context::MarginStrut;
use crate::geometry::{PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::round_grid::RoundBackup;
use crate::{BoxId, FragmentId, LayoutEngine};

fn edges(size: f32) -> PhysicalEdges {
    PhysicalEdges {
        top: size,
        right: size,
        bottom: size,
        left: size,
    }
}

fn rect(width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x: 0.0,
        y: 0.0,
        width,
        height,
    }
}

fn padded(tree: &mut FragmentTree, height: f32, padding: f32) -> FragmentId {
    let box_id = BoxId::from_index(0).expect("box id");
    let init = FragmentInit::new(box_id, None, rect(100.0, height));
    tree.alloc_fragment(init.padding(edges(padding)))
}

fn padding(tree: &FragmentTree, id: FragmentId) -> PhysicalEdges {
    tree.get(id).expect("fragment").padding(tree)
}

#[test]
fn fragments_with_the_same_cold_data_share_it_until_one_changes() {
    let mut tree = FragmentTree::new();
    // The heights differ, and only an overflow of its own would make that part of the record. Most
    // rows of a list differ in height alone.
    let [first, second, third] = [20.0, 40.0, 60.0].map(|height| padded(&mut tree, height, 1.0));
    assert_eq!(tree.rare.len(), 1);
    for id in [first, second, third] {
        tree.set_padding(id, edges(1.0));
        tree.set_margin(id, PhysicalEdges::default());
        tree.set_z_index(id, None);
    }
    assert_eq!(tree.rare.len(), 1, "nothing changed");

    tree.set_padding(first, edges(2.0));
    let overflow = PhysicalSize {
        width: 100.0,
        height: 90.0,
    };
    tree.set_scroll_overflow(second, overflow);
    let paddings = [first, second, third].map(|id| padding(&tree, id));
    assert_eq!(paddings, [edges(2.0), edges(1.0), edges(1.0)]);
    let height = |id| {
        let fragment = tree.get(id).expect("fragment");
        fragment.scroll_overflow(&tree).height
    };
    assert_eq!([first, second, third].map(height), [20.0, 90.0, 60.0]);
    assert_eq!(tree.rare.len(), 3);

    tree.set_border(first, edges(3.0));
    tree.set_border(second, edges(3.0));
    tree.set_scroll_overflow(second, overflow);
    assert_eq!(tree.rare.len(), 3, "both have a record of their own by now");
    assert_eq!(padding(&tree, third), edges(1.0));
}

#[test]
fn a_fragment_changes_its_record_in_place_until_another_one_shares_it() {
    let mut tree = FragmentTree::new();
    let first = padded(&mut tree, 20.0, 1.0);
    tree.set_padding(first, edges(2.0));
    assert_eq!(tree.rare.len(), 1);
    let second = padded(&mut tree, 20.0, 2.0);
    assert_eq!(tree.rare.len(), 1);
    tree.set_padding(first, edges(4.0));
    assert_eq!(padding(&tree, second), edges(2.0));
    assert_eq!(padding(&tree, first), edges(4.0));
}

#[test]
fn a_rollback_forgets_the_records_that_it_drops() {
    let mut tree = FragmentTree::new();
    let kept = padded(&mut tree, 20.0, 1.0);
    let mark = tree.mark();
    padded(&mut tree, 20.0, 1.0);
    padded(&mut tree, 20.0, 2.0);
    tree.rollback(mark);
    assert_eq!(tree.rare.len(), 1);
    let other = padded(&mut tree, 20.0, 3.0);
    let second = padded(&mut tree, 20.0, 2.0);
    tree.set_padding(kept, edges(5.0));
    let paddings = [kept, other, second].map(|id| padding(&tree, id));
    assert_eq!(paddings, [edges(5.0), edges(3.0), edges(2.0)]);
}

#[test]
fn records_are_shared_across_the_whole_page() {
    let mut tree = FragmentTree::new();
    let ids: Vec<FragmentId> = (0..2000)
        .map(|index| padded(&mut tree, 20.0, 1.0 + (index % 20) as f32))
        .collect();
    assert_eq!(tree.rare.len(), 20);
    tree.set_padding(ids[0], edges(9.0));
    for (index, &id) in ids.iter().enumerate() {
        let expected = if index == 0 {
            9.0
        } else {
            1.0 + (index % 20) as f32
        };
        assert_eq!(padding(&tree, id), edges(expected), "fragment {index}");
    }
}

#[test]
fn many_padded_boxes_share_one_edge_record() {
    let mut tree = FragmentTree::new();
    let ids: Vec<FragmentId> = (0..2000)
        .map(|index| padded(&mut tree, 20.0 + (index % 7) as f32, 1.0))
        .collect();
    let first = tree
        .get(ids[0])
        .and_then(|fragment| fragment.rare(&tree))
        .map(|record| record.edges);
    assert!(first.is_some());
    for &id in &ids {
        let shared = tree
            .get(id)
            .and_then(|fragment| fragment.rare(&tree))
            .map(|record| record.edges);
        assert_eq!(shared, first);
        assert_eq!(padding(&tree, id), edges(1.0));
    }
    assert_eq!(tree.rare.len(), 1);
}

#[test]
fn unique_edges_per_box_read_back_right() {
    let mut tree = FragmentTree::new();
    let ids: Vec<FragmentId> = (0..200)
        .map(|index| padded(&mut tree, 20.0, 1.0 + index as f32))
        .collect();
    for (index, &id) in ids.iter().enumerate() {
        assert_eq!(padding(&tree, id), edges(1.0 + index as f32));
    }
    tree.set_padding(ids[0], edges(50.0));
    assert_eq!(padding(&tree, ids[0]), edges(50.0));
    for (index, &id) in ids.iter().enumerate().skip(1) {
        assert_eq!(padding(&tree, id), edges(1.0 + index as f32));
    }
    tree.set_border(ids[1], edges(2.0));
    let border = tree.get(ids[1]).expect("fragment").border(&tree);
    assert_eq!(border, edges(2.0));
}

#[test]
fn a_rollback_in_a_trial_restores_the_edge_records() {
    let mut tree = FragmentTree::new();
    let kept = padded(&mut tree, 20.0, 1.0);
    let before = tree
        .get(kept)
        .and_then(|fragment| fragment.rare(&tree))
        .copied();
    let mark = tree.mark();
    let trial = padded(&mut tree, 20.0, 7.0);
    assert_eq!(padding(&tree, trial), edges(7.0));
    tree.rollback(mark);
    assert_eq!(tree.rare.len(), 1);
    let after_rollback = tree
        .get(kept)
        .and_then(|fragment| fragment.rare(&tree))
        .copied();
    assert_eq!(after_rollback, before);
    assert_eq!(padding(&tree, kept), edges(1.0));
    let after = padded(&mut tree, 20.0, 7.0);
    assert_eq!(padding(&tree, after), edges(7.0));
    assert_eq!(tree.rare.len(), 2);
}

#[test]
fn a_rollback_keeps_the_edges_of_a_record_that_a_trial_changed() {
    let mut tree = FragmentTree::new();
    let kept = padded(&mut tree, 20.0, 1.0);
    let mark = tree.mark();
    tree.set_padding(kept, edges(7.0));
    tree.rollback(mark);
    assert_eq!(padding(&tree, kept), edges(7.0));
    for record in &tree.rare {
        let past_end = record.edges != super::NO_EDGES && record.edges as usize >= tree.edges.len();
        assert!(!past_end, "edge id {} past end", record.edges);
    }
    let other = padded(&mut tree, 20.0, 7.0);
    assert_eq!(padding(&tree, other), edges(7.0));
    assert_eq!(padding(&tree, kept), edges(7.0));
}

fn copies_share_the_records_that_their_originals_do() {
    let mut old = FragmentTree::new();
    let parent = padded(&mut old, 90.0, 0.0);
    for _ in 0..3 {
        let child = padded(&mut old, 20.0, 1.0);
        old.append_child(parent, child);
    }
    let mut new = FragmentTree::new();
    let (copy, _) = new.copy_subtree_from(&old, parent).expect("copy");
    assert_eq!(new.rare.len(), 1);
    let children: Vec<FragmentId> = new.children(copy).collect();
    new.set_padding(children[0], edges(2.0));
    let paddings: Vec<_> = children.iter().map(|&id| padding(&new, id)).collect();
    assert_eq!(paddings, [edges(2.0), edges(1.0), edges(1.0)]);
}

#[test]
fn records_stay_shared_and_right_when_a_compaction_moves_them() {
    let mut tree = FragmentTree::new();
    let dropped = padded(&mut tree, 20.0, 9.0);
    let sizes = [1.0, 1.0, 2.0, 2.0];
    let ids = sizes.map(|size| padded(&mut tree, 20.0, size));
    tree.replaced.insert(dropped, None);
    tree.compact(&mut RoundBackup::default());
    assert_eq!(tree.rare.len(), 2);
    let new = padded(&mut tree, 20.0, 2.0);
    tree.set_padding(new, edges(3.0));
    tree.set_padding(ids[0], edges(4.0));
    let paddings = ids.map(|id| padding(&tree, id));
    assert_eq!(paddings, [4.0, 1.0, 2.0, 2.0].map(edges));
}

#[test]
fn compaction_drops_edge_records_that_no_live_fragment_names() {
    let mut tree = FragmentTree::new();
    let ids: Vec<FragmentId> = (0..50)
        .map(|index| padded(&mut tree, 20.0, 1.0 + index as f32))
        .collect();
    assert_eq!(tree.edges.len(), 50);
    for &id in &ids[25..] {
        tree.replaced.insert(id, None);
    }
    tree.compact(&mut RoundBackup::default());
    assert!(tree.edges.len() <= 25);
    for (index, &id) in ids[..25].iter().enumerate() {
        assert_eq!(padding(&tree, id), edges(1.0 + index as f32));
    }
}

#[test]
fn collapsed_margins_survive_across_chunks() {
    let mut tree = FragmentTree::new();
    let ids: Vec<FragmentId> = (0..260).map(|_| padded(&mut tree, 20.0, 1.0)).collect();
    let picked = [ids[0], ids[255], ids[256], ids[259]];
    let check = |tree: &FragmentTree, id: FragmentId, strut: MarginStrut, end: MarginStrut| {
        assert_eq!(tree.collapsed_margin(id), strut);
        assert_eq!(tree.collapsed_margin_before_end(id), end);
    };
    for (at, &id) in picked.iter().enumerate() {
        let (strut, end) = (MarginStrut::of(at as f32 + 1.0), MarginStrut::of(-1.0));
        tree.set_collapsed_margin(id, strut, end);
        check(&tree, id, strut, end);
    }
    tree.set_collapsed_margin(picked[2], MarginStrut::of(5.0), MarginStrut::of(6.0));
    check(&tree, picked[2], MarginStrut::of(5.0), MarginStrut::of(6.0));
    tree.set_collapsed_margin(picked[2], MarginStrut::default(), MarginStrut::of(7.0));
    check(&tree, picked[2], Default::default(), Default::default());
    let mark = tree.mark();
    let added = padded(&mut tree, 20.0, 1.0);
    tree.set_collapsed_margin(added, MarginStrut::of(3.0), MarginStrut::of(4.0));
    tree.rollback(mark);
    check(&tree, added, Default::default(), Default::default());
}

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(body: &str) -> Self {
        let html = format!("<!doctype html><style>{STYLE}</style><body>{body}");
        let (text, engine) = (TextContext::new(), LayoutEngine::new());
        let doc = Document::from_html(&html);
        let mut page = Self { doc, text, engine };
        page.layout();
        page
    }

    fn layout(&mut self) {
        let Self { doc, text, engine } = self;
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(doc, text);
    }

    fn select(&self, selector: &str) -> Vec<NodeId> {
        let nodes = self.doc.query_selector_all(self.doc.root(), selector);
        nodes.expect("valid selector")
    }

    fn set_style(&mut self, node: NodeId, style: &str) {
        let name = LocalName::from("style");
        let changed = self
            .doc
            .set_attr(node, name, NamespaceId::None, None, style);
        assert!(changed);
        self.layout();
    }

    /// The box of every element with its edges. The padding and the border move the content, so a
    /// record that belongs to another box shows up here.
    fn boxes(&self) -> Vec<[PhysicalRect; 3]> {
        let tree = self.engine.fragments();
        let nodes = self.select("body *").into_iter();
        let ids = nodes.flat_map(|node| tree.fragments_for_node(node).to_vec());
        let fragments = ids.filter_map(|id| tree.get(id));
        fragments
            .map(|f| [f.margin_rect(tree), f.border_rect, f.content_rect(tree)])
            .collect()
    }
}

const STYLE: &str = ".row { padding: 8px 12px; border-bottom: 1px solid; }\
    table { border-spacing: 2px; } td { padding: 3px; }";

/// A list and a table with this many rows. Each row has the same style as the others, as on any
/// page with a lot of elements.
fn ordinary(rows: usize) -> [(&'static str, String); 2] {
    let row = "<div class=row><a href=/story>forty characters of text in a row of it</a></div>";
    let cells = "<tr><td>one</td><td>two</td><td>three</td><td>four</td></tr>";
    let table = format!("<table>{}</table>", cells.repeat(rows));
    [("feed", row.repeat(rows)), ("table", table)]
}

#[test]
fn ordinary_elements_have_next_to_no_cold_data_of_their_own() {
    for (name, body) in ordinary(400) {
        let mut page = Page::new(&body);
        let records = page.engine.fragments().rare.len();
        assert!(records <= 40, "{name}: {records} records");
        let changed = page.select(".row, td")[9];
        page.set_style(changed, "width: 300px");
        let records = page.engine.fragments().rare.len();
        assert!(records <= 40, "{name}: {records} records with copies");
    }
}

#[test]
fn a_layout_leaves_no_undo_log_behind() {
    let [(_, body), _] = ordinary(40);
    let mut page = Page::new(&body);
    let texts = page
        .engine
        .fragments()
        .node_fragments
        .iter(SlotKind::Inline)
        .count();
    assert!(texts >= 40, "{texts} links and texts");
    assert_eq!(page.engine.fragments().inline_log.bytes_held(), 0);
    let changed = page.select(".row")[9];
    page.set_style(changed, "width: 300px");
    assert_eq!(page.engine.fragments().inline_log.bytes_held(), 0);
}

#[test]
fn a_changed_element_leaves_the_edges_of_the_others_alone() {
    for (name, body) in ordinary(40) {
        let (mut page, mut fresh) = (Page::new(&body), Page::new(&body));
        for (index, own) in [(3, "padding: 20px"), (4, "border: 5px solid"), (3, "")] {
            let node = page.select(".row, td")[index];
            page.set_style(node, own);
            let node = fresh.select(".row, td")[index];
            fresh.set_style(node, own);
            // Without a cache nothing is copied, so this is the layout to compare with. It still
            // shares records, but none that a change came after.
            fresh.engine = LayoutEngine::new();
            fresh.layout();
            assert_eq!(page.boxes(), fresh.boxes(), "{name}: {own}");
        }
    }
}

const FIRST: SlotKind = SlotKind::First;
const INLINE: SlotKind = SlotKind::Inline;

fn node_at(index: u32, generation: u8) -> NodeId {
    NodeId::from_parts(index, generation).expect("node id")
}

fn fragment_at(index: u32) -> FragmentId {
    FragmentId::from_index(index).expect("fragment id")
}

#[test]
fn a_node_in_both_kinds_keeps_one_fragment_in_each() {
    let mut table = DenseNodeFragments::default();
    let at = node_at(70, 1);
    let (first, inline) = (fragment_at(3), fragment_at(4));
    assert_eq!(table.insert(FIRST, at, first), None);
    assert_eq!(table.insert(INLINE, at, inline), None);
    assert_eq!(table.get(FIRST, &at), Some(&first));
    assert_eq!(table.get(INLINE, &at), Some(&inline));
    assert_eq!(table.len(), 2);
    assert_eq!(table.remove(FIRST, &at), Some(first));
    assert_eq!(table.get(FIRST, &at), None);
    assert_eq!(table.get(INLINE, &at), Some(&inline));
    assert_eq!(table.insert(FIRST, at, first), None);
    assert_eq!(table.remove(INLINE, &at), Some(inline));
    assert_eq!(table.get(INLINE, &at), None);
    assert_eq!(table.get(FIRST, &at), Some(&first));
    assert_eq!(table.len(), 1);
}

#[test]
fn a_reused_slot_misses_the_generation_before_it() {
    let mut table = DenseNodeFragments::default();
    let (old, new) = (node_at(9, 1), node_at(9, 2));
    let (old_first, old_inline) = (fragment_at(1), fragment_at(2));
    let (new_first, new_inline) = (fragment_at(3), fragment_at(4));
    table.insert(FIRST, old, old_first);
    table.insert(INLINE, old, old_inline);
    assert_eq!(table.insert(FIRST, new, new_first), None);
    // The other kind keeps the old generation, as a table of its own would.
    assert_eq!(table.get(INLINE, &old), Some(&old_inline));
    assert_eq!(table.insert(INLINE, new, new_inline), None);
    assert_eq!(table.get(FIRST, &new), Some(&new_first));
    assert_eq!(table.get(INLINE, &new), Some(&new_inline));
    assert_eq!(table.get(FIRST, &old), None);
    assert_eq!(table.get(INLINE, &old), None);
    assert_eq!(table.remove(FIRST, &old), None);
    assert_eq!(table.insert(FIRST, new, old_first), Some(new_first));
}

#[test]
fn overflow_nodes_live_in_the_map() {
    let mut table = DenseNodeFragments::default();
    let (first, inline) = (fragment_at(5), fragment_at(6));
    table.insert(FIRST, NodeId::OVERFLOW, first);
    table.insert(INLINE, NodeId::OVERFLOW, inline);
    assert_eq!(table.get(FIRST, &NodeId::OVERFLOW), Some(&first));
    assert_eq!(table.get(INLINE, &NodeId::OVERFLOW), Some(&inline));
    let found: Vec<_> = table.iter(FIRST).collect();
    assert_eq!(found, [(NodeId::OVERFLOW, first)]);
    assert_eq!(table.remove(INLINE, &NodeId::OVERFLOW), Some(inline));
    assert_eq!(table.get(INLINE, &NodeId::OVERFLOW), None);
    assert_eq!(table.len(), 1);
    let far = node_at(5000, 3);
    table.insert(FIRST, far, first);
    assert_eq!(table.get(FIRST, &far), Some(&first));
    assert_eq!(table.len(), 2);
}

#[test]
fn each_kind_iterates_only_its_own_entries() {
    let mut table = DenseNodeFragments::default();
    let both = node_at(1, 1);
    let (first_only, inline_only) = (node_at(2, 1), node_at(3, 1));
    let (a, b, c, d) = (
        fragment_at(1),
        fragment_at(2),
        fragment_at(3),
        fragment_at(4),
    );
    table.insert(FIRST, both, a);
    table.insert(INLINE, both, b);
    table.insert(FIRST, first_only, c);
    table.insert(INLINE, inline_only, d);
    let first: Vec<_> = table.iter(FIRST).collect();
    let inline: Vec<_> = table.iter(INLINE).collect();
    assert_eq!(first, [(both, a), (first_only, c)]);
    assert_eq!(inline, [(inline_only, d), (both, b)]);
}

#[test]
fn retain_prunes_one_kind_and_keeps_the_other() {
    let mut table = DenseNodeFragments::default();
    let at = node_at(4, 2);
    let (first, inline) = (fragment_at(1), fragment_at(2));
    table.insert(FIRST, at, first);
    table.insert(INLINE, at, inline);
    table.retain(INLINE, |id| *id == inline);
    assert_eq!(table.get(FIRST, &at), Some(&first));
    assert_eq!(table.get(INLINE, &at), Some(&inline));
    table.retain(INLINE, |_| false);
    assert_eq!(table.get(INLINE, &at), None);
    assert_eq!(table.get(FIRST, &at), Some(&first));
    assert_eq!(table.len(), 1);
}

#[test]
fn the_table_agrees_with_a_map_for_each_kind() {
    let mut table = DenseNodeFragments::default();
    let mut model: [HashMap<u32, (u8, FragmentId)>; 2] = [HashMap::default(), HashMap::default()];
    let kinds = [FIRST, INLINE];
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        seed >> 33
    };
    for step in 0..6000u32 {
        let pick = next();
        let kind = (pick & 1) as usize;
        let index = ((pick >> 1) % 48) as u32;
        let generation = (((pick >> 9) % 3) + 1) as u8;
        let at = node_at(index, generation);
        let id = fragment_at(((pick >> 12) % 24) as u32);
        let current = model[kind]
            .get(&index)
            .filter(|(stored, _)| *stored == generation)
            .map(|(_, id)| *id);
        match (pick >> 24) % 4 {
            0 | 1 => {
                model[kind].insert(index, (generation, id));
                assert_eq!(table.insert(kinds[kind], at, id), current, "insert {step}");
            }
            2 => {
                if current.is_some() {
                    model[kind].remove(&index);
                }
                assert_eq!(table.remove(kinds[kind], &at), current, "remove {step}");
            }
            _ => assert_eq!(table.get(kinds[kind], &at), current.as_ref(), "get {step}"),
        }
        let total: usize = model[0].len() + model[1].len();
        assert_eq!(table.len(), total, "len {step}");
    }
}
