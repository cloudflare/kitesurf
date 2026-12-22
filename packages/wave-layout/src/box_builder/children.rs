// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes for some children of a block that has its box already. Numbers, quotes and first letters
//! would depend on the page in front of them, so the caller has to look out for those.

use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_text::fonts::FontRegistry;

use super::Builder;
use crate::box_tree::{BoxKind, BoxTree};
use crate::BoxId;

pub(crate) struct NewChildren {
    pub(crate) boxes: Vec<BoxId>,
    pub(crate) has_loose_items: bool, // List items that count for a list around the block.
    pub(crate) has_loose_numbers: bool,
}

/// Build the children `nodes` of a block that also has children of block level next to them. The
/// new boxes are not linked to it yet.
pub(crate) fn build_children(
    tree: &mut BoxTree,
    doc: &Document,
    fonts: Option<&FontRegistry>,
    block: BoxId,
    nodes: &[NodeId],
) -> Option<NewChildren> {
    let block = *tree.get(block)?;
    let (first_box, first_style) = (tree.box_slots(), tree.style_count());
    // Another style can have the address of one that is gone by now, and a box would get the old
    // one for it.
    tree.clear_computed_style_cache();
    let mut builder = Builder::new(doc, fonts, std::mem::take(tree));
    let parent = |&node: &NodeId| flat_parent(doc, node);
    let around = std::iter::successors(block.node_id, parent);
    builder.depth = around.filter(|&node| doc.element(node).is_some()).count();
    for &node in nodes {
        builder.build_node(node, block.style_id, BoxKind::Block, false);
    }
    let children = std::mem::take(&mut builder.child_stack);
    let children = builder.wrap_orphan_table_children(children, block.style_id, block.kind);
    let boxes = builder.wrap_runs(children, block.style_id, true);
    let has_loose_items = builder.has_loose_items;
    let has_loose_numbers = builder.has_loose_numbers;
    *tree = builder.tree;
    tree.share_styles(first_box, first_style);
    Some(NewChildren {
        boxes,
        has_loose_items,
        has_loose_numbers,
    })
}
