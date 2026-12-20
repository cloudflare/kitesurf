// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! DOM storage primitives for the Kitesurf engine.

pub mod arena;

use arena::ChunkedArena;
use std::mem::size_of;
use std::num::NonZeroU32;

const _: () = assert!(size_of::<NodeId>() == 4);
const _: () = assert!(size_of::<Option<NodeId>>() == 4);
const _: () = assert!(size_of::<TreeLinks>() <= 32);

/// Identifier of a node in a [`Document`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NodeId(NonZeroU32);

impl NodeId {
    /// Build an id from a zero-based arena index.
    pub fn from_index(index: u32) -> Option<Self> {
        index.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    /// Return the zero-based arena index.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }

    /// Return the raw non-zero identifier value.
    pub fn raw(self) -> u32 {
        self.0.get()
    }
}

/// Kind of node stored in a [`Document`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum NodeKind {
    #[default]
    Document,
    Element,
    Text,
    Comment,
    ShadowRoot,
    DocumentType,
}

/// Intrusive tree links and metadata stored for each node.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct TreeLinks {
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub kind: NodeKind,
    pub flags: u8,
    pub generation: u16,
}

impl TreeLinks {
    /// Create unlinked links for a node of `kind`.
    pub fn new(kind: NodeKind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }
}

/// Bit flags describing work invalidated by a DOM mutation.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Damage(u8);

impl Damage {
    pub const NONE: Self = Self(0);
    pub const STYLE: Self = Self(1 << 0);
    pub const CONSTRUCT_BOX: Self = Self(1 << 1);
    pub const LAYOUT: Self = Self(1 << 2);
    pub const PAINT: Self = Self(1 << 3);
    pub const COUNTERS: Self = Self(1 << 4);
    pub const SLOTS: Self = Self(1 << 5);
    pub const ALL: Self = Self(
        Self::STYLE.0
            | Self::CONSTRUCT_BOX.0
            | Self::LAYOUT.0
            | Self::PAINT.0
            | Self::COUNTERS.0
            | Self::SLOTS.0,
    );

    /// Whether no damage flags are set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every flag in `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Add the flags in `other`.
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Remove the flags in `other`.
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Return the union of two damage sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Remove all flags.
    pub fn clear(&mut self) {
        self.0 = 0;
    }
}

/// Arena-backed DOM tree with pending damage state.
#[derive(Debug)]
pub struct Document {
    arena: ChunkedArena<TreeLinks>,
    root: NodeId,
    damage: Damage,
}

impl Document {
    /// Create a document containing only its root node.
    pub fn new() -> Self {
        let mut arena = ChunkedArena::new();
        let root_index = arena.alloc(TreeLinks::new(NodeKind::Document));
        let root = NodeId::from_index(root_index).expect("arena index maps to a node id");
        Self {
            arena,
            root,
            damage: Damage::NONE,
        }
    }

    /// Return the document root id.
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Allocate an unlinked node of `kind`.
    pub fn create_node(&mut self, kind: NodeKind) -> NodeId {
        let index = self.arena.alloc(TreeLinks::new(kind));
        NodeId::from_index(index).expect("arena index maps to a node id")
    }

    /// Append `child` as the last child of `parent`.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if parent == child || child == self.root || self.is_ancestor(child, parent) {
            return;
        }
        if self.arena.get(parent.index()).is_none() || self.arena.get(child.index()).is_none() {
            return;
        }
        self.detach(child);
        let Some(parent_links) = self.arena.get(parent.index()).copied() else {
            return;
        };
        let previous_last = parent_links.last_child;
        if let Some(last_id) = previous_last {
            if let Some(last) = self.arena.get_mut(last_id.index()) {
                last.next_sibling = Some(child);
            }
        }
        if let Some(child_links) = self.arena.get_mut(child.index()) {
            child_links.parent = Some(parent);
            child_links.prev_sibling = previous_last;
            child_links.next_sibling = None;
        }
        if let Some(parent_links) = self.arena.get_mut(parent.index()) {
            parent_links.last_child = Some(child);
            if parent_links.first_child.is_none() {
                parent_links.first_child = Some(child);
            }
        }
    }

    /// Remove `node` and its subtree from the tree and arena.
    pub fn remove_node(&mut self, node: NodeId) {
        if node == self.root {
            return;
        }
        self.detach(node);
        self.free_subtree(node);
    }

    /// Borrow the links of `node` when it is still allocated.
    pub fn links(&self, node: NodeId) -> Option<&TreeLinks> {
        self.arena.get(node.index())
    }

    /// Return the pending damage flags.
    pub fn damage(&self) -> Damage {
        self.damage
    }

    /// Add pending damage flags.
    pub fn mark_damage(&mut self, damage: Damage) {
        self.damage.insert(damage);
    }

    /// Clear and return the pending damage flags.
    pub fn take_damage(&mut self) -> Damage {
        std::mem::take(&mut self.damage)
    }

    /// Release transient scratch storage.
    pub fn release_scratch(&mut self) {}

    fn detach(&mut self, node: NodeId) {
        let Some(links) = self.arena.get(node.index()).copied() else {
            return;
        };
        let Some(parent_id) = links.parent else {
            return;
        };
        if let Some(parent) = self.arena.get_mut(parent_id.index()) {
            if parent.first_child == Some(node) {
                parent.first_child = links.next_sibling;
            }
            if parent.last_child == Some(node) {
                parent.last_child = links.prev_sibling;
            }
        }
        if let Some(prev_id) = links.prev_sibling {
            if let Some(prev) = self.arena.get_mut(prev_id.index()) {
                prev.next_sibling = links.next_sibling;
            }
        }
        if let Some(next_id) = links.next_sibling {
            if let Some(next) = self.arena.get_mut(next_id.index()) {
                next.prev_sibling = links.prev_sibling;
            }
        }
        if let Some(node_links) = self.arena.get_mut(node.index()) {
            node_links.parent = None;
            node_links.prev_sibling = None;
            node_links.next_sibling = None;
        }
    }

    fn is_ancestor(&self, ancestor: NodeId, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if id == ancestor {
                return true;
            }
            current = self.arena.get(id.index()).and_then(|links| links.parent);
        }
        false
    }

    fn free_subtree(&mut self, root: NodeId) {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let Some(links) = self.arena.get(node.index()).copied() else {
                continue;
            };
            let mut child = links.first_child;
            while let Some(child_id) = child {
                stack.push(child_id);
                child = self
                    .arena
                    .get(child_id.index())
                    .and_then(|links| links.next_sibling);
            }
            self.arena.free(node.index());
        }
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{Damage, Document, NodeId, NodeKind, TreeLinks};
    use std::mem::size_of;

    #[test]
    fn size_budgets_hold() {
        assert_eq!(size_of::<NodeId>(), 4);
        assert_eq!(size_of::<Option<NodeId>>(), 4);
        assert!(size_of::<TreeLinks>() <= 32);
    }

    #[test]
    fn node_id_round_trips_indices() {
        let zero = NodeId::from_index(0).expect("zero index maps to a node id");
        assert_eq!(zero.index(), 0);
        assert_eq!(zero.raw(), 1);
        let id = NodeId::from_index(41).expect("index maps to a node id");
        assert_eq!(id.index(), 41);
        assert_eq!(id.raw(), 42);
        assert!(NodeId::from_index(u32::MAX).is_none());
    }

    #[test]
    fn damage_union_and_take() {
        let mut doc = Document::new();
        assert!(doc.damage().is_empty());
        doc.mark_damage(Damage::STYLE);
        doc.mark_damage(Damage::PAINT);
        let damage = doc.take_damage();
        assert!(damage.contains(Damage::STYLE));
        assert!(damage.contains(Damage::PAINT));
        assert_eq!(damage, Damage::STYLE.union(Damage::PAINT));
        assert!(doc.damage().is_empty());
        assert!(doc.take_damage().is_empty());
        let mut flags = Damage::NONE;
        flags.insert(Damage::ALL);
        assert!(flags.contains(Damage::SLOTS));
        flags.remove(Damage::SLOTS);
        assert!(!flags.contains(Damage::SLOTS));
        flags.clear();
        assert!(flags.is_empty());
    }

    #[test]
    fn tree_append_and_remove_keep_links_consistent() {
        let mut doc = Document::new();
        let root = doc.root();
        assert_eq!(
            doc.links(root).map(|links| links.kind),
            Some(NodeKind::Document)
        );
        let a = doc.create_node(NodeKind::Element);
        let b = doc.create_node(NodeKind::Text);
        let c = doc.create_node(NodeKind::Comment);
        doc.append_child(root, a);
        doc.append_child(root, b);
        doc.append_child(root, c);
        let root_links = doc.links(root).expect("root exists");
        assert_eq!(root_links.first_child, Some(a));
        assert_eq!(root_links.last_child, Some(c));
        assert_eq!(doc.links(a).and_then(|links| links.next_sibling), Some(b));
        assert_eq!(doc.links(b).and_then(|links| links.prev_sibling), Some(a));
        assert_eq!(doc.links(c).and_then(|links| links.prev_sibling), Some(b));
        doc.remove_node(b);
        let root_links = doc.links(root).expect("root exists");
        assert_eq!(root_links.first_child, Some(a));
        assert_eq!(root_links.last_child, Some(c));
        assert_eq!(doc.links(a).and_then(|links| links.next_sibling), Some(c));
        assert_eq!(doc.links(c).and_then(|links| links.prev_sibling), Some(a));
        assert!(doc.links(b).is_none());
        doc.remove_node(a);
        let root_links = doc.links(root).expect("root exists");
        assert_eq!(root_links.first_child, Some(c));
        assert_eq!(root_links.last_child, Some(c));
        assert_eq!(doc.links(c).and_then(|links| links.prev_sibling), None);
    }
}
