// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Changing the children of one box in a tree that stays. New boxes get the next ids, so ids are
//! in tree order only right after a build.

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use style::selector_parser::PseudoElement;
use wave_dom::NodeId;

use super::{BoxKind, BoxNode, BoxTree, StyleId};
use crate::style_extract::{BoxStyle, DisplayMode, PositionKind};
use crate::BoxId;

/// Boxes to look at for a layer in the one before a change. A larger one counts as a box without,
/// which only means that waiting boxes are ordered again.
const MAX_LAYER_SEARCH: usize = 256;

/// A walk over boxes, mostly a few siblings or descendants, so the heap stays out of it.
type BoxStack = SmallVec<[BoxId; 16]>;

/// What boxes that are gone had done to those after them. No later look at the tree can find that
/// out.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Dropped {
    pub(crate) has_items: bool, // They can have counted for a list around the box.
    pub(crate) has_layers: bool,
}

/// A set of counters by name, as one bit for each. The last bit is for all names after the first
/// ones, and the first is for quotes, which count how deep they are nested.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Counters(u64);

const MANY_COUNTERS: usize = 63;
const LIST_ITEM: &str = "list-item"; // The counter that list items share.

impl Counters {
    pub(crate) const QUOTES: Self = Self(1);
    const SHARED: Self = Self(1 << MANY_COUNTERS);

    pub(crate) fn meets(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// The bit that several names share always stays. The other set can have it for another name
    /// than this one.
    #[must_use]
    pub(crate) fn without(self, other: Self) -> Self {
        Self(self.0 & (!other.0 | Self::SHARED.0))
    }

    #[must_use]
    pub(crate) fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// The counters of a tree: who changes them for the boxes after it, and which ones are read. A box
/// that changes none is not here, so most pages have only their lists in this.
#[derive(Debug, Default)]
pub(crate) struct CounterUse {
    names: Vec<String>,
    read: Counters,
    changed_by: FxHashMap<BoxId, Counters>,
    /// Changed by elements that have no box of their own. Nobody knows when they go, so any change
    /// of the page can be about them.
    changed_without_box: Counters,
    /// An item changes the counter of items without an entry in `changed_by`, or a long list would
    /// have one for each of them.
    reads_items: bool,
    /// The number that a list goes on from after an item. Lists that show none are not here, and
    /// neither are the items in front of the first one that shows its number.
    numbers: FxHashMap<NodeId, i32>,
    numbered: FxHashSet<NodeId>,
    has_loose_numbers: bool,
}

impl CounterUse {
    pub(crate) fn of_name(&mut self, name: &str) -> Counters {
        let known = self.names.iter().position(|known| known == name);
        let index = known.unwrap_or_else(|| {
            if self.names.len() < MANY_COUNTERS {
                self.names.push(name.to_owned());
            }
            self.names.len() - 1
        });
        Counters(1 << (index + 1).min(MANY_COUNTERS))
    }

    pub(crate) fn of_items(&mut self) -> Counters {
        self.of_name(LIST_ITEM)
    }

    pub(crate) fn note_read(&mut self, name: &str) {
        let counter = self.of_name(name);
        self.read = self.read.with(counter);
        self.reads_items |= name == LIST_ITEM;
    }

    pub(crate) fn note_quotes_read(&mut self) {
        self.read = self.read.with(Counters::QUOTES);
    }

    pub(crate) fn reads_items(&self) -> bool {
        self.reads_items
    }

    pub(crate) fn note_change(&mut self, id: Option<BoxId>, counters: Counters) {
        if counters.is_empty() {
            return;
        }
        if let Some(id) = id {
            self.changed_by.insert(id, counters);
        } else {
            self.changed_without_box = self.changed_without_box.with(counters);
        }
    }

    /// Whether any box on the page reads one of these counters.
    /// Where that box is does not matter, so this can find one that comes earlier.
    pub(crate) fn are_read(&self, counters: Counters) -> bool {
        let changed = counters.with(self.changed_without_box);
        changed.meets(self.read)
    }

    pub(crate) fn note_number(&mut self, list: Option<NodeId>) {
        if let Some(list) = list {
            self.numbered.insert(list);
        } else {
            self.has_loose_numbers = true;
        }
    }

    pub(crate) fn note_item(&mut self, item: NodeId, list: NodeId, number: i32) {
        if self.shows_numbers(Some(list)) {
            self.numbers.insert(item, number);
        }
    }

    /// Whether some item of the list shows its number. Items outside of any list count by their
    /// parents, and are not told apart here.
    pub(crate) fn shows_numbers(&self, list: Option<NodeId>) -> bool {
        list.map_or(self.has_loose_numbers, |list| self.numbered.contains(&list))
    }

    pub(crate) fn number_after(&self, item: NodeId) -> Option<i32> {
        self.numbers.get(&item).copied()
    }
}

fn paints_in_layer(style: &BoxStyle, is_item: bool) -> bool {
    match style.position {
        PositionKind::Relative | PositionKind::Sticky => true,
        PositionKind::Absolute | PositionKind::Fixed => false,
        PositionKind::Static => style.creates_stacking_context(is_item),
    }
}

impl BoxTree {
    pub(crate) fn counters(&self) -> &CounterUse {
        &self.counters
    }

    pub(crate) fn counters_mut(&mut self) -> &mut CounterUse {
        &mut self.counters
    }

    /// Whether one of the boxes or a box in them can paint in a layer. A `z-index` makes one for an
    /// item of a flex or grid container, and those count here wherever they are.
    pub(crate) fn may_have_layers(&self, ids: &[BoxId]) -> bool {
        let mut stack = BoxStack::from_slice(ids);
        while let Some(id) = stack.pop() {
            let style = self.style(id);
            if style.is_some_and(|style| paints_in_layer(style, true)) {
                return true;
            }
            stack.extend(self.children(id));
        }
        false
    }

    /// Whether there is a layer for sure in a box that is not large. It must not count one that is
    /// only there for some kinds of parents.
    pub(crate) fn has_layers(&self, id: BoxId) -> bool {
        let (mut stack, mut count) = (BoxStack::from_slice(&[id]), 0);
        while let Some(id) = stack.pop() {
            count += 1;
            let style = self.style(id);
            if style.is_some_and(|style| paints_in_layer(style, false)) {
                return true;
            }
            stack.extend(self.children(id).take(MAX_LAYER_SEARCH));
            if count + stack.len() > MAX_LAYER_SEARCH {
                return false;
            }
        }
        false
    }

    pub(crate) fn box_slots(&self) -> u32 {
        self.boxes.len() as u32
    }

    /// Boxes that are not in the tree any more. Their ids stay taken until the next build, since
    /// caches still know them.
    pub(crate) fn dropped_count(&self) -> usize {
        self.dropped
    }

    /// The pseudo-element that made a box. A box around generated text has none, although it holds
    /// more than the nodes in it.
    pub(crate) fn made_by(&self, id: BoxId) -> Option<PseudoElement> {
        self.pseudo_source_of(id).map(|source| source.pseudo)
    }

    /// Link `added` between two children of `parent`, in the place of all that were there. Without
    /// a neighbor on one side, that is the end of the list.
    pub(crate) fn replace_between(
        &mut self,
        parent: BoxId,
        before: Option<BoxId>,
        after: Option<BoxId>,
        added: &[BoxId],
    ) {
        let mut last = before;
        for &child in added {
            if let Some(child) = self.get_mut(child) {
                child.parent = Some(parent);
            }
            self.link(parent, last, Some(child));
            last = Some(child);
        }
        self.link(parent, last, after);
    }

    fn link(&mut self, parent: BoxId, last: Option<BoxId>, next: Option<BoxId>) {
        if let Some(last) = last {
            if let Some(last) = self.get_mut(last) {
                last.next_sibling = next;
            }
        } else if let Some(parent) = self.get_mut(parent) {
            parent.first_child = next;
        }
    }

    /// Forget boxes that were unlinked, with everything in them.
    /// The result is what others can still have from them.
    pub(crate) fn drop_boxes(&mut self, ids: &[BoxId]) -> Dropped {
        let mut dropped = Dropped::default();
        let mut stack = BoxStack::from_slice(ids);
        while let Some(id) = stack.pop() {
            #[cfg(test)]
            crate::fragment_visits::visit();
            if let Some(style) = self.style(id) {
                dropped.has_items |=
                    style.display == DisplayMode::ListItem || style.is_inline_list_item();
                dropped.has_layers |= paints_in_layer(style, true);
            }
            stack.extend(self.children(id));
            let node = self.get(id).and_then(|node| node.node_id);
            if let Some(node) = node {
                self.counters.numbers.remove(&node);
            }
            self.counters.changed_by.remove(&id);
            let synthetic = self
                .get(id)
                .and_then(|node| self.synthetic_text_index(id, node));
            if let Some(entry) = synthetic.and_then(|index| self.synthetic_texts.get_mut(index)) {
                entry.source = None;
            }
            self.pseudo_sources.remove(&id);
            self.content_images.remove(&id);
            self.extra.remove(&id);
            self.dropped += 1;
        }
        dropped
    }

    /// The counters that boxes change for those after them. A box that no element made has none of
    /// its own, but the elements in it can.
    pub(crate) fn changed_by_boxes(&self, ids: &[BoxId]) -> Counters {
        let mut changed = Counters::default();
        let mut stack = BoxStack::from_slice(ids);
        while let Some(id) = stack.pop() {
            let own = self.counters.changed_by.get(&id).copied();
            changed = changed.with(own.unwrap_or_default());
            if self.get(id).is_some_and(|node| node.node_id.is_none()) {
                stack.extend(self.children(id));
            }
        }
        changed
    }

    /// Whether nothing but nodes of the document made the box, so that building those again makes
    /// all of it. A run of text between blocks can also have generated text in it.
    pub(crate) fn is_made_of_nodes(&self, id: BoxId) -> bool {
        let is_of_node = |node: &BoxNode| node.node_id.is_some();
        let Some(node) = self.get(id) else {
            return false;
        };
        let mut children = self.children(id).filter_map(|child| self.get(child));
        is_of_node(node)
            || (node.kind == BoxKind::AnonymousBlock
                && self.split_block_node(id).is_none()
                && self.made_by(id).is_none()
                && children.all(is_of_node))
    }

    /// Give the boxes from `first_box` on the styles that the tree has already, and free those that
    /// nothing uses. A list that grows for hours would otherwise get one more for each item.
    pub(crate) fn share_styles(&mut self, first_box: u32, first_style: usize) {
        let slots = self.box_slots().saturating_sub(first_box) as usize;
        let mut used: SmallVec<[StyleId; 8]> = SmallVec::with_capacity(slots);
        for index in first_box..self.box_slots() {
            let Some(style) = self.boxes.get(index).map(|node| node.style_id) else {
                continue;
            };
            let hash = self.style_hash(style);
            let known = self.find_style_with_hash(self.style_by_id(style), hash);
            let style = known.unwrap_or(style);
            if let Some(node) = self.boxes.get_mut(index) {
                node.style_id = style;
            }
            used.push(style);
        }
        self.styles.settle_new(first_style, &used);
        let styles = &self.styles;
        self.computed_style_ids
            .retain(|_, id| styles.get(*id).is_some());
    }
}

#[cfg(test)]
mod tests {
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
}
