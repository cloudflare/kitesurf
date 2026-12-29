use super::*;
use crate::box_builder::build_box_tree;
use wave_dom::Document;

/// The breadth-first walk over a list of pairs, as it was before the walk over the old tree.
fn between_reference(old: &BoxTree, new: &BoxTree) -> Vec<Option<BoxId>> {
    const CHANGED: u32 = 1 << 31;
    let Some((old_root, new_root)) = old.root.zip(new.root) else {
        return Vec::new();
    };
    if affects_all_layouts(old, new) {
        return Vec::new();
    }
    let mut kept = vec![None; old.boxes.len()];
    let mut pairs: Vec<(BoxId, BoxId, u32)> = vec![(old_root, new_root, 0)];
    let mut index = 0;
    while index < pairs.len() {
        let (old_id, new_id) = (pairs[index].0, pairs[index].1);
        let parent = index as u32;
        index += 1;
        if !looks_same(old, old_id, new, new_id) {
            pairs[parent as usize].2 |= CHANGED;
            continue;
        }
        let (mut before, mut after) = (old.children(old_id), new.children(new_id));
        let (old_tail, new_tail) = loop {
            match (before.next(), after.next()) {
                (Some(a), Some(b)) if node_of(old, a) == node_of(new, b) => {
                    pairs.push((a, b, parent));
                }
                tails => break tails,
            }
        };
        if old_tail.is_some() || new_tail.is_some() {
            pairs[parent as usize].2 |= CHANGED;
            let mut unpaired: FxHashMap<NodeId, BoxId> = new_tail
                .into_iter()
                .chain(after)
                .filter_map(|id| Some((node_of(new, id)?, id)))
                .collect();
            for id in old_tail.into_iter().chain(before) {
                if let Some(b) = node_of(old, id).and_then(|node| unpaired.remove(&node)) {
                    pairs.push((id, b, parent));
                }
            }
        }
    }
    for index in (0..pairs.len()).rev() {
        let (old_id, new_id, parent) = pairs[index];
        if parent & CHANGED == 0 {
            kept[old_id.index() as usize] = Some(new_id);
        } else {
            pairs[(parent & !CHANGED) as usize].2 |= CHANGED;
        }
    }
    kept
}

#[test]
fn the_walk_keeps_what_the_pair_list_kept() {
    let pages = [
        ("<p>a</p><p>b</p><p>c</p>", "<p>a</p><p>b</p>"),
        ("<p>a</p><p>b</p>", "<p>a</p><p>new</p><p>b</p>"),
        ("<ul><li>one</li><li>two</li></ul>", "<ul><li>one</li></ul>"),
        ("<div><b>a</b><b>b</b></div>", "<div><b>b</b></div>"),
    ];
    for (before, after) in pages {
        let [old, new] = [before, after].map(|body| {
            let mut doc = Document::from_html(&format!("<body>{body}</body>"));
            doc.resolve_styles();
            build_box_tree(&doc)
        });
        let kept = KeptBoxes::between(&old, &new);
        assert_eq!(kept.0, between_reference(&old, &new), "{before} -> {after}");
        for index in 0..old.boxes.len() as u32 {
            let id = BoxId::from_index(index).expect("id");
            assert_eq!(kept.new_id(id), kept.0[index as usize]);
        }
        assert_eq!(kept.iter().count(), kept.0.iter().flatten().count());
    }
}
