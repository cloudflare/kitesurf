// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sizes and effects of what the sweep does not lay out itself, from the finished layout of the
//! same page. They are looked up once and then played back, so a timed sweep does no lookups.

use std::collections::BTreeMap;

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

use super::flow::Strut;
use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::FragmentTree;
use crate::geometry::PhysicalRect;
use crate::round_grid::RoundBackup;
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
    /// A block that ends with an inline element around blocks, or with generated blocks.
    Cut,
    /// A block beside a float whose band depends on its final height.
    BandHeight,
    /// A float in the middle of the text of a line.
    FloatInText,
    /// Lines beside a block inside an inline element, laid out by the old engine.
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
            Reason::Cut => "cut",
            Reason::BandHeight => "bandHeight",
            Reason::FloatInText => "floatInText",
            Reason::Split => "split",
        };
        match self {
            Reason::Atomic(condition) | Reason::Block(condition) => format!("{base}:{condition}"),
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

/// The layout of the old engine, read only.
#[derive(Clone, Copy)]
pub(super) struct OldLayout<'a> {
    pub(super) boxes: &'a BoxTree,
    pub(super) fragments: &'a FragmentTree,
    pub(super) backup: &'a RoundBackup,
}

impl OldLayout<'_> {
    pub(super) fn fragment_of(&self, node: NodeId) -> Option<FragmentId> {
        self.fragments.fragments_for_node(node).first().copied()
    }

    pub(super) fn exact_rect(&self, id: FragmentId) -> Option<PhysicalRect> {
        let own = self.fragments.get(id)?.border_rect;
        Some(
            self.backup
                .unrounded_rect(self.fragments, id)
                .unwrap_or(own),
        )
    }

    /// The offset of a fragment from the border box of an ancestor, before rounding.
    pub(super) fn exact_offset_within(
        &self,
        from: FragmentId,
        container: FragmentId,
    ) -> Option<(f32, f32)> {
        let mut offset = (0.0f32, 0.0f32);
        let mut current = from;
        while current != container {
            let fragment = self.fragments.get(current)?;
            let rect = self.exact_rect(current)?;
            offset.0 += rect.x;
            offset.1 += rect.y;
            current = fragment.parent?;
        }
        Some(offset)
    }

    pub(super) fn box_id(&self, node: NodeId) -> Option<crate::BoxId> {
        Some(self.fragments.get(self.fragment_of(node)?)?.box_id)
    }

    fn island(&self, id: FragmentId) -> Option<Island> {
        let mut island = Island::from_fragment(self.fragments, id)?;
        island.rect = self.exact_rect(id)?;
        Some(island)
    }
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

/// Where islands come from. The list is in the order in which the sweep asks for them.
pub(super) struct Islands<'a> {
    pub(super) layout: OldLayout<'a>,
    recording: bool,
    /// The first child of each block that was not yet looked at for anonymous blocks.
    next_run: FxHashMap<NodeId, Option<FragmentId>>,
    list: Vec<Island>,
    pub(super) used: usize,
    pub(super) counts: BTreeMap<String, usize>,
    /// Questions that the old layout had no answer to, which make the comparison worthless.
    pub(super) missing: u32,
}

impl<'a> Islands<'a> {
    pub(super) fn record(old: OldLayout<'a>) -> Self {
        Self {
            layout: old,
            recording: true,
            next_run: FxHashMap::default(),
            list: Vec::new(),
            used: 0,
            counts: BTreeMap::new(),
            missing: 0,
        }
    }

    pub(super) fn replay(layout: OldLayout<'a>, list: Vec<Island>, used: usize) -> Self {
        Self {
            layout,
            recording: false,
            next_run: FxHashMap::default(),
            list,
            used,
            counts: BTreeMap::new(),
            missing: 0,
        }
    }

    pub(super) fn into_list(self) -> Vec<Island> {
        self.list
    }

    pub(super) fn block(&mut self, node: NodeId, why: Reason) -> Island {
        self.next(why, |islands| {
            let old = islands.layout;
            old.island(old.fragment_of(node)?)
        })
    }

    /// An out-of-flow box, with its rect relative to the border box of `container`.
    pub(super) fn positioned(&mut self, node: NodeId, container: NodeId, why: Reason) -> Island {
        self.next(why, |islands| {
            let old = islands.layout;
            let id = old.fragment_of(node)?;
            let mut island = old.island(id)?;
            let container = old.fragment_of(container).unwrap_or(id);
            let offset = old.exact_offset_within(id, container)?;
            island.rect.x = offset.0;
            island.rect.y = offset.1;
            Some(island)
        })
    }

    /// The anonymous block in `container` whose first child is `first`, or generated without one.
    pub(super) fn run(&mut self, container: NodeId, first: Option<NodeId>, why: Reason) -> Island {
        self.next(why, |islands| {
            let old = islands.layout;
            let next = islands.next_run.entry(container).or_insert_with(|| {
                let parent = old.fragments.get(old.fragment_of(container)?)?;
                parent.first_child
            });
            loop {
                let id = (*next)?;
                let fragment = old.fragments.get(id)?;
                *next = fragment.next_sibling;
                let node = old.boxes.get(fragment.box_id)?;
                let start = node.first_child.and_then(|child| old.boxes.get(child));
                let starts_with_generated = start.is_some_and(|start| start.node_id.is_none());
                let holds_first = first.is_some_and(|first| {
                    old.boxes
                        .children(fragment.box_id)
                        .any(|child| old.boxes.get(child).and_then(|n| n.node_id) == Some(first))
                });
                if node.kind == BoxKind::AnonymousBlock
                    && (start.is_some_and(|start| start.node_id == first)
                        || starts_with_generated && holds_first)
                {
                    return old.island(id);
                }
            }
        })
    }

    fn next(&mut self, why: Reason, find: impl FnOnce(&mut Self) -> Option<Island>) -> Island {
        *self.counts.entry(why.key()).or_default() += 1;
        if self.recording {
            let found = find(self);
            self.missing += u32::from(found.is_none());
            self.list.push(found.unwrap_or_default());
        }
        let island = self.list.get(self.used).copied().unwrap_or_default();
        self.used += 1;
        island
    }
}
