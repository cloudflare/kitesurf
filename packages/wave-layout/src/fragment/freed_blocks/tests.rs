use super::*;
use crate::fragment::FragmentInit;
#[test]
fn in_place_prune_matches_rebuild() {
    let mut tree = FragmentTree::new();
    let box_id = BoxId::from_index(0).expect("box id");
    for _ in 0..24 {
        tree.alloc_fragment(FragmentInit::new(box_id, None, Default::default()));
    }
    tree.fragments.free(0);
    for round in 0u32..8 {
        let fid = |n: u32| FragmentId::from_index(n % 30).expect("id");
        let order: Vec<_> = (0u32..200).map(|i| fid((i * 7919 + round) >> 8)).collect();
        let (mut seen, mut old) = (DenseBits::default(), Vec::new());
        for &id in order.iter().rev() {
            if tree.fragments.get(id.index()).is_some() && seen.insert(id.index()) {
                old.push(id);
            }
        }
        old.reverse();
        tree.alloc_order = order;
        tree.freed_dirty = true;
        tree.prune_after_pass();
        assert_eq!(tree.alloc_order, old, "round {round}");
    }
}
