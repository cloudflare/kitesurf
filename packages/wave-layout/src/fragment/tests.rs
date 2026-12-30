use super::{
    DetailedGridInfo, Fragment, FragmentGlyph, FragmentInit, FragmentPayload, FragmentTree,
    LayoutCache, LineBox, LineItem, SlotKind, StickyConstraint,
};
use crate::geometry::{PhysicalEdges, PhysicalRect};
use crate::{BoxId, FragmentId};
use wave_dom::NodeId;
use wave_text::shape::ShapedGlyph;
use std::collections::{HashMap, HashSet};
use std::mem::size_of;

#[test]
fn storage_lengths_saturate_without_panicking() {
    assert_eq!(super::u32_len(5), 5);
    assert_eq!(super::u32_len(usize::MAX), u32::MAX);
}

fn box_id(index: u32) -> BoxId {
    BoxId::from_index(index).expect("box id")
}
fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}
fn edges(top: f32, right: f32, bottom: f32, left: f32) -> PhysicalEdges {
    PhysicalEdges {
        top,
        right,
        bottom,
        left,
    }
}
fn empty_fragment(box_index: u32, node_index: Option<u32>) -> FragmentInit {
    FragmentInit::new(
        box_id(box_index),
        node_index.and_then(NodeId::from_index),
        PhysicalRect::default(),
    )
}
#[test]
fn size_budgets_hold() {
    assert_eq!(size_of::<Option<BoxId>>(), 4);
    assert_eq!(size_of::<Option<FragmentId>>(), 4);
    assert_eq!(size_of::<Option<NodeId>>(), 4);
    assert_eq!(size_of::<Fragment>(), 60);
    assert_eq!(size_of::<LineBox>(), 40);
    assert_eq!(size_of::<FragmentGlyph>(), 20);
    assert_eq!(size_of::<FragmentPayload>(), 12);
}
fn fragment_id(index: u32) -> FragmentId {
    FragmentId::from_index(index).expect("fragment id")
}

#[test]
fn chunked_map_finds_overwrites_and_removes_out_of_order() {
    let mut map = super::ChunkedMap::default();
    let ids = [5u32, 2, 300, 255, 256, 257];
    let values = [10u32, 20, 30, 40, 50, 60];
    for (&index, &value) in ids.iter().zip(values.iter()) {
        map.insert(fragment_id(index), value);
    }
    for (&index, &value) in ids.iter().zip(values.iter()) {
        assert_eq!(map.get(fragment_id(index)), Some(&value));
    }
    map.insert(fragment_id(2), 99);
    assert_eq!(map.get(fragment_id(2)), Some(&99));
    assert_eq!(map.iter().count(), ids.len());
    // Removing the middle of a chunk moves the last entry of that chunk into its place.
    assert_eq!(map.remove(fragment_id(5)), Some(10));
    assert_eq!(map.get(fragment_id(5)), None);
    assert_eq!(map.get(fragment_id(255)), Some(&40));
    assert_eq!(map.get(fragment_id(2)), Some(&99));
    // Renaming an entry moves its value to another id.
    let value = map.remove(fragment_id(300)).expect("the value");
    map.insert(fragment_id(400), value);
    assert_eq!(map.get(fragment_id(300)), None);
    assert_eq!(map.get(fragment_id(400)), Some(&30));
    // A chunk that loses its last entry gives its memory back.
    assert!(map.chunks[1].is_some());
    for index in [400, 256, 257] {
        assert!(map.remove(fragment_id(index)).is_some());
    }
    assert!(map.chunks[1].is_none());
    assert_eq!(map.iter().count(), 2);
}

#[test]
fn chunked_map_retains_entries_and_frees_empty_chunks() {
    let mut map: super::ChunkedMap<u32> = super::ChunkedMap::default();
    for index in [1u32, 2, 255, 256, 300] {
        map.insert(fragment_id(index), index);
    }
    map.retain(|id, value| {
        *value += 1;
        id.index() != 2 && id.index() != 256 && id.index() != 300
    });
    let entries: Vec<_> = map.iter().map(|(id, &value)| (id.index(), value)).collect();
    assert_eq!(entries, vec![(1, 2), (255, 256)]);
    assert!(map.chunks[1].is_none());
}

#[test]
fn chunked_map_renames_entries_and_frees_the_old_chunks() {
    let mut map: super::ChunkedMap<u32> = super::ChunkedMap::default();
    for index in [1u32, 2, 256, 300, 512] {
        map.insert(fragment_id(index), index);
    }
    map.rename(|id| match id.index() {
        1 => Some(fragment_id(300)),
        2 => Some(fragment_id(1)),
        256 => None,
        300 => Some(fragment_id(300)),
        _ => Some(fragment_id(2)),
    });
    assert_eq!(map.len(), 3);
    assert_eq!(map.chunk_count(), 2);
    assert!(map.chunks[2].is_none());
    let entries: Vec<_> = map.iter().map(|(id, &value)| (id.index(), value)).collect();
    assert_eq!(entries, vec![(1, 2), (2, 512), (300, 300)]);
}

#[test]
fn chunked_map_counts_defaults_edits_and_retains_entries() {
    let mut map: super::ChunkedMap<u32> = super::ChunkedMap::default();
    assert_eq!(map.len(), 0);
    for index in [1u32, 300, 600] {
        map.insert(fragment_id(index), index);
    }
    assert_eq!(map.len(), 3);
    assert_eq!(map.chunk_count(), 3);
    let entry = map.get_or_default(fragment_id(301));
    assert_eq!(*entry, 0);
    *entry = 7;
    assert_eq!(map.len(), 4);
    assert_eq!(map.get(fragment_id(301)), Some(&7));
    for (_, value) in map.iter_mut() {
        *value += 1;
    }
    let entries: Vec<_> = map.iter().map(|(id, &value)| (id.index(), value)).collect();
    assert_eq!(entries, vec![(1, 2), (300, 301), (301, 8), (600, 601)]);
    map.retain(|_, value| *value < 100);
    assert_eq!(map.len(), 2);
    assert_eq!(map.chunk_count(), 2);
    assert_eq!(map.remove(fragment_id(1)), Some(2));
    assert_eq!(map.len(), 1);
    assert_eq!(map.chunk_count(), 1);
    assert!(map
        .iter_mut()
        .all(|(id, &mut value)| id.index() == 301 && value == 8));
}

#[test]
fn chunked_map_insert_moves_on_a_large_page() {
    let count = 2000;
    let items: String = (0..count)
        .map(|i| format!("<div id='r{i}'>row {i}</div>"))
        .collect();
    let html = format!("<!doctype html><html><body>{items}</body></html>");
    super::chunked_map::INSERT_MOVES.with(|moves| moves.set(0));
    super::chunked_map::INSERT_COUNT.with(|count| count.set(0));
    let (mut doc, mut text, mut engine) = crate::tests::incremental_layout(&html);
    let first = super::chunked_map::INSERT_MOVES.with(|moves| moves.replace(0));
    let first_inserts = super::chunked_map::INSERT_COUNT.with(|count| count.replace(0));
    let target = doc
        .query_selector(doc.root(), "#r0")
        .expect("selector")
        .expect("row");
    let style = markup5ever::LocalName::from("style");
    assert!(doc.set_attr(
        target,
        style,
        wave_dom::element::NamespaceId::None,
        None,
        "height:31px"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let second = super::chunked_map::INSERT_MOVES.with(|moves| moves.replace(0));
    let second_inserts = super::chunked_map::INSERT_COUNT.with(|count| count.replace(0));
    eprintln!(
        "chunked map inserts: first={first}/{first_inserts} second={second}/{second_inserts}"
    );
    // A full layout inserts boxes in ascending id order, so almost nothing moves.
    assert!(first <= 8, "full layout shifted {first} entries");
    // A relayout of a large page inserts out of order; keep the shift small per box.
    assert!(second <= count * 16, "relayout shifted {second} entries");
}

#[test]
fn parent_child_links_and_node_index() {
    let mut tree = FragmentTree::new();
    let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
    let node = NodeId::from_index(5).expect("node id");
    let first = tree.alloc_fragment(empty_fragment(1, Some(5)));
    let second = tree.alloc_fragment(empty_fragment(2, Some(5)));
    tree.append_child(root, first);
    tree.append_child(root, second);
    tree.set_root(root);
    assert_eq!(tree.root(), Some(root));
    assert_eq!(tree.len(), 3);
    let root_fragment = tree.get(root).expect("root fragment");
    assert_eq!(root_fragment.first_child, Some(first));
    assert_eq!(tree.get(first).and_then(|f| f.parent), Some(root));
    assert_eq!(tree.get(second).and_then(|f| f.parent), Some(root));
    assert_eq!(tree.get(first).and_then(|f| f.next_sibling), Some(second));
    assert_eq!(tree.get(second).and_then(|f| f.next_sibling), None);
    assert_eq!(tree.children(root).collect::<Vec<_>>(), vec![first, second]);
    assert_eq!(tree.fragments_for_node(node), &[first, second]);
    let root_node = NodeId::from_index(0).expect("node id");
    assert_eq!(tree.fragments_for_node(root_node), &[root]);
    let missing = NodeId::from_index(99).expect("node id");
    assert!(tree.fragments_for_node(missing).is_empty());
}
#[test]
fn dense_node_fragments_keep_generation_and_order() {
    let node = |index, generation| NodeId::from_parts(index, generation).expect("node id");
    let frag = |index| FragmentId::from_index(index).expect("fragment id");
    let mut table = super::DenseNodeFragments::default();
    let first = node(3, 1);
    assert_eq!(table.insert(SlotKind::First, first, frag(0)), None);
    assert_eq!(table.get(SlotKind::First, &first), Some(&frag(0)));
    let second = node(3, 2);
    assert_eq!(table.insert(SlotKind::First, second, frag(1)), None);
    assert_eq!(table.len(), 1);
    assert_eq!(table.get(SlotKind::First, &second), Some(&frag(1)));
    assert_eq!(table.get(SlotKind::First, &first), None);
    assert_eq!(table.remove(SlotKind::First, &first), None);
    assert_eq!(table.get(SlotKind::First, &second), Some(&frag(1)));
    let far_index = 5 * super::NODE_CHUNK_LEN as u32 + 7;
    let far = node(far_index, 3);
    assert_eq!(table.insert(SlotKind::First, far, frag(2)), None);
    assert!(table.chunks[1..5].iter().all(|chunk| chunk.is_none()));
    let tail = node(7 * super::NODE_CHUNK_LEN as u32 + 1, 1);
    assert_eq!(table.insert(SlotKind::First, tail, frag(3)), None);
    let order: Vec<_> = table.iter(SlotKind::First).collect();
    assert_eq!(
        order,
        vec![(second, frag(1)), (far, frag(2)), (tail, frag(3))]
    );
    table.retain(SlotKind::First, |id| *id == frag(2));
    assert_eq!(table.len(), 1);
    assert!(table.chunks[0].is_none());
    assert!(table.chunks[7].is_none());
    assert_eq!(table.get(SlotKind::First, &second), None);
    assert_eq!(table.get(SlotKind::First, &far), Some(&frag(2)));
    table.shrink_to_fit();
    assert_eq!(table.chunks.len(), 6);
}
#[test]
fn fragment_rects_apply_edges() {
    let mut tree = FragmentTree::new();
    let id = tree.alloc_fragment(
        FragmentInit::new(box_id(0), None, rect(10.0, 20.0, 100.0, 60.0))
            .border(edges(2.0, 4.0, 6.0, 8.0))
            .padding(edges(1.0, 3.0, 5.0, 7.0))
            .margin(edges(10.0, 20.0, 30.0, 40.0)),
    );
    let fragment = tree.get(id).expect("fragment");
    assert_eq!(fragment.padding_rect(&tree), rect(18.0, 22.0, 88.0, 52.0));
    assert_eq!(fragment.content_rect(&tree), rect(25.0, 23.0, 78.0, 46.0));
    assert_eq!(fragment.margin_rect(&tree), rect(-30.0, 10.0, 160.0, 100.0));
}
#[test]
fn line_boxes_glyphs_and_side_tables_store_ranges() {
    let mut tree = FragmentTree::new();
    let glyph = FragmentGlyph {
        glyph_id: 4,
        ..Default::default()
    };
    assert_eq!(tree.push_glyphs(&[glyph, glyph]), (0, 2));
    assert_eq!(tree.glyphs().get(0..2), Some(&[glyph, glyph][..]));
    let shaped = ShapedGlyph {
        glyph_id: 7,
        cluster: 2,
        x_advance: 3.0,
        y_advance: 4.0,
        x_offset: 0.5,
        y_offset: 0.25,
        flags: 1,
    };
    assert_eq!(tree.push_shaped_glyphs(&[shaped], true), (2, 1));
    assert_eq!(
        tree.glyphs()[2],
        FragmentGlyph {
            glyph_id: 7,
            cluster: 2,
            advance: 4.0,
            x_offset: 0.5,
            y_offset: 0.25,
        }
    );
    let lines = vec![
        LineBox::default(),
        LineBox {
            truncated_by_line_clamp: true,
            ..Default::default()
        },
    ];
    let (start, len) = tree.push_lines(lines.clone());
    assert_eq!((start, len), (0, 2));
    let mut fragment = Fragment::new(box_id(0), None, PhysicalRect::default());
    fragment.set_payload(FragmentPayload::LineRange { start, len });
    assert_eq!(tree.lines_for(&fragment), lines.as_slice());
    fragment.set_payload(FragmentPayload::None);
    assert!(tree.lines_for(&fragment).is_empty());
    let sticky_idx = tree.push_sticky(StickyConstraint::default());
    assert!(tree.sticky(sticky_idx).is_some());
    let grid_idx = tree.push_grid_info(DetailedGridInfo::default());
    assert!(tree.grid_info(grid_idx).is_some());
}
#[test]
fn fragment_rare_and_flags_fit_budgets() {
    assert!(size_of::<super::FragmentRare>() <= 40);
    let init = FragmentInit::new(box_id(0), None, rect(0.0, 0.0, 10.0, 10.0))
        .fixed_position(true)
        .inline_level(true);
    let mut tree = FragmentTree::new();
    let id = tree.alloc_fragment(init);
    let fragment = tree.get(id).expect("fragment");
    assert!(fragment.is_fixed_position());
    assert!(fragment.is_inline_level());
    assert_eq!(super::SubtreeFlags::CONTAINS_STICKY, 1 << 9);
}
#[test]
fn transforms_live_in_sparse_map_and_copy() {
    let mut tree = FragmentTree::new();
    let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
    let child = tree.alloc_fragment(empty_fragment(1, Some(1)));
    tree.append_child(root, child);
    let matrix = [1.0, 0.0, 0.0, 1.0, 12.0, 34.0];
    assert!(!tree.has_transforms());
    tree.set_transform(child, Some(matrix), [0.25, 0.75]);
    assert!(tree.has_transforms());
    assert_eq!(tree.transform(child), Some(matrix));
    assert_eq!(tree.transform_origin_pct(child), [0.25, 0.75]);
    assert_eq!(tree.transform(root), None);
    assert_eq!(tree.transform_origin_pct(root), [0.5, 0.5]);
    let mut copy = FragmentTree::new();
    let (new_root, mapping) = copy.copy_subtree_from(&tree, root).expect("copy");
    let new_child = mapping
        .iter()
        .find(|(old, _)| *old == child)
        .map(|(_, new)| *new)
        .expect("child mapping");
    assert_eq!(copy.transform(new_root), None);
    assert_eq!(copy.transform(new_child), Some(matrix));
    assert_eq!(copy.transform_origin_pct(new_child), [0.25, 0.75]);
    assert!(copy.has_transforms());
    copy.set_transform(new_child, None, [0.5, 0.5]);
    assert!(!copy.has_transforms());
}
#[test]
fn copied_lines_point_at_the_copied_atomic_boxes() {
    let atom = |fragment_id| LineItem::AtomicBox {
        fragment_id,
        x: 0.0,
        y: 0.0,
    };
    let mut tree = FragmentTree::new();
    let root = tree.alloc_fragment(empty_fragment(0, None));
    let first = tree.alloc_fragment(empty_fragment(1, None));
    let second = tree.alloc_fragment(empty_fragment(2, None));
    tree.set_children(root, &[first, second]);
    let (item_start, item_len) = tree.push_line_items(&[atom(second), atom(first)]);
    let (start, len) = tree.push_lines([LineBox {
        item_start,
        item_len,
        ..Default::default()
    }]);
    let fragment = tree.get_mut(root).expect("root");
    fragment.set_payload(FragmentPayload::LineRange { start, len });
    let mut copy = FragmentTree::new();
    copy.alloc_fragment(empty_fragment(9, None));
    let (new_root, _) = copy.copy_subtree_from(&tree, root).expect("copy");
    let children: Vec<FragmentId> = copy.children(new_root).collect();
    let lines = copy.lines_for(copy.get(new_root).expect("copied root"));
    let items = copy.line_items(&lines[0]);
    assert_eq!(items, &[atom(children[1]), atom(children[0])]);
}
#[test]
fn replace_fragment_content_detaches_old_children() {
    let mut tree = FragmentTree::new();
    let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
    let old_node = NodeId::from_index(10).expect("node");
    let child_node = NodeId::from_index(5).expect("node");
    let old = tree.alloc_fragment(FragmentInit::new(
        box_id(1),
        Some(old_node),
        rect(0.0, 0.0, 50.0, 20.0),
    ));
    let old_child = tree.alloc_fragment(FragmentInit::new(
        box_id(2),
        Some(child_node),
        rect(0.0, 0.0, 50.0, 20.0),
    ));
    tree.append_child(old, old_child);
    tree.append_child(root, old);
    tree.register_inline_node(child_node, old_child);
    let new = tree.alloc_fragment(FragmentInit::new(
        box_id(1),
        Some(old_node),
        rect(0.0, 0.0, 50.0, 20.0),
    ));
    let new_child = tree.alloc_fragment(FragmentInit::new(
        box_id(2),
        Some(child_node),
        rect(0.0, 0.0, 50.0, 20.0),
    ));
    tree.append_child(new, new_child);
    tree.register_inline_node(child_node, new);
    tree.replace_fragment_content(old, new);
    assert!(tree.is_detached(old_child));
    assert!(!tree.is_detached(old) && !tree.is_detached(new_child));
    assert_eq!(tree.fragments_for_node(child_node), &[new_child]);
    assert_eq!(tree.inline_fragment_for_node(child_node), Some(old));
    assert_eq!(tree.fragments_for_node(old_node), &[old]);
    assert_eq!(
        tree.get(old_child).map(|f| f.node_id),
        Some(Some(child_node))
    );
}

#[test]
fn replaced_content_leaves_the_box_as_its_container_made_it() {
    let mut tree = FragmentTree::new();
    let old = tree.alloc_fragment(empty_fragment(1, Some(1)));
    let new = tree.alloc_fragment(empty_fragment(1, Some(1)));
    let child = tree.alloc_fragment(empty_fragment(2, Some(2)));
    tree.append_child(new, child);
    let padding = PhysicalEdges {
        left: 7.0,
        ..Default::default()
    };
    let place = rect(3.0, 4.0, 90.0, 150.0);
    tree.get_mut(old).expect("old").border_rect = place;
    tree.set_padding(old, padding);
    tree.set_visibility_hidden(old, true);
    tree.replace_fragment_content(old, new);
    let fragment = tree.get(old).expect("old");
    assert_eq!(fragment.border_rect, place);
    assert_eq!(fragment.padding(&tree), padding);
    assert!(fragment.visibility_hidden());
    assert_eq!(tree.children(old).collect::<Vec<_>>(), [child]);
    assert_eq!(tree.get(child).and_then(|child| child.parent), Some(old));
}

#[test]
fn replace_fragment_content_removes_detached_inline_mappings() {
    let mut tree = FragmentTree::new();
    let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
    let old = tree.alloc_fragment(empty_fragment(1, Some(1)));
    tree.append_child(root, old);
    let mut detached_nodes = Vec::new();
    for index in 0..12u32 {
        let node = NodeId::from_index(100 + index).expect("node");
        let frag = tree.alloc_fragment(FragmentInit::new(
            box_id(10 + index),
            Some(node),
            rect(0.0, 0.0, 10.0, 10.0),
        ));
        tree.append_child(old, frag);
        tree.register_inline_node(node, frag);
        detached_nodes.push((node, frag));
    }
    let keep_node = NodeId::from_index(200).expect("node");
    let new = tree.alloc_fragment(empty_fragment(1, Some(1)));
    let keep_frag = tree.alloc_fragment(FragmentInit::new(
        box_id(2),
        Some(keep_node),
        rect(0.0, 0.0, 10.0, 10.0),
    ));
    tree.append_child(new, keep_frag);
    tree.register_inline_node(keep_node, new);
    tree.replace_fragment_content(old, new);
    for (node, frag) in detached_nodes {
        assert_eq!(tree.inline_fragment_for_node(node), None);
        assert!(tree.fragments_for_node(node).is_empty(), "frag {frag:?}");
    }
    assert_eq!(tree.inline_fragment_for_node(keep_node), Some(old));
    assert_eq!(tree.fragments_for_node(keep_node), &[keep_frag]);
}

#[test]
fn every_inline_lookup_follows_replaced_content() {
    let mut tree = FragmentTree::new();
    let [link, text, letter] = [5, 6, 7].map(|index| NodeId::from_index(index).expect("node"));
    let [(old, old_child), (new, new_child)] = [(); 2].map(|()| {
        let block = tree.alloc_fragment(empty_fragment(1, None));
        let child = tree.alloc_fragment(empty_fragment(2, None));
        tree.append_child(block, child);
        tree.register_split_part(link, block);
        tree.register_inline_node(text, block);
        tree.register_inline_node_extra(text, child);
        tree.register_letter_node(letter, child);
        (block, child)
    });
    tree.replace_fragment_content(old, new);
    assert!(tree.is_detached(old_child));
    assert_eq!(tree.split_parts(link).as_slice(), [old]);
    let lookup = |node| tree.inline_fragments_for_node(node).collect::<Vec<_>>();
    assert_eq!(lookup(text), [old, new_child]);
    assert_eq!(lookup(letter), [new_child]);
}

#[test]
fn a_node_forgets_its_fragments_in_any_order() {
    let node = NodeId::from_index(7).expect("node");
    for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2]] {
        let mut tree = FragmentTree::new();
        let ids = [0, 1, 2].map(|index| tree.alloc_fragment(empty_fragment(index, Some(7))));
        let mut left = ids.to_vec();
        for index in order {
            tree.unregister_node(Some(node), ids[index]);
            left.retain(|&id| id != ids[index]);
            assert_eq!(tree.fragments_for_node(node), left, "{order:?}");
        }
    }
}

#[test]
fn rollback_removes_only_new_inline_mappings() {
    let mut tree = FragmentTree::new();
    let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
    let kept_node = NodeId::from_index(7).expect("node");
    tree.register_inline_node(kept_node, root);
    let mark = tree.mark();
    let probe = tree.alloc_fragment(empty_fragment(1, Some(1)));
    tree.rollback(mark);
    assert_eq!(tree.inline_fragment_for_node(kept_node), Some(root));
    assert!(tree.get(probe).is_none());
    let mark = tree.mark();
    let probe = tree.alloc_fragment(empty_fragment(2, Some(2)));
    let probe_node = NodeId::from_index(8).expect("node");
    tree.register_inline_node(probe_node, probe);
    tree.rollback(mark);
    assert_eq!(tree.inline_fragment_for_node(probe_node), None);
    assert_eq!(tree.inline_fragment_for_node(kept_node), Some(root));
}

#[test]
fn rollback_removes_only_new_letter_mappings() {
    let mut tree = FragmentTree::new();
    let node = |index| NodeId::from_index(index).expect("node");
    let kept = tree.alloc_fragment(empty_fragment(0, None));
    tree.register_letter_node(node(7), kept);
    let mark = tree.mark();
    let probe = tree.alloc_fragment(empty_fragment(1, None));
    tree.register_letter_node(node(8), probe);
    tree.register_inline_node(node(7), probe);
    tree.rollback(mark);
    assert_eq!(tree.inline_fragments_for_node(node(8)).count(), 0);
    let left: Vec<FragmentId> = tree.inline_fragments_for_node(node(7)).collect();
    assert_eq!(left, [kept]);
}

#[test]
fn a_new_fragment_inherits_nothing_from_the_freed_one_with_its_id() {
    let mut tree = FragmentTree::new();
    tree.alloc_fragment(empty_fragment(0, None));
    let mark = tree.mark();
    let probe = tree.alloc_fragment(empty_fragment(1, None));
    tree.drop_subtree(probe);
    assert!(tree.is_detached(probe));
    tree.rollback(mark);
    let next = tree.alloc_fragment(empty_fragment(2, None));
    assert_eq!(next, probe, "the slot is used again");
    assert!(!tree.is_detached(next));
    tree.compact(&mut crate::round_grid::RoundBackup::default());
    assert!(tree.get(next).is_some());
}

#[test]
fn rollback_restores_split_parts_and_slices_in_order() {
    let mut tree = FragmentTree::new();
    let [link, text] = [7, 8].map(|index| NodeId::from_index(index).expect("node"));
    let kept: Vec<FragmentId> = (0..3)
        .map(|index| tree.alloc_fragment(empty_fragment(index, None)))
        .collect();
    for &part in &kept {
        tree.register_split_part(link, part);
        tree.register_inline_node_extra(text, part);
    }
    let mark = tree.mark();
    for index in [1, 3, 1] {
        let probe = tree.alloc_fragment(empty_fragment(index, None));
        tree.register_split_part(link, probe);
        tree.register_inline_node_extra(text, probe);
    }
    assert_eq!(tree.split_parts(link).len(), 4);
    tree.rollback(mark);
    assert_eq!(tree.split_parts(link).as_slice(), kept);
    let slices: Vec<FragmentId> = tree.inline_fragments_for_node(text).collect();
    assert_eq!(slices, kept);
}

#[test]
fn rollback_restores_the_mapping_a_probe_replaced() {
    let mut tree = FragmentTree::new();
    let kept = tree.alloc_fragment(empty_fragment(0, Some(0)));
    let node = NodeId::from_index(7).expect("node");
    tree.register_inline_node(node, kept);
    let mark = tree.mark();
    for index in 1..3 {
        let probe = tree.alloc_fragment(empty_fragment(index, Some(index)));
        tree.register_inline_node(node, probe);
    }
    tree.rollback(mark);
    assert_eq!(tree.inline_fragment_for_node(node), Some(kept));
}

#[test]
fn node_lookups_match_for_one_two_and_nine_fragments() {
    let node = NodeId::from_index(9).expect("node id");
    for count in [1usize, 2, 9] {
        let mut tree = FragmentTree::new();
        let ids: Vec<FragmentId> = (0..count)
            .map(|index| tree.alloc_fragment(empty_fragment(index as u32, Some(9))))
            .collect();
        assert_eq!(tree.fragments_for_node(node), ids.as_slice());
        tree.register_inline_node(node, ids[0]);
        assert_eq!(tree.inline_fragment_for_node(node), Some(ids[0]));
        tree.register_inline_node(node, ids[count - 1]);
        assert_eq!(tree.inline_fragment_for_node(node), Some(ids[count - 1]));
        for &id in &ids {
            tree.unregister_node(Some(node), id);
            assert!(!tree.fragments_for_node(node).contains(&id));
        }
        assert!(tree.fragments_for_node(node).is_empty());
    }
}

#[test]
fn dense_table_keeps_both_kinds_and_new_generations() {
    let node = |index, generation| NodeId::from_parts(index, generation).expect("node id");
    let frag = |index| FragmentId::from_index(index).expect("fragment id");
    let mut table = super::DenseNodeFragments::default();
    let old = node(4, 1);
    let new = node(4, 2);
    assert_eq!(table.insert(SlotKind::First, old, frag(1)), None);
    assert_eq!(table.insert(SlotKind::Inline, old, frag(2)), None);
    assert_eq!(table.get(SlotKind::Inline, &old), Some(&frag(2)));
    assert_eq!(table.remove(SlotKind::Inline, &old), Some(frag(2)));
    assert_eq!(table.get(SlotKind::First, &old), Some(&frag(1)));
    assert_eq!(table.remove(SlotKind::First, &old), Some(frag(1)));
    assert_eq!(table.len(), 0);
    assert_eq!(table.insert(SlotKind::First, old, frag(3)), None);
    assert_eq!(table.insert(SlotKind::First, new, frag(4)), None);
    assert_eq!(table.get(SlotKind::First, &old), None);
    assert_eq!(table.get(SlotKind::First, &new), Some(&frag(4)));
    assert_eq!(table.len(), 1);
    let both = node(5, 1);
    assert_eq!(table.insert(SlotKind::First, both, frag(5)), None);
    assert_eq!(table.insert(SlotKind::Inline, both, frag(6)), None);
    assert_eq!(table.remove(SlotKind::First, &both), Some(frag(5)));
    assert_eq!(table.get(SlotKind::Inline, &both), Some(&frag(6)));
    table.retain(SlotKind::Inline, |_| false);
    assert_eq!(table.get(SlotKind::Inline, &both), None);
    assert_eq!(table.len(), 1);
}

#[test]
fn single_kind_fragments_never_touch_the_overflow_map() {
    let node = |index, generation| NodeId::from_parts(index, generation).expect("node id");
    let frag = |index| FragmentId::from_index(index).expect("fragment id");
    super::OVERFLOW_TAKES.with(|count| count.set(0));
    let mut table = super::DenseNodeFragments::default();
    for index in 0..9u32 {
        for kind in [SlotKind::First, SlotKind::Inline] {
            let id = node(index + u32::from(kind == SlotKind::Inline) * 9, 1);
            assert_eq!(table.insert(kind, id, frag(index)), None);
            assert_eq!(table.remove(kind, &id), Some(frag(index)));
        }
    }
    assert_eq!(super::OVERFLOW_TAKES.with(|count| count.get()), 0);
    assert_eq!(table.insert(SlotKind::First, node(20, 1), frag(30)), None);
    assert_eq!(table.insert(SlotKind::Inline, node(20, 1), frag(31)), None);
    assert_eq!(table.insert(SlotKind::First, node(21, 1), frag(33)), None);
    assert_eq!(table.insert(SlotKind::Inline, node(22, 1), frag(34)), None);
    assert_eq!(table.remove(SlotKind::First, &node(21, 1)), Some(frag(33)));
    assert_eq!(table.remove(SlotKind::Inline, &node(22, 1)), Some(frag(34)));
    assert_eq!(super::OVERFLOW_TAKES.with(|count| count.get()), 0);
    assert_eq!(table.insert(SlotKind::First, node(20, 2), frag(32)), None);
    assert_eq!(super::OVERFLOW_TAKES.with(|count| count.get()), 1);
    assert_eq!(table.get(SlotKind::First, &node(20, 2)), Some(&frag(32)));
    assert_eq!(table.remove(SlotKind::Inline, &node(20, 1)), Some(frag(31)));
    assert_eq!(table.len(), 1);
}

#[test]
fn dense_table_matches_map_under_random_operations() {
    let node = |index, generation| NodeId::from_parts(index, generation).expect("node");
    let indices = [0u32, 1, 63, 1024, 1025, 2048, 2050, 3071];
    let mut table = super::DenseNodeFragments::default();
    let mut model: HashMap<(SlotKind, u32), (u8, FragmentId)> = HashMap::new();
    for step in 0..400u32 {
        let mix = |salt: u32| step.wrapping_mul(2_654_435_761) ^ salt.wrapping_mul(40_503);
        let index = indices[mix(1) as usize % indices.len()];
        let generation = 1 + mix(2) as u8 % 2;
        let kind = [SlotKind::First, SlotKind::Inline][mix(3) as usize % 2];
        let id = fragment_id(mix(4) % 500);
        match mix(5) % 10 {
            0..=4 => {
                let old = model.insert((kind, index), (generation, id));
                let expected = old.filter(|(g, _)| *g == generation).map(|(_, id)| id);
                assert_eq!(table.insert(kind, node(index, generation), id), expected);
            }
            5..=7 => {
                let hit = model.get(&(kind, index)).map(|e| e.0) == Some(generation);
                let expected = hit.then(|| model.remove(&(kind, index)).expect("entry").1);
                assert_eq!(table.remove(kind, &node(index, generation)), expected);
            }
            _ => {
                let keep = [SlotKind::First, SlotKind::Inline][mix(6) as usize % 2];
                table.retain(keep, |found| *found != id);
                model.retain(|(k, _), (_, found)| *k != keep || *found != id);
            }
        }
        assert_eq!(table.len(), model.len(), "len at step {step}");
        for (&(kind, index), &(generation, id)) in &model {
            assert_eq!(table.get(kind, &node(index, generation)), Some(&id));
        }
        for kind in [SlotKind::First, SlotKind::Inline] {
            let got: HashSet<_> = table.iter(kind).collect();
            let want: HashSet<_> = model
                .iter()
                .filter(|((k, _), _)| *k == kind)
                .filter_map(|(&(_, i), &(g, id))| NodeId::from_parts(i, g).map(|n| (n, id)))
                .collect();
            assert_eq!(got, want, "iter at step {step}");
        }
    }
}

#[test]
fn dense_retain_drops_empty_chunks_and_keeps_mixed_ones() {
    let node = |index| NodeId::from_index(index).expect("node");
    let mut table = super::DenseNodeFragments::default();
    let chunk = super::NODE_CHUNK_LEN as u32;
    let (inline_only, mixed) = (node(chunk + 1), node(2 * chunk + 3));
    table.insert(SlotKind::Inline, inline_only, fragment_id(1));
    table.insert(SlotKind::First, mixed, fragment_id(2));
    table.insert(SlotKind::Inline, mixed, fragment_id(3));
    table.retain(SlotKind::Inline, |_| false);
    assert!(table.chunks[1].is_none() && table.chunks[2].is_some());
    assert_eq!((table.len(), table.iter(SlotKind::Inline).count()), (1, 0));
    assert_eq!(table.get(SlotKind::First, &mixed), Some(&fragment_id(2)));
    table.insert(SlotKind::First, node(2 * chunk), fragment_id(4));
    table.remove(SlotKind::First, &mixed);
    assert!(table.chunks[2].is_some(), "another node is left");
    table.remove(SlotKind::First, &node(2 * chunk));
    assert!(table.chunks[2].is_none() && table.len() == 0);
}

#[test]
fn registering_the_same_text_twice_keeps_the_log_and_follows_a_move() {
    let mut tree = FragmentTree::new();
    let node = NodeId::from_index(7).expect("node");
    let first = tree.alloc_fragment(empty_fragment(1, None));
    let second = tree.alloc_fragment(empty_fragment(2, None));
    let mark = tree.mark();
    tree.register_inline_node(node, first);
    assert_eq!(tree.inline_log.len(), 1);
    tree.register_inline_node(node, first);
    assert_eq!(
        tree.inline_log.len(),
        1,
        "the same text is not logged twice"
    );
    assert_eq!(tree.inline_fragment_for_node(node), Some(first));
    tree.register_inline_node(node, second);
    assert_eq!(tree.inline_log.len(), 2);
    assert_eq!(tree.inline_fragment_for_node(node), Some(second));
    tree.rollback(mark);
    assert_eq!(tree.inline_fragment_for_node(node), None);
}

#[test]
fn rare_records_share_for_one_two_and_nine_fragments() {
    let padding = edges(1.0, 2.0, 3.0, 4.0);
    for count in [1usize, 2, 9] {
        let mut tree = FragmentTree::new();
        let ids: Vec<FragmentId> = (0..count)
            .map(|index| tree.alloc_fragment(empty_fragment(index as u32, None).padding(padding)))
            .collect();
        assert_eq!(tree.rare.len(), 1, "{count} fragments share one record");
        for &id in &ids {
            assert_eq!(tree.get(id).expect("fragment").padding(&tree), padding);
        }
    }
    let positive_edges = super::RareEdges {
        padding: edges(0.0, -0.0, 1.0, 2.0),
        ..Default::default()
    };
    let negative_edges = super::RareEdges {
        padding: edges(-0.0, 0.0, 1.0, 2.0),
        ..Default::default()
    };
    let mut edge_tree = FragmentTree::new();
    let positive = super::FragmentRare {
        edges: edge_tree.intern_edges(positive_edges),
        ..Default::default()
    };
    let negative = super::FragmentRare {
        edges: edge_tree.intern_edges(negative_edges),
        ..Default::default()
    };
    assert_eq!(super::rare_hash(&positive), super::rare_hash(&negative));
    let changed = super::FragmentRare {
        edges: edge_tree.intern_edges(super::RareEdges {
            padding: edges(0.0, 0.0, 1.0, 2.5),
            ..Default::default()
        }),
        ..positive
    };
    assert_ne!(super::rare_hash(&positive), super::rare_hash(&changed));
    let mut tree = FragmentTree::new();
    let first = tree.alloc_fragment(empty_fragment(0, None).padding(padding));
    let second = tree.alloc_fragment(empty_fragment(1, None).padding(padding));
    assert_eq!(tree.rare.len(), 1);
    tree.set_padding(first, edges(5.0, 5.0, 5.0, 5.0));
    assert_eq!(tree.rare.len(), 2);
    assert_eq!(
        tree.get(first).expect("first").padding(&tree),
        edges(5.0, 5.0, 5.0, 5.0)
    );
    assert_eq!(tree.get(second).expect("second").padding(&tree), padding);
}

#[test]
fn a_text_in_a_freed_block_lays_out_again_with_its_record() {
    let mut tree = FragmentTree::new();
    let space = crate::context::ConstraintSpace::default();
    let block = tree.alloc_fragment(empty_fragment(0, Some(0)));
    let text_node = NodeId::from_index(1).expect("node");
    let text = tree.alloc_fragment(
        FragmentInit::new(box_id(1), Some(text_node), rect(0.0, 0.0, 100.0, 20.0))
            .payload(FragmentPayload::EvictedInline { line_count: 1 }),
    );
    tree.append_child(block, text);
    tree.keep_evicted_layout(text, &space, 12.0);
    tree.register_split_part(text_node, text);
    let ends = tree.evicted_layout(text).map(|layout| layout.lines_end);
    assert_eq!(ends, Some(12.0));
    let mut cache = LayoutCache::new();
    let mut freed = vec![text];
    tree.free_block_children(None, block, &mut freed, &space, &mut cache);
    assert!(tree.is_freed_block(block));
    assert!(tree.get(text).is_none());
    assert!(tree.evicted_layout(text).is_none());
    assert!(tree.split_parts(text_node).is_empty());
    assert_eq!(
        tree.freed_block(block).map(|record| record.child_count),
        Some(1)
    );
    let again = tree.alloc_fragment(
        FragmentInit::new(box_id(1), Some(text_node), rect(0.0, 0.0, 100.0, 20.0))
            .payload(FragmentPayload::EvictedInline { line_count: 1 }),
    );
    tree.keep_evicted_layout(again, &space, 12.0);
    let ends = tree.evicted_layout(again).map(|layout| layout.lines_end);
    assert_eq!(ends, Some(12.0));
    assert_eq!(tree.fragments_for_node(text_node), &[again]);
}

fn glyph_item(glyph_start: u32, glyph_len: u32, x: f32) -> LineItem {
    LineItem::TextRun {
        node_id: None,
        generated_by: None,
        font_id: 0,
        font_size_px: 10.0,
        glyph_start,
        glyph_len,
        source_start: 0,
        source_end: 0,
        x,
        y: 0.0,
        width: 10.0,
        is_rtl: false,
        is_vertical: false,
    }
}

#[test]
fn span_arena_keeps_spans_whole_at_chunk_borders() {
    let mut arena: super::SpanArena<u32> = Default::default();
    let first = arena.push_span(&[0]);
    assert_eq!(arena.chunk_bytes(), vec![16 * size_of::<u32>()]);
    let rest: Vec<u32> = (1..16_000).collect();
    let second = arena.push_span(&rest);
    assert_eq!(arena.get(first, 1), &[0]);
    assert_eq!(arena.get(second, rest.len()), rest.as_slice());
    let crossing: Vec<u32> = (0..400).collect();
    let third = arena.push_span(&crossing);
    assert_eq!(arena.get(third, crossing.len()), crossing.as_slice());
    assert_eq!(arena.get(second, rest.len()), rest.as_slice());
    assert!(arena.chunk_bytes().iter().all(|&bytes| bytes <= 64 * 1024));
    assert_eq!(arena.get(third, 10_000), &[] as &[u32]);
}

#[test]
fn span_arena_gives_a_long_span_its_own_chunk() {
    let mut arena: super::SpanArena<u32> = Default::default();
    let long: Vec<u32> = (0..40_000).collect();
    let start = arena.push_span(&long);
    assert_eq!(arena.get(start, long.len()), long.as_slice());
    let small = arena.push_span(&[7, 8]);
    assert_eq!(arena.get(small, 2), &[7, 8]);
    assert_eq!(arena.len(), long.len() + 2);
    assert_eq!(arena.chunk_bytes()[0], long.len() * size_of::<u32>());
}

#[test]
fn span_arena_joins_a_run_that_a_chunk_border_splits() {
    let mut arena: super::SpanArena<u32> = Default::default();
    let numbers: Vec<u32> = (0..100_000).collect();
    let mut run = (arena.push_span(&numbers[..5]), 5);
    let mut copies = 0;
    for part in numbers[5..].chunks(5) {
        let next = (arena.push_span(part), 5);
        let start = arena.join(run, next).expect("the parts are neighbors");
        copies += usize::from(start != run.0);
        run = (start, run.1 + 5);
    }
    assert_eq!(arena.get(run.0, numbers.len()), numbers.as_slice());
    assert!(copies <= 4, "copied {copies} times");
    let other = (arena.push_span(&[1]), 1);
    let last = (arena.push_span(&[2]), 1);
    assert_eq!(arena.join(run, last), None, "{other:?} is between them");
}

#[test]
fn span_arena_truncates_across_chunks_and_pushes_after() {
    let mut arena: super::SpanArena<u32> = Default::default();
    let first: Vec<u32> = (0..16_000).collect();
    let a = arena.push_span(&first);
    let mark = arena.len();
    let b = arena.push_span(&(0..400).collect::<Vec<_>>());
    let c = arena.push_span(&(0..40_000).collect::<Vec<_>>());
    arena.truncate(mark);
    assert_eq!(arena.len(), mark);
    assert_eq!(arena.get(a, first.len()), first.as_slice());
    assert!(arena.get(b, 400).is_empty());
    assert!(arena.get(c, 40_000).is_empty());
    let after = arena.push_span(&[1, 2, 3]);
    assert_eq!(arena.get(after, 3), &[1, 2, 3]);
    assert_eq!(arena.get(a, first.len()), first.as_slice());
    arena.truncate(100);
    assert_eq!(arena.len(), 100);
    let tail = arena.push_span(&[9]);
    assert_eq!(arena.get(tail, 1), &[9]);
    assert_eq!(arena.get(a, 100), &first[..100]);
}

#[test]
fn compact_keeps_every_line_item_and_glyph_span() {
    let mut tree = FragmentTree::new();
    let mut expected = Vec::new();
    for fragment_index in 0..6u32 {
        let id = tree.alloc_fragment(empty_fragment(fragment_index, None));
        let mut lines = Vec::new();
        let mut model = Vec::new();
        for line_index in 0..40u32 {
            let glyphs: Vec<FragmentGlyph> = (0..25)
                .map(|glyph| FragmentGlyph {
                    glyph_id: line_index * 25 + glyph,
                    ..Default::default()
                })
                .collect();
            let (glyph_start, glyph_len) = tree.push_glyphs(&glyphs);
            let item = glyph_item(glyph_start, glyph_len, line_index as f32);
            let (item_start, item_len) = tree.push_line_items(std::slice::from_ref(&item));
            lines.push(LineBox {
                item_start,
                item_len,
                baseline: line_index as f32,
                ..Default::default()
            });
            model.push((line_index as f32, glyphs));
        }
        let (start, len) = tree.push_lines(lines);
        tree.get_mut(id)
            .expect("fragment")
            .set_payload(FragmentPayload::LineRange { start, len });
        expected.push((id, model));
    }
    tree.push_lines([LineBox::default()]);
    tree.line_epoch = tree.line_epoch.wrapping_add(1);
    tree.compact(&mut crate::round_grid::RoundBackup::default());
    for (id, model) in expected {
        let lines = tree.lines_for(tree.get(id).expect("fragment after compact"));
        assert_eq!(lines.len(), model.len());
        for (line, (baseline, expected_glyphs)) in lines.iter().zip(&model) {
            assert_eq!(line.baseline, *baseline);
            let items = tree.line_items(line);
            assert_eq!(items.len(), 1);
            let LineItem::TextRun {
                glyph_start,
                glyph_len,
                ..
            } = items[0]
            else {
                panic!("expected a text run");
            };
            let range = glyph_start as usize..(glyph_start + glyph_len) as usize;
            assert_eq!(tree.glyphs().get(range), Some(expected_glyphs.as_slice()));
        }
    }
}

#[test]
fn twenty_thousand_glyphs_keep_lines_and_items() {
    let mut tree = FragmentTree::new();
    let root = tree.alloc_fragment(empty_fragment(0, None));
    let mut lines = Vec::new();
    let mut model_items = Vec::new();
    let mut model_glyphs = Vec::new();
    for line_index in 0..200u32 {
        let glyphs: Vec<FragmentGlyph> = (0..100)
            .map(|glyph| FragmentGlyph {
                glyph_id: line_index * 100 + glyph,
                ..Default::default()
            })
            .collect();
        model_glyphs.extend_from_slice(&glyphs);
        let (glyph_start, glyph_len) = tree.push_glyphs(&glyphs);
        let item = glyph_item(glyph_start, glyph_len, line_index as f32);
        let (item_start, item_len) = tree.push_line_items(std::slice::from_ref(&item));
        lines.push(LineBox {
            item_start,
            item_len,
            baseline: line_index as f32,
            ..Default::default()
        });
        model_items.push(item);
    }
    let (start, len) = tree.push_lines(lines.clone());
    tree.get_mut(root)
        .expect("root")
        .set_payload(FragmentPayload::LineRange { start, len });
    let stored = tree.lines_for(tree.get(root).expect("root"));
    assert_eq!(stored, lines.as_slice());
    for (line, model) in stored.iter().zip(&model_items) {
        assert_eq!(tree.line_items(line), std::slice::from_ref(model));
    }
    assert_eq!(tree.glyphs().len(), 20_000);
    let collected: Vec<FragmentGlyph> = tree.shaped_glyphs.iter().copied().collect();
    assert_eq!(collected, model_glyphs);
    assert!(tree
        .shaped_glyphs
        .chunk_bytes()
        .iter()
        .all(|&bytes| bytes <= 64 * 1024));
}

#[test]
fn inline_log_chunks_stay_within_64k_and_are_freed() {
    let mut tree = FragmentTree::new();
    let frag = tree.alloc_fragment(empty_fragment(0, None));
    let mark = tree.mark();
    for index in 0..5000 {
        let node = NodeId::from_index(100 + index).expect("node");
        tree.register_inline_node(node, frag);
    }
    let bytes = tree.inline_log.chunk_bytes();
    assert!(bytes.len() >= 2, "{bytes:?}");
    assert!(bytes.iter().all(|&size| size <= 64 * 1024), "{bytes:?}");
    assert_eq!(tree.inline_log.len(), 5000);
    tree.rollback(mark);
    assert_eq!(tree.inline_log.len(), 0);
    assert_eq!(tree.inline_log.chunk_bytes().len(), 1);
    tree.release();
    assert_eq!(tree.inline_log.bytes_held(), 0);
}

#[test]
fn rollback_after_many_paragraphs_restores_earlier_lookups() {
    let mut tree = FragmentTree::new();
    let old = tree.alloc_fragment(empty_fragment(0, None));
    let new = tree.alloc_fragment(empty_fragment(1, None));
    let earlier: Vec<NodeId> = (0..3000)
        .map(|index| NodeId::from_index(index + 1).expect("node"))
        .collect();
    for &node in &earlier {
        tree.register_inline_node(node, old);
    }
    let mark = tree.mark();
    for index in 0..3000 {
        let node = NodeId::from_index(3001 + index).expect("node");
        tree.register_inline_node(node, new);
    }
    for &node in &earlier[..100] {
        tree.register_inline_node(node, new);
    }
    tree.rollback(mark);
    for &node in &earlier {
        assert_eq!(tree.inline_fragment_for_node(node), Some(old));
    }
    for index in 0..3000 {
        let node = NodeId::from_index(3001 + index).expect("node");
        assert_eq!(tree.inline_fragment_for_node(node), None);
    }
    tree.release();
}

#[test]
fn nested_marks_restore_each_level() {
    let mut tree = FragmentTree::new();
    let node = NodeId::from_index(7).expect("node");
    let [a, b, c] = [0, 1, 2].map(|index| tree.alloc_fragment(empty_fragment(index, None)));
    tree.register_inline_node(node, a);
    let outer = tree.mark();
    tree.register_inline_node(node, b);
    let inner = tree.mark();
    tree.register_inline_node(node, c);
    tree.rollback(inner);
    assert_eq!(tree.inline_fragment_for_node(node), Some(b));
    tree.release();
    tree.rollback(outer);
    assert_eq!(tree.inline_fragment_for_node(node), Some(a));
    tree.release();
}

#[test]
fn deep_fragment_chain_copies_without_overflow() {
    const DEPTH: usize = 100_000;
    let mut tree = FragmentTree::new();
    let root = tree.alloc_fragment(empty_fragment(0, None));
    let mut parent = root;
    for index in 1..=DEPTH {
        let id = tree.alloc_fragment(empty_fragment(index as u32, None));
        tree.append_child(parent, id);
        parent = id;
    }
    let mut copy = FragmentTree::new();
    let (new_root, mapping) = copy.copy_subtree_from(&tree, root).expect("copy");
    assert_eq!(mapping.len(), DEPTH + 1);
    let mut depth = 0;
    let mut current = Some(new_root);
    while let Some(id) = current {
        depth += 1;
        current = copy.get(id).and_then(|fragment| fragment.first_child);
    }
    assert_eq!(depth, DEPTH + 1);
}
