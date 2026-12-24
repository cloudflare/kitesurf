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
/// and with the boxes around them. The index is the old id.
#[derive(Debug)]
pub(crate) struct KeptBoxes(Vec<Option<BoxId>>);

#[derive(Clone, Copy)]
struct Pair {
    old: BoxId,
    new: BoxId,
    parent: usize,
    is_intact: bool, // No box in it changed, came or went.
}

impl KeptBoxes {
    pub(crate) fn between(old: &BoxTree, new: &BoxTree) -> Self {
        let mut kept = Self(vec![None; old.boxes.len()]);
        let roots = old.root.zip(new.root);
        let Some((old_root, new_root)) = roots.filter(|_| !affects_all_layouts(old, new)) else {
            return kept;
        };
        let mut pairs = vec![Pair::new(old_root, new_root, 0)];
        let mut index = 0;
        while index < pairs.len() {
            pair_children(old, new, &mut pairs, index);
            index += 1;
        }
        for index in (0..pairs.len()).rev() {
            let pair = pairs[index];
            if pair.is_intact {
                kept.0[pair.old.index() as usize] = Some(pair.new);
            } else {
                pairs[pair.parent].is_intact = false;
            }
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

impl Pair {
    fn new(old: BoxId, new: BoxId, parent: usize) -> Self {
        Self {
            old,
            new,
            parent,
            is_intact: true,
        }
    }
}

/// First lines tie a layout to boxes elsewhere on the page. Ruby anywhere on it changes how lines
/// without ruby are laid out.
fn affects_all_layouts(old: &BoxTree, new: &BoxTree) -> bool {
    let has_first_lines = |tree: &BoxTree| !tree.first_line_boxes.is_empty();
    old.has_ruby != new.has_ruby || has_first_lines(old) || has_first_lines(new)
}

/// Pair the children of a pair, or none if the two differ, because layout also reads the styles of
/// ancestors. Boxes without a node have no name, so they only pair up before the first change.
fn pair_children(old: &BoxTree, new: &BoxTree, pairs: &mut Vec<Pair>, parent: usize) {
    let pair = pairs[parent];
    if !looks_same(old, pair.old, new, pair.new) {
        pairs[parent].is_intact = false;
        return;
    }
    let mut before = old.children(pair.old);
    let mut after = new.children(pair.new);
    let (old_tail, new_tail);
    loop {
        match (before.next(), after.next()) {
            (Some(a), Some(b)) if node_of(old, a) == node_of(new, b) => {
                pairs.push(Pair::new(a, b, parent));
            }
            (a, b) => {
                (old_tail, new_tail) = (a, b);
                break;
            }
        }
    }
    let is_intact = old_tail.is_none() && new_tail.is_none();
    pairs[parent].is_intact = is_intact;
    if is_intact {
        return;
    }

    let mut unpaired: FxHashMap<NodeId, BoxId> = new_tail
        .into_iter()
        .chain(after)
        .filter_map(|id| Some((node_of(new, id)?, id)))
        .collect();
    pairs.extend(old_tail.into_iter().chain(before).filter_map(|id| {
        let new_id = unpaired.remove(&node_of(old, id)?)?;
        Some(Pair::new(id, new_id, parent))
    }));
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
        && old.meta_of(a) == new.meta_of(b)
        && old.text_slice(a) == new.text_slice(b)
        && (old.pseudo_sources.is_empty() && new.pseudo_sources.is_empty()
            || old.pseudo_sources.get(&old_id) == new.pseudo_sources.get(&new_id))
        && (old.content_images.is_empty() && new.content_images.is_empty()
            || old.content_image_url(old_id) == new.content_image_url(new_id))
        && old.split_block_node(old_id) == new.split_block_node(new_id)
}

#[cfg(test)]
mod tests;
