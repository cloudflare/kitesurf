// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Positioned and sticky boxes around a layout in place. A positioned box goes from the block that
//! it is in straight to the one that places it, and only a pass comes by all blocks between them.

use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use wave_dom::Document;
use wave_text::TextContext;

use crate::box_tree::BoxKind;
use crate::context::OofCandidate;
use crate::fc::block_flow::{BlockFlow, FlowStart};
use crate::fc::replaced_oof::{attach_in_tree_order, PlacedOof};
use crate::fc::waiting::{is_waiting_kind, static_axes, used_position, PlacedBefore, Waiting};
use crate::fc::CACHE_FLAG_UNRESOLVED_OOF;
use crate::fragment::FragmentPayload;
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::style_extract::{BoxStyle, LengthPctAuto, PositionKind};
use crate::{BoxId, FragmentId, LayoutCacheEntry, LayoutEngine};

/// Fragments that have their unrounded place while a layout reads it, with the rounded one.
/// Static positions add those up, and rounding first would add up the errors.
pub(super) type Lifted = Vec<(FragmentId, PhysicalRect)>;

impl LayoutEngine {
    /// Whether a box gets its place from one further up. The marker of a list item is positioned
    /// too, but its item places it.
    pub(super) fn is_waiting_box(&self, id: BoxId) -> bool {
        self.boxes.get(id).is_some_and(|node| {
            let style = self.boxes.style_by_id(node.style_id);
            is_waiting_kind(style) && !node.is_outside_marker()
        })
    }

    /// The box whose layout gives `id` its place. For a positioned box that is not the one around
    /// it, but the nearest that it is positioned in.
    pub(super) fn placing_box(&self, id: BoxId) -> Option<BoxId> {
        let mut around = self.boxes_around(id).skip(1);
        let places: fn(&BoxStyle) -> bool = match self.boxes.style(id)?.position {
            PositionKind::Fixed => BoxStyle::is_fixed_cb,
            PositionKind::Absolute => BoxStyle::is_abs_cb,
            _ => return around.next(),
        };
        let nearest = around.find(|&id| self.boxes.style(id).is_some_and(places));
        let nearest = nearest.or_else(|| self.boxes.root());
        nearest.filter(|&nearest| nearest != id)
    }

    /// Order the waiting boxes again that the boxes around `id` placed. They go in front of a
    /// sibling until the first layer in that, and so far below it can be another one by now.
    pub(super) fn reorder_waiting_around(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: BoxId,
    ) -> Option<()> {
        let around: SmallVec<[BoxId; 16]> = self.boxes_around(id).skip(1).collect();
        for block in around {
            let id = self.cache.last_fragment(block)?;
            let (mut in_flow, mut placed) = (Vec::new(), Vec::new());
            for fragment in self.fragments.children(id) {
                let box_id = self.fragments.get(fragment)?.box_id;
                if self.is_waiting_box(box_id) {
                    placed.push(PlacedOof { fragment, box_id });
                } else {
                    in_flow.push(fragment);
                }
            }
            if placed.is_empty() {
                continue;
            }
            if self.boxes.get(block)?.kind != BoxKind::Block {
                return None;
            }
            self.fragments.set_children(id, &in_flow);
            self.rerun(doc, text, |ctx| attach_in_tree_order(ctx, id, &placed));
        }
        Some(())
    }

    /// The boxes that `id` leaves to the boxes around it, with the static positions that they use
    /// there. `None` if it has some, but nobody knows which.
    pub(super) fn waiting_in(
        &self,
        id: FragmentId,
        entry: &LayoutCacheEntry,
    ) -> Option<Vec<OofCandidate>> {
        if entry.flags & CACHE_FLAG_UNRESOLVED_OOF == 0 {
            return Some(Vec::new());
        }
        let pending = self.fragments.pending(id)?.iter();
        let waiting = pending.map(|candidate| {
            let style = self.boxes.style(candidate.box_id)?;
            let uses_any = static_axes(style).contains(&true);
            let offset = if uses_any {
                self.unrounded_offset(candidate.origin?, id)?
            } else {
                PhysicalPoint::default()
            };
            let static_pos = used_position(style, &candidate.static_pos, offset);
            Some(OofCandidate {
                static_pos,
                ..*candidate
            })
        });
        waiting.collect()
    }

    /// Where `from` is in `around` before rounding.
    /// Nothing that a layout in place has moved may still wait to be rounded.
    fn unrounded_offset(&self, from: FragmentId, around: FragmentId) -> Option<PhysicalPoint> {
        let mut offset = PhysicalPoint::default();
        let mut current = from;
        while current != around {
            let rect = self.round_backup.unrounded_rect(&self.fragments, current)?;
            offset.x += rect.x;
            offset.y += rect.y;
            current = self.fragments.get(current)?.parent?;
        }
        Some(offset)
    }

    /// The boxes that a block had placed, and the area for them, which is inside of its border.
    /// `None` if one of them is not where the block put it.
    pub(super) fn placed_before(
        &self,
        id: FragmentId,
        entry: &LayoutCacheEntry,
        flow: &BlockFlow,
        resized: Option<BoxId>,
    ) -> Option<PlacedBefore> {
        let mut block = *self.fragments.get(id)?;
        block.border_rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: entry.width,
            height: entry.height,
        };
        let border = block.border(&self.fragments);
        let padding_box = block.padding_rect(&self.fragments);
        let area = PhysicalRect {
            x: border.left,
            y: border.top,
            ..padding_box
        };
        let boxes = flow.placed().iter().map(|&placed| {
            let fragment = self.cache.last_fragment(placed.box_id)?;
            let is_there = self.fragments.get(fragment)?.parent == Some(id);
            is_there.then_some((placed.box_id, (fragment, placed)))
        });
        Some(PlacedBefore {
            boxes: boxes.collect::<Option<_>>()?,
            area,
            resized,
        })
    }

    /// Undo the rounding of everything between `block` and the boxes whose static position counts.
    /// The `kept` children have their unrounded place already.
    pub(super) fn lift_origins(
        &mut self,
        block: FragmentId,
        start: Option<&FlowStart>,
        kept: &[FragmentId],
    ) -> Option<Lifted> {
        let mut children = kept.to_vec();
        for waiting in start.iter().flat_map(|start| &start.state.waiting) {
            if let Waiting::In(child) = *waiting {
                children.push(self.cache.last_fragment(child)?);
            }
        }
        let mut origins = Vec::new();
        for child in children {
            let pending = self.fragments.pending(child).unwrap_or_default().iter();
            origins.extend(pending.filter_map(|candidate| {
                let style = self.boxes.style(candidate.box_id)?;
                let uses_any = static_axes(style).contains(&true);
                candidate.origin.filter(|_| uses_any)
            }));
        }
        let mut seen: FxHashSet<FragmentId> = kept.iter().copied().collect();
        let mut lifted = Vec::new();
        for origin in origins {
            let mut current = origin;
            while current != block && seen.insert(current) {
                let unrounded = self.round_backup.unrounded_rect(&self.fragments, current)?;
                let fragment = self.fragments.get_mut(current)?;
                let rounded = std::mem::replace(&mut fragment.border_rect, unrounded);
                lifted.push((current, rounded));
                current = fragment.parent?;
            }
        }
        Some(lifted)
    }

    pub(super) fn put_back_lifted(&mut self, lifted: Lifted) {
        for (id, rounded) in lifted {
            if let Some(fragment) = self.fragments.get_mut(id) {
                fragment.border_rect = rounded;
            }
        }
    }

    /// Whether the sticky boxes in a new fragment have what a pass would give them. That lays them
    /// out before their scroll container has a size, so the size must not matter.
    pub(super) fn sticks_like_in_a_pass(&self, root: FragmentId) -> bool {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            #[cfg(test)]
            crate::fragment_visits::visit();
            let Some(fragment) = self.fragments.get(id) else {
                return false;
            };
            stack.extend(self.fragments.children(id));
            if !matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
                continue;
            }
            let style = self.boxes.style(fragment.box_id);
            if !style.is_some_and(|style| has_plain_insets(&style.inset())) {
                return false;
            }
        }
        true
    }
}

/// Whether a sticky box takes no size from what is around it. With insets on both sides, one gives
/// way to the size of the box.
fn has_plain_insets(inset: &[LengthPctAuto; 4]) -> bool {
    let [top, right, bottom, left] = inset;
    let is_plain = |inset: &LengthPctAuto| inset.is_auto() || matches!(inset, LengthPctAuto::Px(_));
    let is_one = |a: &LengthPctAuto, b: &LengthPctAuto| a.is_auto() || b.is_auto();
    inset.iter().all(is_plain) && is_one(top, bottom) && is_one(left, right)
}
