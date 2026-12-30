// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where lists of children changed since the last layout. Damage alone would only say that some
//! boxes of the page are not right any more, and all of them would have to be built again.

use sand::computed::DisplayMode;
use smallvec::SmallVec;

use crate::sand_damage::display_is_none;
use crate::{Damage, Document, NodeId, NodeKind};

/// A script that changes more places than this at once mostly fills a page.
/// Building all of its boxes is not much more work then.
const MAX_CHANGES: usize = 64;
/// How many emptied child lists one pass names before it stops keeping them.
const MAX_EMPTIED: usize = 8;

/// What new children need besides styles. They can have any boxes, count for a list, or go into a
/// slot.
const NEW_BOXES: Damage = Damage::CONSTRUCT_BOX
    .union(Damage::LAYOUT)
    .union(Damage::PAINT)
    .union(Damage::COUNTERS)
    .union(Damage::SLOTS);

/// A place in the list of children of `parent`. A run of consecutive new siblings names its
/// endpoints, and a removed child leaves a gap beside a neighbor that stays.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChildChange {
    pub parent: NodeId,
    pub place: ChildPlace,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChildPlace {
    New { first: NodeId, last: NodeId },
    After(NodeId),
    Before(NodeId),
}

impl ChildPlace {
    pub fn first(self) -> NodeId {
        match self {
            Self::New { first, .. } | Self::After(first) | Self::Before(first) => first,
        }
    }
}

/// A child about to leave its parent, with the siblings that immediately surrounded it.
/// Saved before unlinking so existing runs and gaps can shrink onto a staying neighbor.
#[derive(Clone, Copy)]
pub(crate) struct RemovedChild {
    pub(crate) child: NodeId,
    pub(crate) prev: Option<NodeId>,
    pub(crate) next: Option<NodeId>,
}

/// The changes in the order in which they were made. There can be several for one place, and some
/// are out of date once a later one moved the child again.
#[derive(Clone, Debug, Default)]
pub struct ChildChanges {
    changes: Vec<ChildChange>,
    /// A removed child that made boxes leaves boxes to drop.
    removed_boxes: bool,
    /// The elements whose child list became empty, which have no place to name.
    emptied: SmallVec<[NodeId; 8]>,
    /// More lists became empty than `emptied` can name.
    emptied_overflow: bool,
}

impl ChildChanges {
    fn note(&mut self, change: ChildChange, removed_boxes: bool) -> bool {
        self.removed_boxes |= removed_boxes;
        if !self.changes.contains(&change) {
            if self.changes.len() == MAX_CHANGES {
                return false;
            }
            self.changes.push(change);
        }
        true
    }

    fn note_new(&mut self, parent: NodeId, child: NodeId, prev: Option<NodeId>) -> bool {
        let extended = prev.and_then(|prev| {
            self.changes
                .iter_mut()
                .rev()
                .find_map(|change| match change {
                    ChildChange {
                        parent: p,
                        place: ChildPlace::New { last, .. },
                    } if *p == parent && *last == prev => Some(last),
                    _ => None,
                })
        });
        if let Some(last) = extended {
            *last = child;
            return true;
        }
        let place = ChildPlace::New {
            first: child,
            last: child,
        };
        self.note(ChildChange { parent, place }, false)
    }

    /// Shrink or drop entries on `parent` that name `removed.child`, and move any gap anchored on
    /// it onto `gap`. Returns whether an existing gap entry was reused in place.
    fn shrink_removed(
        &mut self,
        parent: NodeId,
        removed: RemovedChild,
        gap: Option<ChildPlace>,
    ) -> bool {
        let mut reused_gap = false;
        let mut write = 0;
        for read in 0..self.changes.len() {
            let mut change = self.changes[read];
            if change.parent != parent {
                self.changes[write] = change;
                write += 1;
                continue;
            }
            let keep = match &mut change.place {
                ChildPlace::New { first, last }
                    if *first == removed.child && *last == removed.child =>
                {
                    false
                }
                ChildPlace::New { first, .. } if *first == removed.child => match removed.next {
                    Some(next) => {
                        *first = next;
                        true
                    }
                    None => false,
                },
                ChildPlace::New { last, .. } if *last == removed.child => match removed.prev {
                    Some(prev) => {
                        *last = prev;
                        true
                    }
                    None => false,
                },
                ChildPlace::After(node) | ChildPlace::Before(node) if *node == removed.child => {
                    match gap {
                        Some(place) => {
                            change.place = place;
                            reused_gap = true;
                            true
                        }
                        None => false,
                    }
                }
                _ => true,
            };
            if keep && !self.changes[..write].contains(&change) {
                self.changes[write] = change;
                write += 1;
            }
        }
        self.changes.truncate(write);
        reused_gap
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.emptied.is_empty() && !self.emptied_overflow
    }

    fn note_emptied(&mut self, parent: NodeId) {
        if self.emptied.contains(&parent) {
            return;
        }
        if self.emptied.len() == MAX_EMPTIED {
            self.emptied_overflow = true;
            return;
        }
        self.emptied.push(parent);
    }

    /// Whether the new or removed children of these changes can make a box.
    fn makes_boxes(&self, doc: &Document) -> bool {
        if self.removed_boxes {
            return true;
        }
        let mut parents: Vec<(NodeId, bool)> = Vec::new();
        self.changes.iter().any(|change| match change.place {
            ChildPlace::New { first, last } => {
                let hidden = parents
                    .iter()
                    .find(|(parent, _)| *parent == change.parent)
                    .map(|(_, hidden)| *hidden)
                    .unwrap_or_else(|| {
                        let hidden = is_hidden(doc, change.parent);
                        parents.push((change.parent, hidden));
                        hidden
                    });
                !hidden && Self::run_makes_box(doc, first, last)
            }
            _ => false,
        })
    }

    /// Whether any node in `first..=last` can make a box, or `true` if `last` is unreachable so
    /// the caller falls back safely.
    fn run_makes_box(doc: &Document, first: NodeId, last: NodeId) -> bool {
        let mut current = Some(first);
        while let Some(node) = current {
            if makes_box_itself(doc, node) {
                return true;
            }
            if node == last {
                return false;
            }
            current = doc.links(node).and_then(|links| links.next_sibling);
        }
        true
    }
}

/// Whether `node` or an ancestor has a computed display of none.
fn is_hidden(doc: &Document, node: NodeId) -> bool {
    let mut current = Some(node);
    while let Some(id) = current {
        if let Some(style) = doc.style_id(id) {
            let styles = doc.styles();
            if display_is_none(&styles.pool, style) {
                return true;
            }
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    false
}

/// Whether `node` itself makes a box: an element with a computed display other than none, or
/// non-empty text. An element without a style counts as making one.
fn makes_box_itself(doc: &Document, node: NodeId) -> bool {
    let Some(links) = doc.links(node) else {
        return false;
    };
    match links.kind {
        NodeKind::Element => doc
            .style_id(node)
            .map(|style| {
                let styles = doc.styles();
                !display_is_none(&styles.pool, style)
            })
            .unwrap_or(true),
        NodeKind::Text => doc.text(node).is_some_and(|text| !text.is_empty()),
        _ => false,
    }
}

fn display_is_contents(doc: &Document, node: NodeId) -> Option<bool> {
    let style = doc.style_id(node)?;
    let styles = doc.styles();
    Some(styles.pool.get(style).display == DisplayMode::Contents)
}

/// Whether `node` makes a box: it is not hidden and makes one itself.
fn node_makes_boxes(doc: &Document, node: NodeId) -> bool {
    !is_hidden(doc, node) && makes_box_itself(doc, node)
}

impl Document {
    /// The changed lists of children, if new boxes for those are all that the last layout lacks.
    /// Everything else that asks for boxes does not say for which ones.
    pub fn child_changes(&self) -> Option<&[ChildChange]> {
        let changes = &self.rare_doc.as_deref()?.child_changes;
        let asks_for_all = [Damage::CONSTRUCT_BOX, Damage::COUNTERS, Damage::SLOTS];
        let is_known = !self.has_emptied_element()
            && !changes.emptied_overflow
            && changes.emptied.is_empty()
            && !asks_for_all
                .into_iter()
                .any(|damage| self.damage.contains(damage));
        (!changes.is_empty() && is_known).then_some(changes.changes.as_slice())
    }

    /// The damage stored before style resolution, without what emptied elements add.
    pub fn raw_damage(&self) -> Damage {
        self.damage
    }

    /// Whether the changed child lists of this pass can make or drop a box.
    pub fn child_changes_make_boxes(&self) -> bool {
        let Some(rare) = self.rare_doc.as_deref() else {
            return false;
        };
        rare.child_changes.makes_boxes(self)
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

    pub(crate) fn node_makes_boxes(&self, node: NodeId) -> bool {
        node_makes_boxes(self, node)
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
        if !self.is_in_document(parent) {
            self.damage.insert(Damage::TEXT);
            return;
        }
        let prev = self.prev_sibling(child);
        let is_noted = !self.has_emptied_element()
            && self
                .rare_doc_mut()
                .child_changes
                .note_new(parent, child, prev);
        if is_noted {
            self.damage.insert(Damage::TEXT);
        } else {
            self.mark_preserve_damage();
            self.damage.insert(Damage::ALL);
        }
    }

    /// Note that the box of `parent` has to be built again because its text changed between
    /// nothing that makes a box and something that does. Returns false where all boxes must be
    /// built again.
    pub(crate) fn note_text_change(&mut self, parent: NodeId) -> bool {
        if !self.is_in_document(parent) || self.has_emptied_element() {
            return false;
        }
        if !self.can_rebuild_text_parent(parent) {
            return false;
        }
        let Some(grandparent) = self.links(parent).and_then(|links| links.parent) else {
            return false;
        };
        let prev = self.prev_sibling(parent);
        let is_noted = self
            .rare_doc_mut()
            .child_changes
            .note_new(grandparent, parent, prev);
        if is_noted {
            self.damage.insert(Damage::TEXT);
        }
        is_noted
    }

    /// Whether the box of `parent` can be built again on its own in the list of its parent.
    fn can_rebuild_text_parent(&self, parent: NodeId) -> bool {
        let Some(element) = self.element(parent) else {
            return false;
        };
        let name: &str = self.tag_name(element);
        if matches!(name, "html" | "body" | "slot") {
            return false;
        }
        display_is_contents(self, parent) != Some(true)
    }

    pub(crate) fn removed_child(&self, child: NodeId) -> RemovedChild {
        RemovedChild {
            child,
            prev: self.prev_sibling(child),
            next: self.links(child).and_then(|links| links.next_sibling),
        }
    }

    pub(crate) fn note_removed_child(
        &mut self,
        parent: NodeId,
        removed: RemovedChild,
        removed_boxes: bool,
    ) {
        let gap = removed
            .prev
            .map(ChildPlace::After)
            .or_else(|| removed.next.map(ChildPlace::Before));
        let reused_gap = self
            .rare_doc
            .as_deref_mut()
            .is_some_and(|rare| rare.child_changes.shrink_removed(parent, removed, gap));
        if reused_gap && self.is_in_document(parent) && !self.has_emptied_element() {
            self.rare_doc_mut().child_changes.removed_boxes |= removed_boxes;
            self.damage.insert(Damage::TEXT);
            return;
        }
        self.note_child_change(parent, gap, removed_boxes);
    }

    /// Damage what the page shows of the children of `parent`. Without a place, the list is empty
    /// now, and then the element itself can get another box.
    pub(crate) fn note_child_change(
        &mut self,
        parent: NodeId,
        place: Option<ChildPlace>,
        removed_boxes: bool,
    ) {
        if place.is_none() {
            if let Some(rare) = self.rare_doc.as_deref_mut() {
                rare.child_changes
                    .changes
                    .retain(|change| change.parent != parent);
            }
        }
        if !self.is_in_document(parent) {
            self.damage.insert(Damage::TEXT);
            return;
        }
        let Some(change) = place.map(|place| ChildChange { parent, place }) else {
            self.rare_doc_mut().child_changes.note_emptied(parent);
            self.mark_preserve_damage();
            return;
        };
        let is_noted = !self.has_emptied_element()
            && self
                .rare_doc_mut()
                .child_changes
                .note(change, removed_boxes);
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
