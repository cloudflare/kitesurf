// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Changing the children of one box in a tree that stays. New boxes get the next ids, so ids are
//! in tree order only right after a build.

use style::selector_parser::PseudoElement;

use super::{BoxKind, BoxNode, BoxTree};
use crate::style_extract::DisplayMode;
use crate::BoxId;

impl BoxTree {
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
        self.pseudo_sources.get(&id).map(|source| source.pseudo)
    }

    /// Whether building the boxes read a counter or a quote, which every element in front can
    /// change.
    pub(crate) fn reads_counters(&self) -> bool {
        self.reads_counters
    }

    pub(crate) fn note_counter_read(&mut self) {
        self.reads_counters = true;
    }

    /// Whether any list item shows its number. Without one, items can come and go without a look at
    /// those after them.
    pub(crate) fn has_numbers(&self) -> bool {
        self.has_numbers
    }

    pub(crate) fn note_number(&mut self) {
        self.has_numbers = true;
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
        if let Some(parent) = self.get_mut(parent).filter(|_| after.is_none()) {
            parent.last_child = last;
        }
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

    /// Forget a box that was unlinked, with everything in it. Returns whether that had list items,
    /// which can have counted for a list around it.
    pub(crate) fn drop_box(&mut self, id: BoxId) -> bool {
        let mut has_items = false;
        let mut stack = vec![id];
        while let Some(id) = stack.pop() {
            #[cfg(test)]
            crate::fragment_visits::visit();
            has_items |= self.style(id).is_some_and(|style| {
                style.display == DisplayMode::ListItem || style.is_inline_list_item()
            });
            stack.extend(self.children(id));
            self.pseudo_sources.remove(&id);
            self.dropped += 1;
        }
        has_items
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
        let mut used = Vec::new();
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
