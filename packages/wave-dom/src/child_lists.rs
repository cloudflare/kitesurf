// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Restyles the siblings of children that come and go. Each change only leaves a note, and the
//! next style resolution looks at the children of a parent once for all its notes.

use std::iter::successors;

use markup5ever::{LocalName, Namespace};
use rustc_hash::{FxHashMap, FxHashSet};
use sand::selectors::invalidation::Change as SandChange;
use selectors::matching::ElementSelectorFlags;
use selectors::{Element as _, NthIndexCache};
use style::invalidation::element::invalidation_map::TSStateForInvalidation;
use style::invalidation::element::restyle_hints::RestyleHint;

use crate::element::NamespaceId;
use crate::selector_features::{EndReach, SelectorFeatures};
use crate::stylo_bridge::WaveNode;
use crate::{Document, NodeId, SelectorImpl};

type TypeKey = (NamespaceId, LocalName, Option<Namespace>);

const NTH_FLAGS: ElementSelectorFlags = ElementSelectorFlags::HAS_SLOW_SELECTOR_NTH
    .union(ElementSelectorFlags::HAS_SLOW_SELECTOR_NTH_OF);

/// Flags of a parent whose children can match by their distance from either end. Those that only
/// ask for the first or last child are not here, since each change knows both ends.
const POSITION_FLAGS: ElementSelectorFlags = ElementSelectorFlags::HAS_SLOW_SELECTOR
    .union(ElementSelectorFlags::HAS_SLOW_SELECTOR_LATER_SIBLINGS)
    .union(ElementSelectorFlags::MAY_HAVE_TREE_COUNTING_FUNCTION);

const OWNER_FLAGS: ElementSelectorFlags = ElementSelectorFlags::HAS_EMPTY_SELECTOR
    .union(ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR)
    .union(ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR_NON_SUBJECT);

/// The closest elements before and after a child, skipping text and comments. No selector counts
/// those, so their coming and going moves nothing.
pub(crate) type Neighbors = [Option<NodeId>; 2];

/// The last element of a child list when a style resolution counted it, with its index among all
/// elements and among those of its type. Later ones count on from there instead of from the start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LastIndex {
    node: NodeId,
    child: Option<i32>,
    of_type: Option<i32>,
}

#[derive(Clone, Copy)]
pub(crate) enum ChildChange {
    Inserted,
    /// The neighbors are those from before the removal, because the links of the child are gone by
    /// the time that the siblings can be marked.
    Removed(Neighbors),
}

/// What happened to the elements in one child list since the last style resolution. All that did
/// not come after a noted element are still as far from the start as they were.
#[derive(Default)]
pub(crate) struct ChildListChange {
    after: Vec<NodeId>,
    at_start: bool,
    last_inserted: Option<NodeId>,
    inserted: u32,
}

impl ChildListChange {
    /// Note a change right after `before`. If that is itself new, or noted, an earlier note covers
    /// this one, so a run of appends needs only one.
    fn note(&mut self, before: Option<NodeId>) {
        let Some(before) = before else {
            self.at_start = true;
            self.after.clear();
            return;
        };
        let is_covered = self.at_start
            || self.last_inserted == Some(before)
            || self.after.last() == Some(&before);
        if !is_covered {
            self.after.push(before);
        }
    }

    fn note_insertion(&mut self, child: NodeId, before: Option<NodeId>) {
        self.note(before);
        self.last_inserted = Some(child);
        self.inserted = self.inserted.saturating_add(1);
    }

    /// The element before a removed one takes over its note, as it comes earlier in the list.
    /// A removed element that stays noted somewhere does no harm for the same reason.
    fn note_removal(&mut self, child: NodeId, before: Option<NodeId>) {
        self.after.pop_if(|noted| *noted == child);
        self.note(before);
    }
}

impl Document {
    /// Remember how far from the end the selectors of a new sheet can reach. It never shrinks: a
    /// sheet that goes away restyles by itself what its rules matched.
    pub(crate) fn note_end_reach(&mut self, features: SelectorFeatures) {
        if features.end != EndReach::default() {
            let rare = self.rare_doc_mut();
            rare.end_reach = rare.end_reach.max(features.end);
        }
    }

    /// A parent can be flagged for a selector of a sheet that nobody noted. Nothing is known about
    /// the reach of that one, so all children count as close to the end.
    fn end_reach(&self) -> EndReach {
        let rare = self.rare_doc.as_deref();
        let noted = rare.map_or_else(EndReach::default, |rare| rare.end_reach);
        if noted == EndReach::default() {
            EndReach::UNBOUNDED
        } else {
            noted
        }
    }

    fn next_node(&self, node: NodeId) -> Option<NodeId> {
        self.links(node)?.next_sibling
    }

    fn element_neighbors(&self, child: NodeId) -> Neighbors {
        let is_element = |&id: &NodeId| self.element(id).is_some();
        let mut before = successors(self.prev_sibling(child), |&id| self.prev_sibling(id));
        let mut after = successors(self.next_node(child), |&id| self.next_node(id));
        [before.find(is_element), after.find(is_element)]
    }

    /// The neighbors of a child that is about to leave `parent`. They are only looked up if a
    /// selector looked at the position of a child of `parent`.
    pub(crate) fn neighbors_before_removal(&self, parent: NodeId, child: NodeId) -> Neighbors {
        if self.selector_flags_of(parent).is_empty() || self.element(child).is_none() {
            return [None, None];
        }
        self.element_neighbors(child)
    }

    /// Restyle `parent` after all its children are detached in one pass.
    pub(crate) fn restyle_for_emptied_parent(&mut self, parent: NodeId) {
        self.styles
            .borrow_mut()
            .note_change(self, parent, SandChange::Children);
        self.forget_last_index(parent);
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.child_list_changes.remove(&parent);
        }
        let flags = self.selector_flags_of(parent);
        if flags.is_empty() {
            return;
        }
        if flags.contains(ElementSelectorFlags::HAS_EMPTY_SELECTOR) {
            self.invalidate_relative_selector_ts_dependency(parent, TSStateForInvalidation::EMPTY);
            self.apply_restyle_hint(parent, RestyleHint::restyle_subtree());
        }
        if flags.intersects(OWNER_FLAGS) {
            self.apply_restyle_hint(parent, RestyleHint::RESTYLE_SELF);
        }
    }

    /// Restyle what depends on the children of `parent` being those that they are now. Siblings
    /// that match by their position wait for [`Self::settle_child_lists`].
    pub(crate) fn restyle_for_child_list_change(
        &mut self,
        parent: NodeId,
        child: NodeId,
        change: ChildChange,
    ) {
        match change {
            ChildChange::Inserted => {
                self.styles
                    .borrow_mut()
                    .note_child_inserted(self, parent, child);
            }
            ChildChange::Removed(_) => {
                let new_parent = self.links(child).and_then(|links| links.parent);
                let mut driver = self.styles.borrow_mut();
                match new_parent {
                    Some(_) => driver.note_change(self, parent, SandChange::Children),
                    None => driver.note_child_removed(self, parent, child),
                }
            }
        }
        let flags = self.selector_flags_of(parent);
        if flags.is_empty() {
            return;
        }
        if flags.contains(ElementSelectorFlags::HAS_EMPTY_SELECTOR) {
            self.invalidate_relative_selector_ts_dependency(parent, TSStateForInvalidation::EMPTY);
            if self.is_emptied_or_filled_host(parent, child) {
                self.apply_restyle_hint(parent, RestyleHint::restyle_subtree());
            }
        }
        if flags.intersects(OWNER_FLAGS) {
            self.apply_restyle_hint(parent, RestyleHint::RESTYLE_SELF);
        }
        if self.element(child).is_none() {
            return;
        }
        let neighbors = match change {
            ChildChange::Inserted => self.element_neighbors(child),
            ChildChange::Removed(neighbors) => neighbors,
        };
        if !matches!((change, neighbors[1]), (ChildChange::Inserted, None)) {
            self.forget_last_index(parent);
        }
        if flags.contains(ElementSelectorFlags::HAS_EDGE_CHILD_SELECTOR) {
            self.restyle_edges(neighbors);
        }
        if flags.intersects(POSITION_FLAGS) {
            let changes = &mut self.rare_doc_mut().child_list_changes;
            let noted = changes.entry(parent).or_default();
            match change {
                ChildChange::Inserted => noted.note_insertion(child, neighbors[0]),
                ChildChange::Removed(_) => noted.note_removal(child, neighbors[0]),
            }
        }
    }

    /// Restyle the element that a change at one end of the list made the first or last one, or that
    /// was it before. This cannot wait: `:has()` skips an element that is no longer at the end.
    fn restyle_edges(&mut self, [before, after]: Neighbors) {
        let nth = TSStateForInvalidation::NTH;
        if let (None, Some(first)) = (before, after) {
            self.restyle_for_position(first, nth | TSStateForInvalidation::NTH_EDGE_FIRST);
        }
        if let (Some(last), None) = (before, after) {
            self.restyle_for_position(last, nth | TSStateForInvalidation::NTH_EDGE_LAST);
        }
    }

    fn restyle_for_position(&mut self, node: NodeId, states: TSStateForInvalidation) {
        if let Some(wrapper) = self.stylo_data(node) {
            let mut data = wrapper.borrow_mut();
            data.hint.insert(RestyleHint::restyle_subtree());
        }
        self.mark_node_dirty(node, true, false);
        if !states.is_empty() {
            self.invalidate_relative_selector_ts_dependency(node, states);
        }
    }

    /// Mark the elements whose place among their siblings changed since the last style resolution.
    /// Whoever reads the style marks before one has to call this first.
    pub fn settle_child_lists(&mut self) {
        let Some(rare) = self.rare_doc.as_deref_mut() else {
            return;
        };
        for (parent, change) in std::mem::take(&mut rare.child_list_changes) {
            if self.links(parent).is_some() {
                self.settle_child_list(parent, &change);
            }
        }
    }

    fn settle_child_list(&mut self, parent: NodeId, change: &ChildListChange) {
        let flags = self.selector_flags_of(parent);
        let counts_siblings = flags.contains(ElementSelectorFlags::MAY_HAVE_TREE_COUNTING_FUNCTION);
        let has_later = flags.contains(ElementSelectorFlags::HAS_SLOW_SELECTOR_LATER_SIBLINGS);
        let has_end = flags.contains(ElementSelectorFlags::HAS_SLOW_SELECTOR);
        let reach = if has_end {
            self.end_reach()
        } else {
            EndReach::default()
        };
        let states = if flags.intersects(NTH_FLAGS) && self.has_relative_selectors() {
            TSStateForInvalidation::NTH
        } else {
            TSStateForInvalidation::empty()
        };
        if counts_siblings {
            self.restart_counting_animations(parent);
        }
        if counts_siblings || reach.is_unbounded() || (has_later && change.at_start) {
            // A shadow root has no style, and with that no hint to hand down to its children.
            if self.element(parent).is_none() {
                for id in self.elements_from(self.first_child_of(parent)) {
                    self.restyle_for_position(id, states);
                }
                return;
            }
            self.apply_restyle_hint(parent, RestyleHint::RESTYLE_DESCENDANTS);
            if !states.is_empty() {
                for id in self.elements_from(self.first_child_of(parent)) {
                    self.invalidate_relative_selector_ts_dependency(id, states);
                }
            }
            return;
        }
        let mut moved = Vec::new();
        if has_later {
            moved = self.elements_from(self.first_moved(parent, change));
        }
        if has_end {
            moved.extend(self.elements_near_end(parent, reach, change.inserted, has_later));
        }
        for id in moved {
            self.restyle_for_position(id, states);
        }
    }

    /// Give `cache` the index that `child` can count on from.
    pub(crate) fn recall_last_index(&self, child: NodeId, cache: &mut NthIndexCache) {
        let Some(rare) = self.rare_doc.as_deref() else {
            return;
        };
        if rare.last_indexes.is_empty() {
            return;
        }
        let parent = self.links(child).and_then(|links| links.parent);
        let Some(last) = parent.and_then(|parent| rare.last_indexes.get(&parent)) else {
            return;
        };
        let element = WaveNode::new(last.node).opaque();
        for (is_of_type, index) in [(false, last.child), (true, last.of_type)] {
            let cache = cache.get::<SelectorImpl>(is_of_type, false, &[]);
            if let Some(index) = index.filter(|_| cache.lookup(element).is_none()) {
                cache.insert(element, index);
            }
        }
    }

    /// The parent of `child` and what `cache` has on it, if it is the last element in there.
    pub(crate) fn last_index(
        &self,
        child: NodeId,
        cache: &mut NthIndexCache,
    ) -> Option<(NodeId, LastIndex)> {
        let links = self.links(child)?;
        let parent = links.parent?;
        let flags = self.selector_flags_of(parent);
        if !flags.contains(ElementSelectorFlags::HAS_SLOW_SELECTOR_NTH) {
            return None;
        }
        let mut later = successors(links.next_sibling, |&id| self.next_node(id));
        if later.any(|id| self.element(id).is_some()) {
            return None;
        }
        let element = WaveNode::new(child).opaque();
        let [index, of_type] = [false, true].map(|is_of_type| {
            let cache = cache.get::<SelectorImpl>(is_of_type, false, &[]);
            cache.lookup(element)
        });
        index.or(of_type)?;
        let last = LastIndex {
            node: child,
            child: index,
            of_type,
        };
        Some((parent, last))
    }

    pub(crate) fn note_last_indexes(&mut self, indexes: Vec<(NodeId, LastIndex)>) {
        if !indexes.is_empty() {
            self.rare_doc_mut().last_indexes.extend(indexes);
        }
    }

    pub(crate) fn forget_last_index(&mut self, parent: NodeId) {
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.last_indexes.remove(&parent);
        }
    }

    fn first_child_of(&self, parent: NodeId) -> Option<NodeId> {
        self.links(parent)?.first_child()
    }

    fn elements_from(&self, start: Option<NodeId>) -> Vec<NodeId> {
        let nodes = successors(start, |&id| self.next_node(id));
        nodes.filter(|&id| self.element(id).is_some()).collect()
    }

    /// The first child that may have another index than before. With a single note this does not
    /// look at the children before it, which are nearly all of them for an append.
    fn first_moved(&self, parent: NodeId, change: &ChildListChange) -> Option<NodeId> {
        let first = self.first_child_of(parent);
        let parent_of = |id: NodeId| self.links(id)?.parent;
        let last_kept = match change.after[..] {
            [only] => Some(only).filter(|&id| parent_of(id) == Some(parent)),
            _ => {
                let noted: FxHashSet<NodeId> = change.after.iter().copied().collect();
                successors(first, |&id| self.next_node(id)).find(|id| noted.contains(id))
            }
        };
        last_kept.map_or(first, |id| self.next_node(id))
    }

    /// The elements that a selector counting from the end can tell apart now, or could before
    /// `inserted` others came. With `takes_later`, also those after them, for `:last-of-type ~ a`.
    fn elements_near_end(
        &self,
        parent: NodeId,
        reach: EndReach,
        inserted: u32,
        takes_later: bool,
    ) -> Vec<NodeId> {
        let limit = |reach: u32| match reach {
            0 => 0,
            _ => reach.saturating_add(inserted),
        };
        let (child_limit, type_limit) = (limit(reach.child), limit(reach.of_type));
        let mut near = Vec::new();
        let mut types: FxHashMap<TypeKey, u32> = FxHashMap::default();
        let mut from_end = 0u32;
        for id in successors(self.last_child(parent), |&id| self.prev_sibling(id)) {
            if self.element(id).is_none() {
                continue;
            }
            from_end += 1;
            let is_near_type = type_limit > 0 && self.count_type(&mut types, id) <= type_limit;
            if from_end <= child_limit || is_near_type {
                near.push(id);
            } else if type_limit == 0 {
                break;
            }
        }
        match near.last() {
            Some(&first) if takes_later => self.elements_from(Some(first)),
            _ => near,
        }
    }

    /// Count `node` among those of its type and return how many there are now. Two names that only
    /// differ in case count apart, which can only put more elements close to the end.
    fn count_type(&self, types: &mut FxHashMap<TypeKey, u32>, node: NodeId) -> u32 {
        let Some(a) = self.element(node) else {
            return 1;
        };
        let key = (
            a.ns(),
            self.tag_name(a).clone(),
            a.custom_namespace().cloned(),
        );
        let count = types.entry(key).or_insert(0);
        *count += 1;
        *count
    }

    /// Keyframes keep what `sibling-count()` and `sibling-index()` were when the animation began.
    /// Without its styles, an element starts over and reads them again.
    fn restart_counting_animations(&mut self, parent: NodeId) {
        if !self.is_in_document(parent) {
            return;
        }
        for id in self.elements_from(self.first_child_of(parent)) {
            let Some(wrapper) = self.stylo_data(id) else {
                continue;
            };
            let mut data = wrapper.borrow_mut();
            let primary = data.styles.get_primary();
            if !primary.is_some_and(|style| style.get_ui().specifies_animations()) {
                continue;
            }
            data.styles = style::data::ElementStyles::default();
            drop(data);
            self.apply_restyle_hint(id, RestyleHint::restyle_subtree());
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod count_type_tests;
