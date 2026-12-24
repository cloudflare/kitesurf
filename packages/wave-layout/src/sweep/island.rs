// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sizes and effects of what the sweep does not lay out itself. A live leaf is laid out with its
//! stored constraint space; the probe's old layout is only compared with, after the sweep.

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

use super::flow::Strut;
use crate::box_tree::BoxTree;
use crate::fragment::FragmentTree;
use crate::geometry::PhysicalRect;
use crate::BoxId;
use crate::FragmentId;

/// Why something is an island. The last field is the condition that refused, when the reason is
/// one of the kinds that a style property decides.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Reason {
    /// Lines with something in them that the sweep does not handle: a first letter or line, an
    /// override of the text direction, or a list marker that may move them.
    Lines,
    /// Lines with text from `::before` or `::after`.
    Generated,
    /// Lines with an image, a control, an inline block and the like.
    Atomic(&'static str),
    /// Lines with an out-of-flow box.
    Positioned,
    /// Lines with floats in them or beside them.
    Floated,
    /// A table, flex box, grid, replaced element and the like.
    Block(&'static str),
    Float,
    /// The place of a block that clears or avoids a float.
    BesideFloat,
    /// The marker of a list item may move the first line.
    Marker,
    /// A block left to the old engine, with the caller that cut it.
    Cut(&'static str),
    /// A block beside a float whose band depends on its final height.
    BandHeight,
    /// A float in the middle of the text of a line.
    FloatInText,
    /// Lines beside a block inside an inline element.
    Split,
}

impl Reason {
    /// The name of the reason, with the condition that refused behind a colon.
    pub(super) fn key(self) -> String {
        let base = match self {
            Reason::Lines => "lines",
            Reason::Generated => "generated",
            Reason::Atomic(_) => "atomic",
            Reason::Positioned => "positioned",
            Reason::Floated => "floated",
            Reason::Block(_) => "blocks",
            Reason::Float => "floats",
            Reason::BesideFloat => "besideFloat",
            Reason::Marker => "marker",
            Reason::Cut(_) => "cut",
            Reason::BandHeight => "bandHeight",
            Reason::FloatInText => "floatInText",
            Reason::Split => "split",
        };
        match self {
            Reason::Atomic(condition) | Reason::Block(condition) | Reason::Cut(condition) => {
                format!("{base}:{condition}")
            }
            _ => base.to_string(),
        }
    }
}

/// A box as the old engine laid it out, not rounded and relative to its parent.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Island {
    pub(super) rect: PhysicalRect,
    pub(super) margin_top: f32,
    pub(super) margin_bottom: f32,
    /// The margins that collapsed through the box: all of them, and without its own end margin.
    pub(super) through: Option<(Strut, Strut)>,
    pub(super) first_baseline: f32,
    pub(super) last_baseline: f32,
}

/// The box tree and the node to box lookup of the page the sweep lays out.
#[derive(Clone, Copy)]
pub(super) struct OldLayout<'a> {
    pub(super) boxes: &'a BoxTree,
    pub(super) box_ids: &'a FxHashMap<NodeId, BoxId>,
}

impl OldLayout<'_> {
    pub(super) fn box_id(&self, node: NodeId) -> Option<BoxId> {
        self.box_ids.get(&node).copied()
    }
}

/// The first box of each node, in document order.
pub(super) fn node_boxes(boxes: &BoxTree) -> FxHashMap<NodeId, BoxId> {
    let mut map = FxHashMap::default();
    let Some(root) = boxes.root() else {
        return map;
    };
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(node) = boxes.get(id) else {
            continue;
        };
        if let Some(node_id) = node.node_id {
            map.entry(node_id).or_insert(id);
        }
        let mut kids: Vec<BoxId> = boxes.children(id).collect();
        kids.reverse();
        stack.extend(kids);
    }
    map
}

impl Island {
    pub(super) fn from_fragment(tree: &FragmentTree, id: FragmentId) -> Option<Self> {
        let fragment = tree.get(id)?;
        let margin = fragment.margin(tree);
        let all = tree.collapsed_margin(id);
        let before_end = tree.collapsed_margin_before_end(id);
        Some(Island {
            rect: fragment.border_rect,
            margin_top: margin.top,
            margin_bottom: margin.bottom,
            through: (!all.is_empty()).then(|| (Strut::from(all), Strut::from(before_end))),
            first_baseline: fragment.first_baseline().unwrap_or(f32::NAN),
            last_baseline: fragment.last_baseline().unwrap_or(f32::NAN),
        })
    }
}

/// The box tree of the page, and how many live leaves the sweep has asked for.
pub(super) struct Islands<'a> {
    pub(super) layout: OldLayout<'a>,
    pub(super) used: usize,
}

impl<'a> Islands<'a> {
    pub(super) fn new(layout: OldLayout<'a>) -> Self {
        Self { layout, used: 0 }
    }
}
