//! Split-inline bookkeeping accessors on the box tree.

use wave_dom::NodeId;

use crate::BoxId;
use super::BoxTree;

impl BoxTree {
    /// Record that `id` holds block children of the inline element `node`.
    pub(crate) fn set_split_block(&mut self, id: BoxId, node: NodeId) {
        self.split_blocks.insert(id, node);
        self.split_nodes.entry(node).or_insert(id);
        self.split_node_bits.insert(node.index());
    }

    /// The inline element whose block children `id` holds.
    #[inline]
    pub fn split_block_node(&self, id: BoxId) -> Option<NodeId> {
        if self.split_blocks.is_empty() {
            return None;
        }
        self.split_blocks.get(&id).copied()
    }

    /// Whether blocks inside the inline element `node` split it.
    #[inline]
    pub fn is_split_inline(&self, node: NodeId) -> bool {
        self.split_node_bits.contains(node.index()) && self.split_nodes.contains_key(&node)
    }

    /// Whether blocks split any inline element.
    #[inline]
    pub fn has_split_inlines(&self) -> bool {
        !self.split_nodes.is_empty()
    }

    /// The box that holds every piece of the split inline element `node`.
    pub fn split_container(&self, node: NodeId) -> Option<BoxId> {
        self.get(*self.split_nodes.get(&node)?)?.parent
    }
}
