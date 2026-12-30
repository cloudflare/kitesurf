// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which boxes keep their cached layouts when a page gets a new box tree. Boxes are numbered in
//! tree order, so a new one changes the ids of all boxes after it and around it.

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

use super::BoxTree;
use crate::BoxId;

/// The new ids of the boxes that look the same to layout in both trees, with everything in them
/// and with the boxes around them. The index is the old id. A pair's id is written as soon as the
/// pair is found and cleared if the pair or a box in it changed, so only intact pairs stay kept.
#[derive(Debug)]
pub(crate) struct KeptBoxes(Vec<Option<BoxId>>);

impl KeptBoxes {
    pub(crate) fn between(old: &BoxTree, new: &BoxTree) -> Self {
        let Some((old_root, new_root)) = old.root.zip(new.root) else {
            return Self(Vec::new());
        };
        if affects_all_layouts(old, new) {
            return Self(Vec::new());
        }
        let mut kept = Self(vec![None; old.boxes.len()]);
        kept.0[old_root.index() as usize] = Some(new_root);
        let mut current = Some(old_root);
        while let Some(old_id) = current {
            let paired = kept.0[old_id.index() as usize];
            let mut child = None;
            if let Some(new_id) = paired {
                pair_children(old, new, &mut kept, old_id, new_id);
                child = old.get(old_id).and_then(|node| node.first_child);
            }
            current = child.or_else(|| next_sibling_up(old, old_id));
        }
        kept
    }

    pub(crate) fn new_id(&self, old: BoxId) -> Option<BoxId> {
        self.0.get(old.index() as usize).copied().flatten()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (BoxId, BoxId)> + '_ {
        (0u32..)
            .zip(&self.0)
            .filter_map(|(index, new)| BoxId::from_index(index).zip(*new))
    }
}

/// First lines tie a layout to boxes elsewhere on the page. Ruby anywhere on it changes how lines
/// without ruby are laid out.
fn affects_all_layouts(old: &BoxTree, new: &BoxTree) -> bool {
    old.has_ruby != new.has_ruby
        || !old.first_line_boxes.is_empty()
        || !new.first_line_boxes.is_empty()
}

/// Pair the children of a pair, or none if the two differ, because layout also reads the styles of
/// ancestors. Boxes without a node have no name, so they only pair up before the first change.
fn pair_children(old: &BoxTree, new: &BoxTree, kept: &mut KeptBoxes, old_id: BoxId, new_id: BoxId) {
    if !looks_same(old, old_id, new, new_id) {
        mark_changed(old, kept, old_id);
        return;
    }
    let (mut before, mut after) = (old.children(old_id), new.children(new_id));
    let (old_tail, new_tail) = loop {
        match (before.next(), after.next()) {
            (Some(a), Some(b)) if node_of(old, a) == node_of(new, b) => {
                kept.0[a.index() as usize] = Some(b);
            }
            tails => break tails,
        }
    };
    if old_tail.is_some() || new_tail.is_some() {
        mark_changed(old, kept, old_id);
        let mut unpaired: FxHashMap<NodeId, BoxId> = new_tail
            .into_iter()
            .chain(after)
            .filter_map(|id| Some((node_of(new, id)?, id)))
            .collect();
        let tail = old_tail
            .into_iter()
            .chain(before)
            .filter_map(|id| Some((id, unpaired.remove(&node_of(old, id)?)?)));
        for (a, b) in tail {
            kept.0[a.index() as usize] = Some(b);
        }
    }
}

/// Clear the kept id of a pair that changed and of its ancestors, which hold that change.
fn mark_changed(old: &BoxTree, kept: &mut KeptBoxes, id: BoxId) {
    let mut current = Some(id);
    while let Some(at) = current {
        if kept.0[at.index() as usize].take().is_none() {
            return;
        }
        current = old.get(at).and_then(|node| node.parent);
    }
}

/// The next box of the old tree in pre-order once the subtree of `id` is done.
fn next_sibling_up(old: &BoxTree, id: BoxId) -> Option<BoxId> {
    let mut node = old.get(id)?;
    while node.next_sibling.is_none() {
        node = old.get(node.parent?)?;
    }
    node.next_sibling
}

fn node_of(tree: &BoxTree, id: BoxId) -> Option<NodeId> {
    tree.get(id)?.node_id
}

/// Whether the boxes are the same to layout, apart from their children, which are compared on their
/// own, and their text, which dirty bits or `changed_generated_text` report.
fn looks_same(old: &BoxTree, old_id: BoxId, new: &BoxTree, new_id: BoxId) -> bool {
    let (Some(a), Some(b)) = (old.get(old_id), new.get(new_id)) else {
        return false;
    };
    (a.kind, a.node_id, a.flags) == (b.kind, b.node_id, b.flags)
        && old.style_hash(a.style_id) == new.style_hash(b.style_id)
        && old.meta_of(old_id, a) == new.meta_of(new_id, b)
        && old.text_slice(old_id, a) == new.text_slice(new_id, b)
        && old.pseudo_source_of(old_id) == new.pseudo_source_of(new_id)
        && old.content_image_url(old_id) == new.content_image_url(new_id)
        && old.split_block_node(old_id) == new.split_block_node(new_id)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod walk_tests;
