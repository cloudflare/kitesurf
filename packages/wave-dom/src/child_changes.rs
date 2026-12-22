// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where lists of children changed since the last layout. Damage alone would only say that some
//! boxes of the page are not right any more, and all of them would have to be built again.

use crate::{Damage, Document, NodeId};

/// A script that changes more places than this at once mostly fills a page.
/// Building all of its boxes is not much more work then.
const MAX_CHANGES: usize = 64;

/// What new children need besides styles. They can have any boxes, count for a list, or go into a
/// slot.
const NEW_BOXES: Damage = Damage::CONSTRUCT_BOX
    .union(Damage::LAYOUT)
    .union(Damage::PAINT)
    .union(Damage::COUNTERS)
    .union(Damage::SLOTS);

/// A place in the list of children of `parent`. A child that is not there any more left the gap
/// beside the one that is named, which can itself be gone or elsewhere by now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChildChange {
    pub parent: NodeId,
    pub place: ChildPlace,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChildPlace {
    New(NodeId),
    After(NodeId),
    Before(NodeId),
}

impl ChildPlace {
    pub fn node(self) -> NodeId {
        match self {
            Self::New(node) | Self::After(node) | Self::Before(node) => node,
        }
    }
}

/// The changes in the order in which they were made. There can be several for one place, and some
/// are out of date once a later one moved the child again.
#[derive(Clone, Debug, Default)]
pub struct ChildChanges(Vec<ChildChange>);

impl ChildChanges {
    fn note(&mut self, change: ChildChange) -> bool {
        if !self.0.contains(&change) {
            if self.0.len() == MAX_CHANGES {
                return false;
            }
            self.0.push(change);
        }
        true
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Document {
    /// The changed lists of children, if new boxes for those are all that the last layout lacks.
    /// Everything else that asks for boxes does not say for which ones.
    pub fn child_changes(&self) -> Option<&[ChildChange]> {
        let changes = &self.rare_doc.as_deref()?.child_changes;
        let asks_for_all = [Damage::CONSTRUCT_BOX, Damage::COUNTERS, Damage::SLOTS];
        let is_known = !self.has_emptied_element()
            && !asks_for_all
                .into_iter()
                .any(|damage| self.damage.contains(damage));
        (!changes.is_empty() && is_known).then_some(changes.0.as_slice())
    }

    /// Take the changes out while something else uses the damage, which counts them as well. They
    /// have to come back afterwards.
    pub fn hold_child_changes(&mut self) -> ChildChanges {
        let rare = self.rare_doc.as_deref_mut();
        rare.map(|rare| std::mem::take(&mut rare.child_changes))
            .unwrap_or_default()
    }

    pub fn put_back_child_changes(&mut self, changes: ChildChanges) {
        if !changes.is_empty() {
            self.rare_doc_mut().child_changes = changes;
        }
    }

    pub(crate) fn damage_with_child_changes(&self) -> Damage {
        let rare = self.rare_doc.as_deref();
        let has_changes = rare.is_some_and(|rare| !rare.child_changes.is_empty());
        if has_changes {
            self.damage.union(NEW_BOXES)
        } else {
            self.damage
        }
    }

    /// Put back the changes that a restyle has seen. If it found out that other elements need new
    /// boxes too, there is no use in knowing where some of them go.
    pub(crate) fn settle_child_changes(&mut self, changes: ChildChanges, needs_others: bool) {
        if changes.is_empty() {
            return;
        }
        if needs_others {
            self.damage.insert(NEW_BOXES);
        } else {
            self.put_back_child_changes(changes);
        }
    }

    pub(crate) fn note_new_child(&mut self, parent: NodeId, child: NodeId) {
        self.note_child_change(parent, Some(ChildPlace::New(child)));
    }

    /// Where `child` is among its siblings, to name the gap once it is gone. An only child has no
    /// neighbor that could name it.
    pub(crate) fn gap_of_child(&self, child: NodeId) -> Option<ChildPlace> {
        let after = self.prev_sibling(child).map(ChildPlace::After);
        let next = || self.links(child)?.next_sibling;
        after.or_else(|| next().map(ChildPlace::Before))
    }

    /// Damage what the page shows of the children of `parent`. Without a place, the list is empty
    /// now, and then the element itself can get another box.
    pub(crate) fn note_child_change(&mut self, parent: NodeId, place: Option<ChildPlace>) {
        if !self.is_in_document(parent) {
            self.damage.insert(Damage::TEXT);
            return;
        }
        let change = place.map(|place| ChildChange { parent, place });
        let is_noted = !self.has_emptied_element()
            && change.is_some_and(|change| self.rare_doc_mut().child_changes.note(change));
        if is_noted {
            self.damage.insert(Damage::TEXT);
        } else {
            self.mark_preserve_damage();
            self.damage.insert(Damage::ALL);
        }
    }
}

#[cfg(test)]
mod tests;
