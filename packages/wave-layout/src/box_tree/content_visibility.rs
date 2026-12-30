//! Content-visibility `auto` state accessors on the box tree.

use rustc_hash::{FxHashMap, FxHashSet};
use wave_dom::NodeId;

use super::BoxTree;

impl BoxTree {
    /// Record an element whose computed `content-visibility` is `auto`.
    #[inline]
    pub(crate) fn record_auto_node(&mut self, node: NodeId) {
        self.auto_nodes.insert(node);
    }

    /// The elements whose computed `content-visibility` is `auto`.
    #[inline]
    pub fn auto_nodes(&self) -> &FxHashSet<NodeId> {
        &self.auto_nodes
    }

    /// Set the `auto` elements whose contents the box styles skip.
    #[inline]
    pub(crate) fn set_auto_skipped(&mut self, skipped: FxHashSet<NodeId>) {
        self.auto_skipped = skipped;
    }

    /// The `auto` elements whose contents the current box styles skip.
    #[inline]
    pub fn auto_skipped(&self) -> &FxHashSet<NodeId> {
        &self.auto_skipped
    }

    /// Whether the box of `node` skips its contents while it is off screen.
    #[inline]
    pub(crate) fn skips_auto(&self, node: NodeId) -> bool {
        self.auto_skipped.contains(&node)
    }

    /// Set the skipped `auto` elements whose children a geometry read materialized.
    #[inline]
    pub(crate) fn set_auto_materialized(&mut self, materialized: FxHashSet<NodeId>) {
        self.auto_materialized = materialized;
    }

    /// Whether the box of `node` builds no children because it skips its contents off screen.
    /// A box whose descendants a geometry read measured keeps its children, and still skips its
    /// contents for paint, hit testing and `innerText`.
    #[inline]
    pub(crate) fn skips_auto_children(&self, node: NodeId) -> bool {
        self.auto_skipped.contains(&node) && !self.auto_materialized.contains(&node)
    }

    /// The last rendered content size of an `auto` element.
    #[inline]
    pub(crate) fn auto_size(&self, node: NodeId) -> Option<(f32, f32)> {
        self.auto_sizes.get(&node).copied()
    }

    /// Set the remembered sizes that the next box styles may use.
    #[inline]
    pub(crate) fn set_auto_sizes(&mut self, sizes: FxHashMap<NodeId, (f32, f32)>) {
        self.auto_sizes = sizes;
    }

    /// Remember the content size of one rendered `auto` element.
    #[inline]
    pub(crate) fn set_auto_size(&mut self, node: NodeId, size: (f32, f32)) {
        self.auto_sizes.insert(node, size);
    }
}
