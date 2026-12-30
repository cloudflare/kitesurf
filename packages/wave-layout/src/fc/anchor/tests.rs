use super::*;
use crate::box_tree::{BoxKind, BoxTree};
use crate::style_extract::BoxStyle;

#[test]
fn preorder_times_answer_descendant_queries() {
    let mut boxes = BoxTree::new();
    let root = boxes.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
    let child = boxes.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
    let grandchild = boxes.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
    let sibling = boxes.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
    boxes.append_child(root, child);
    boxes.append_child(child, grandchild);
    boxes.append_child(root, sibling);
    let map = AnchorMap::build(None, &boxes);
    assert!(map.is_descendant_or_self(&boxes, root, root));
    assert!(map.is_descendant_or_self(&boxes, root, grandchild));
    assert!(map.is_descendant_or_self(&boxes, child, grandchild));
    assert!(!map.is_descendant_or_self(&boxes, grandchild, root));
    assert!(!map.is_descendant_or_self(&boxes, child, sibling));
}

#[test]
fn around_bits_track_insert_contains_and_clear() {
    let mut bits = DenseBits::default();
    let first = BoxId::from_index(0).expect("box id 0");
    let far = BoxId::from_index(200).expect("box id 200");
    let missing = BoxId::from_index(65).expect("box id 65");
    assert!(!bits.contains(first.index()));
    assert!(bits.insert(first.index()));
    assert!(!bits.insert(first.index()));
    assert!(bits.insert(far.index()));
    assert!(bits.contains(first.index()));
    assert!(bits.contains(far.index()));
    assert!(!bits.contains(missing.index()));
    assert!(!bits.contains(u32::MAX - 1));
    bits.clear();
    assert!(!bits.contains(first.index()));
    assert!(!bits.contains(far.index()));
}
