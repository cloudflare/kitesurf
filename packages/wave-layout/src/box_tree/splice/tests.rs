use super::{CounterUse, Counters};
use crate::box_tree::{BoxKind, BoxMetadata, BoxNode, BoxTree, NO_EXTRA};
use crate::style_extract::BoxStyle;
use crate::BoxId;
use style::selector_parser::PseudoElement;
use wave_dom::NodeId;

#[test]
fn a_counter_that_shares_its_bit_is_never_ruled_out() {
    let mut counters = CounterUse::default();
    let bits: Vec<Counters> = (0..100)
        .map(|index| counters.of_name(&format!("c{index}")))
        .collect();
    assert_eq!(counters.of_name("c0"), bits[0]);
    assert!(bits[0].without(bits[0]).is_empty());
    assert!(!bits[0].meets(bits[1]) && !bits[0].meets(Counters::QUOTES));
    assert!(bits[98].without(bits[99]).meets(bits[98]));
}

fn alloc(tree: &mut BoxTree, kind: BoxKind, extra: u32) -> BoxId {
    let style = tree.push_style(BoxStyle::default());
    tree.alloc_box_with_extra(BoxNode::new(kind, None, style), extra)
}

/// A root with its children in `order`. Box 1 carries metadata, box 2 is synthetic text.
fn tree_with(order: &[usize]) -> (BoxTree, Vec<BoxId>) {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, BoxKind::Block, NO_EXTRA);
    let meta = tree.push_meta(BoxMetadata {
        col_span: 2,
        ..BoxMetadata::default()
    });
    let a = alloc(&mut tree, BoxKind::Block, NO_EXTRA);
    let b = alloc(&mut tree, BoxKind::Replaced, meta);
    let style = tree.push_style(BoxStyle::default());
    let c = tree.alloc_synthetic_text("c".to_owned(), style);
    let ids = vec![root, a, b, c];
    let children: Vec<BoxId> = order.iter().map(|&index| ids[index + 1]).collect();
    tree.append_children(root, children);
    (tree, ids)
}

fn assert_same(tree: &BoxTree, fresh: &BoxTree, ids: &[BoxId]) {
    for &id in ids {
        let a = tree.get(id).expect("box");
        let b = fresh.get(id).expect("box");
        assert_eq!(
            (a.parent, a.first_child, a.next_sibling),
            (b.parent, b.first_child, b.next_sibling)
        );
        assert_eq!((a.kind, a.flags), (b.kind, b.flags));
        assert_eq!(tree.meta_of(id, a), fresh.meta_of(id, b));
        assert_eq!(
            tree.synthetic_text_of(id, a),
            fresh.synthetic_text_of(id, b)
        );
        assert_eq!(tree.extra_of(id, a), fresh.extra_of(id, b));
    }
    assert_eq!(tree.extra, fresh.extra);
}

#[test]
fn pseudo_sources_of_synthetic_text_and_boxes_are_found_and_cleared() {
    let mut tree = BoxTree::new();
    let style = tree.push_style(BoxStyle::default());
    let origin = NodeId::from_index(1).expect("node id");
    let marker = tree.alloc_synthetic_text("1.".to_owned(), style);
    tree.set_pseudo_source(marker, origin, PseudoElement::Marker);
    let before = tree.alloc_synthetic_text("x".to_owned(), style);
    tree.set_pseudo_source(before, origin, PseudoElement::Before);
    let block = tree.alloc_box(BoxNode::new(BoxKind::Block, None, style));
    tree.set_pseudo_source(block, origin, PseudoElement::After);
    assert_eq!(
        tree.pseudo_source_of(marker).map(|source| source.pseudo),
        Some(PseudoElement::Marker)
    );
    assert_eq!(tree.made_by(marker), Some(PseudoElement::Marker));
    assert_eq!(
        tree.pseudo_source_of(before).map(|source| source.pseudo),
        Some(PseudoElement::Before)
    );
    assert_eq!(
        tree.pseudo_source_of(block).map(|source| source.pseudo),
        Some(PseudoElement::After)
    );
    assert_eq!(
        tree.pseudo_box(block).map(|source| source.pseudo),
        Some(PseudoElement::After)
    );
    assert!(tree.pseudo_box(marker).is_none());
    assert!(!tree.pseudo_sources.contains_key(&marker));
    assert!(tree.pseudo_sources.contains_key(&block));
    tree.drop_boxes(&[marker, before, block]);
    assert!(tree.pseudo_source_of(marker).is_none());
    assert!(tree.pseudo_source_of(before).is_none());
    assert!(tree.pseudo_source_of(block).is_none());
    assert!(tree.pseudo_sources.is_empty());
}

#[test]
fn a_spliced_child_keeps_links_and_extra_in_step() {
    let (mut spliced, ids) = tree_with(&[0, 2]);
    spliced.replace_between(ids[0], Some(ids[1]), Some(ids[3]), &[ids[2]]);
    let (fresh, _) = tree_with(&[0, 1, 2]);
    assert_same(&spliced, &fresh, &ids);

    spliced.replace_between(ids[0], Some(ids[1]), Some(ids[3]), &[]);
    spliced.drop_boxes(&[ids[2]]);
    let (mut fresh_out, _) = tree_with(&[0, 2]);
    fresh_out.drop_boxes(&[ids[2]]);
    assert_same(&spliced, &fresh_out, &[ids[0], ids[1], ids[3]]);
}
