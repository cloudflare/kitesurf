// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes for some children of a block that has its box already. Counters, quotes and first letters
//! can depend on the page in front of them, so the caller has to look out for those.

use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_text::fonts::FontRegistry;

use super::{list_attrs, Builder};
use crate::box_tree::{BoxKind, BoxTree};
use crate::BoxId;

pub(crate) struct NewChildren {
    pub(crate) boxes: Vec<BoxId>,
    pub(crate) has_loose_items: bool, // List items that count for a list around the block.
    pub(crate) has_loose_numbers: bool,
    pub(crate) reads_outside: bool, // A counter or a quote depends on the page in front of them.
}

/// The number in front of the first item of a list. `None` if the list counts down, because each
/// number then follows from how many items there are.
pub(crate) fn number_before_first(doc: &Document, list: NodeId) -> Option<i32> {
    let is_ol = doc
        .element(list)
        .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "ol");
    if !is_ol {
        return Some(0);
    }
    let (start, reversed) = list_attrs(doc, list);
    if reversed {
        return None;
    }
    Some(start.unwrap_or(1).saturating_sub(1))
}

/// Build the children `nodes` of a block that also has children of block level next to them, and
/// do not link them yet. Their items go on in `list` from the number with it.
pub(crate) fn build_children(
    tree: &mut BoxTree,
    doc: &Document,
    fonts: Option<&FontRegistry>,
    block: BoxId,
    nodes: &[NodeId],
    list: Option<(NodeId, i32)>,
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
    if let Some((list, number)) = list {
        builder.ordinals.go_on_in(list, number);
    }
    for &node in nodes {
        builder.build_node(node, block.style_id, BoxKind::Block);
    }
    let children = std::mem::take(&mut builder.child_stack);
    let children = builder.wrap_orphan_table_children(children, block.style_id, block.kind);
    let boxes = builder.wrap_runs(children, block.style_id, true);
    let new = NewChildren {
        boxes,
        has_loose_items: builder.has_loose_items,
        has_loose_numbers: builder.has_loose_numbers,
        reads_outside: builder.reads_outside,
    };
    *tree = builder.tree;
    tree.clear_computed_style_cache();
    tree.share_styles(first_box, first_style);
    Some(new)
}
