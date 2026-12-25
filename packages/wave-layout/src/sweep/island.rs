// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sizes and effects of what the sweep does not lay out itself. A live leaf is laid out with its
//! stored constraint space; the probe's old layout is only compared with, after the sweep.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::{Document, NodeId};

use super::dirty::Marks;
use super::flow::Strut;
use super::probe::NodeLookup;
use super::walk::Records;
use crate::box_tree::BoxTree;
use crate::context::{ConstraintSpace, OuterHeights};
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
    pub(super) box_ids: &'a NodeBoxes,
}

impl OldLayout<'_> {
    pub(super) fn box_id(&self, node: NodeId) -> Option<BoxId> {
        self.box_ids.get(node)
    }
}

/// The boxes from `root` down in document order, without a heap allocation per node.
pub(super) fn preorder<'a>(boxes: &'a BoxTree, root: BoxId) -> Preorder<'a> {
    let mut stack = SmallVec::new();
    stack.push(root);
    Preorder { boxes, stack, root }
}

pub(super) struct Preorder<'a> {
    boxes: &'a BoxTree,
    stack: SmallVec<[BoxId; 16]>,
    root: BoxId,
}

impl Iterator for Preorder<'_> {
    type Item = BoxId;

    fn next(&mut self) -> Option<BoxId> {
        let id = self.stack.pop()?;
        let Some(node) = self.boxes.get(id) else {
            return Some(id);
        };
        if id != self.root && node.parent.is_some() {
            if let Some(sibling) = node.next_sibling {
                self.stack.push(sibling);
            }
        }
        if let Some(child) = node.first_child {
            self.stack.push(child);
        }
        Some(id)
    }
}

/// What the box tree looked like when a `NodeBoxes` map was filled. A new tree, another style
/// epoch, other fonts or quirks, or a changed control metadata makes the map stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BoxIdentity {
    style_epoch: u32,
    font_generation: u32,
    quirky: bool,
    len: usize,
    root: Option<BoxId>,
}

impl BoxIdentity {
    pub(super) fn of(boxes: &BoxTree, doc: &Document, font_generation: u32) -> Self {
        Self {
            style_epoch: doc.style_epoch(),
            font_generation,
            quirky: doc.is_quirks_mode(),
            len: boxes.len(),
            root: boxes.root(),
        }
    }
}

/// The order of `slice`'s indices after a stable sort, so a sort moves `usize`s and shares one
/// instantiation of the algorithm for every element type.
pub(super) fn stable_order<T>(
    slice: &[T],
    compare: &mut dyn FnMut(&T, &T) -> std::cmp::Ordering,
) -> SmallVec<[usize; 16]> {
    let mut order: SmallVec<[usize; 16]> = SmallVec::with_capacity(slice.len());
    order.extend(0..slice.len());
    crate::sort::stable_by(&mut order, &mut |&a, &b| compare(&slice[a], &slice[b]));
    order
}

/// Reorder `slice` so that position `i` holds the element that was at `order[i]`.
/// `order` is turned into its inverse in place, marked with `!` so no scratch is allocated.
pub(super) fn apply_order<T>(slice: &mut [T], mut order: SmallVec<[usize; 16]>) {
    let n = order.len();
    for i in 0..n {
        if order[i] >= n {
            continue;
        }
        let (mut at, mut carry) = (i, order[i]);
        loop {
            let next = order[carry];
            order[carry] = !at;
            at = carry;
            carry = next;
            if at == i {
                break;
            }
        }
    }
    for i in 0..n {
        loop {
            let j = !order[i];
            if j == i {
                break;
            }
            slice.swap(i, j);
            order.swap(i, j);
        }
    }
}

/// The first box of each node, indexed by the node's arena index.
#[derive(Debug, Default)]
pub(super) struct NodeBoxes {
    slots: Vec<Option<BoxId>>,
}

impl NodeBoxes {
    /// Fill the map with the first box of each node, keeping the slot buffer.
    pub(super) fn refill(&mut self, boxes: &BoxTree) {
        self.slots.clear();
        self.slots.reserve_exact(boxes.len());
        let Some(root) = boxes.root() else {
            return;
        };
        for id in preorder(boxes, root) {
            if let Some(node_id) = boxes.get(id).and_then(|node| node.node_id) {
                self.insert_if_vacant(node_id, id);
            }
        }
    }

    pub(super) fn get(&self, node: NodeId) -> Option<BoxId> {
        self.slots.get(node.index() as usize).copied().flatten()
    }

    pub(super) fn clear(&mut self) {
        self.slots.clear();
    }

    /// Keep room for the box slots of a document with `nodes` live nodes.
    pub(super) fn reserve(&mut self, nodes: usize) {
        let room = nodes.saturating_sub(self.slots.len());
        self.slots.reserve_exact(room);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Fill the map with the nodes of one subtree, which keeps the rest of the map as it is.
    pub(super) fn insert_subtree(&mut self, boxes: &BoxTree, root: BoxId) {
        for id in preorder(boxes, root) {
            if let Some(node_id) = boxes.get(id).and_then(|node| node.node_id) {
                self.insert_if_vacant(node_id, id);
            }
        }
    }

    pub(super) fn insert_if_vacant(&mut self, node: NodeId, id: BoxId) {
        let slot = node.index() as usize;
        if let Some(entry) = self.slots.get_mut(slot) {
            if entry.is_none() {
                *entry = Some(id);
            }
            return;
        }
        let len = self.slots.len();
        if slot == len {
            self.slots.reserve_exact(1);
            self.slots.push(Some(id));
        } else if slot > len {
            self.slots.reserve_exact(slot + 1 - len);
            self.slots.resize(slot + 1, None);
            self.slots[slot] = Some(id);
        }
    }
}

/// The first box of each node, in document order.
pub(super) fn node_boxes(boxes: &BoxTree) -> NodeBoxes {
    let mut map = NodeBoxes::default();
    map.refill(boxes);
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

/// The document rows where old-engine islands keep their shaped lines.
#[derive(Clone, Copy, Debug)]
pub(super) struct KeepBand {
    band: (f32, f32),
    extent: Option<(f32, f32)>,
}

impl KeepBand {
    /// All rows stay shaped for print, PDF and when eviction is off.
    pub(super) fn new(
        disabled: bool,
        print_media: bool,
        viewport_height: f32,
        extent: Option<(f32, f32)>,
    ) -> Self {
        if disabled || print_media {
            return Self {
                band: (f32::NEG_INFINITY, f32::INFINITY),
                extent: None,
            };
        }
        let vh = viewport_height.max(1.0);
        Self {
            band: (-2.0 * vh, 3.0 * vh),
            extent,
        }
    }

    /// Put the band at `y`, the box's document block offset, so far lines can be evicted.
    pub(super) fn place(&self, space: &mut ConstraintSpace, y: f32) {
        space.keep_inline_band = self.band;
        space.keep_inline_extent = self.extent;
        space.abs_block_y = y;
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

/// The key of a live island layout: its box and the constraints that its layout reads.
pub(super) fn live_key(id: BoxId, space: &ConstraintSpace) -> (BoxId, u64) {
    let heights = if space.quirks_mode || space.writing_mode.is_vertical() {
        OuterHeights::All
    } else {
        OuterHeights::Percentages
    };
    (id, space.layout_cache_hash(heights))
}

/// Column islands split their lines into fresh ranges on every layout. Keep their compact
/// fragment subtrees so a later layout of an unchanged island copies one instead of laying it
/// out again.
#[derive(Debug, Default)]
pub(super) struct ColumnIslands {
    tree: FragmentTree,
    entries: FxHashMap<(NodeId, BoxId), CachedColumns>,
    seen: Vec<SeenColumns>,
    rebuild: bool,
}

#[derive(Debug)]
struct CachedColumns {
    root: FragmentId,
    space: ConstraintSpace,
}

#[derive(Debug)]
struct SeenColumns {
    key: (NodeId, BoxId),
    root: FragmentId,
    space: ConstraintSpace,
}

impl ColumnIslands {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.tree.clear();
        self.seen.clear();
        self.rebuild = false;
    }

    /// Drop cached islands that the edit marked dirty or that no old record holds any more.
    pub(super) fn retain_unmarked(&mut self, records: &Records, marks: &Marks) {
        let lookup = NodeLookup::new(records);
        let before = self.entries.len();
        self.entries
            .retain(|&(node, _), _| lookup.get(node).is_some_and(|index| !marks.marked(index)));
        if self.entries.len() != before {
            self.rebuild = true;
        }
    }

    pub(super) fn begin_pass(&mut self) {
        self.seen.clear();
    }

    /// Copy the cached island into `dest` when it was laid out in the same constraints.
    pub(super) fn copy_out(
        &self,
        node: NodeId,
        box_id: BoxId,
        space: &ConstraintSpace,
        dest: &mut FragmentTree,
    ) -> Option<FragmentId> {
        let entry = self.entries.get(&(node, box_id))?;
        if entry.space != *space {
            return None;
        }
        let (root, mapping) = dest.copy_subtree_from(&self.tree, entry.root)?;
        let mapping = ordered_mapping(mapping);
        dest.keep_copied_layouts(&self.tree, |id| copy_of(&mapping, id));
        Some(root)
    }

    /// Remember that an island was laid out again and needs its compact copy stored.
    pub(super) fn miss(&mut self) {
        self.rebuild = true;
    }

    /// Record the new fragment of a column island for this pass.
    pub(super) fn note(
        &mut self,
        node: NodeId,
        box_id: BoxId,
        space: ConstraintSpace,
        root: FragmentId,
    ) {
        self.seen.push(SeenColumns {
            key: (node, box_id),
            root,
            space,
        });
    }

    /// Rebuild the compact copy from the new tree when an island was laid out or dropped.
    pub(super) fn finish_pass(&mut self, fragments: &mut FragmentTree) {
        if !self.rebuild {
            self.seen.clear();
            return;
        }
        self.tree.clear();
        self.entries.clear();
        self.entries.reserve(self.seen.len());
        if !self.seen.is_empty() {
            fragments.index_for_copies();
            for seen in self.seen.drain(..) {
                let Some((root, mapping)) = self.tree.copy_subtree_from(fragments, seen.root)
                else {
                    continue;
                };
                let mapping = ordered_mapping(mapping);
                self.tree
                    .keep_copied_layouts(fragments, |id| copy_of(&mapping, id));
                self.entries.insert(
                    seen.key,
                    CachedColumns {
                        root,
                        space: seen.space,
                    },
                );
            }
            self.tree.index_for_copies();
            self.tree.drop_undo_log();
            // The cached copies grew by doubling, and they outlive the pass.
            self.tree.shrink_to_fit();
        } else {
            self.seen.clear();
        }
        self.seen.shrink_to_fit();
        self.rebuild = false;
    }
}

/// The copies of a subtree in the order of the ids they replace, for a lookup without a scan.
fn ordered_mapping(mut mapping: Vec<(FragmentId, FragmentId)>) -> Vec<(FragmentId, FragmentId)> {
    mapping.sort_unstable_by_key(|&(old, _)| old);
    mapping
}

/// The fragment that copies `id`, or `None` when the subtree holds no copy of it.
fn copy_of(mapping: &[(FragmentId, FragmentId)], id: FragmentId) -> Option<FragmentId> {
    let at = mapping.binary_search_by_key(&id, |&(old, _)| old).ok()?;
    mapping.get(at).map(|&(_, new)| new)
}
