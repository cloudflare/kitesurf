// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes that wait for their containing block while that is laid out in place: a fixed header, a
//! menu, a footer at the bottom. All go through the same steps as in a pass, but keep their layout.

use rustc_hash::FxHashMap;

use super::replaced_oof::{
    attach_in_tree_order, containing_block_for, expand_cb_scroll_overflow, place_oof_candidates,
    PlacedOof,
};
use super::replay::renumber_pending;
use super::{LayoutCtx, CACHE_FLAG_UNRESOLVED_OOF};
use crate::context::{ConstraintSpace, OofCandidate, OofStaticPosition};
use crate::geometry::{PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::style_extract::{BoxStyle, LengthPctAuto, PositionKind};
use crate::{BoxId, FragmentId};

/// Children of a long block with boxes that wait. A list where every row has one is laid out from
/// its start instead, so that the state at its end stays small.
pub(super) const MAX_WAITING: usize = 64;

/// What one child of a block left in the queue. The boxes in another child are looked up there, as
/// that can get other fragments in the meantime.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Waiting {
    Own(OofCandidate),
    In(BoxId),
}

impl Waiting {
    /// Take over the ids of a new box tree, or return false if a box is gone.
    /// The block has other content then, and starts over.
    pub(super) fn renumber(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) -> bool {
        match self {
            Self::Own(candidate) => renumber_pending(std::slice::from_mut(candidate), new_id),
            Self::In(child) => {
                let id = new_id(*child);
                *child = id.unwrap_or(*child);
                id.is_some()
            }
        }
    }
}

/// A box that has its place from a block, and what that took from the static position. There is no
/// such position if it counts from another waiting box, which can move too.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PlacedBox {
    pub(crate) box_id: BoxId,
    at: Option<OofStaticPosition>,
}

impl PlacedBox {
    pub(crate) fn with_box(self, box_id: BoxId) -> Self {
        Self { box_id, ..self }
    }
}

/// The boxes that a block had placed before it is laid out in place, with their fragments, and the
/// area that they were placed in.
#[derive(Debug, Default)]
pub(crate) struct PlacedBefore {
    pub(crate) boxes: FxHashMap<BoxId, (FragmentId, PlacedBox)>,
    pub(crate) area: PhysicalRect,
    pub(crate) resized: Option<BoxId>,
}

/// How the children of a block were linked before, for boxes that have to come back to the place
/// that they had among the others.
pub(crate) enum LinkOrder {
    AsBefore(Vec<FragmentId>),
    ByTree,
}

pub(crate) fn is_waiting_kind(style: &BoxStyle) -> bool {
    matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
}

/// The static position as far as a box uses it, `offset` away from what it counts from. An inset on
/// one side of an axis takes its place there.
pub(crate) fn used_position(
    style: &BoxStyle,
    position: &OofStaticPosition,
    offset: PhysicalPoint,
) -> OofStaticPosition {
    let [uses_x, uses_y] = static_axes(style);
    let mut used = OofStaticPosition::default();
    if uses_x {
        used.x = position.x + offset.x;
        used.x_end = position.x_end;
        used.x_center = position.x_center.map(|center| center + offset.x);
    }
    if uses_y {
        used.y = position.y + offset.y;
        used.y_end = position.y_end;
        used.y_center = position.y_center.map(|center| center + offset.y);
    }
    used
}

pub(crate) fn static_axes(style: &BoxStyle) -> [bool; 2] {
    let [top, right, bottom, left] = style.inset();
    let are_auto = |a: LengthPctAuto, b: LengthPctAuto| a.is_auto() && b.is_auto();
    [are_auto(left, right), are_auto(top, bottom)]
}

impl LayoutCtx<'_> {
    pub(super) fn is_in_place(&self, fragment: FragmentId) -> bool {
        let in_place = self.in_place.as_ref();
        in_place.is_some_and(|in_place| in_place.fragment == fragment)
    }

    /// Put the boxes back in the queue that wait in front of the place where a block goes on. They
    /// are in the order in which a pass comes to them.
    pub(super) fn queue_again(&mut self, waiting: &[Waiting]) {
        for waiting in waiting {
            let child = match *waiting {
                Waiting::Own(candidate) => {
                    self.oof_candidates.push(candidate);
                    continue;
                }
                Waiting::In(child) => child,
            };
            let pending = self.cache.last_fragment(child);
            let pending = pending.and_then(|id| self.fragments.pending(id));
            if let Some(pending) = pending {
                self.oof_candidates.extend_from_slice(pending);
            } else if let Some(in_place) = self.in_place.as_mut() {
                in_place.needs_pass = true;
            }
        }
    }

    /// Place the boxes that waited for `block`, and note where they count from. Without a pass the
    /// caller links them, because most of them are where they were in the list of children.
    pub(super) fn place_for_block(
        &mut self,
        block: FragmentId,
        area: PhysicalRect,
        viewport: PhysicalSize,
        candidates: Vec<OofCandidate>,
    ) -> Vec<PlacedOof> {
        let known = self.positions_in(block, &candidates);
        let mut placed = Vec::new();
        let mut others = candidates;
        if self.is_in_place(block) {
            others.retain(|candidate| {
                let kept = self.keep_placed(block, area, viewport, candidate, &known);
                placed.extend(kept);
                kept.is_none()
            });
        }
        placed.extend(place_oof_candidates(self, block, area, viewport, others));
        if let Some(flow) = self.fragments.flow_mut(block) {
            let boxes = placed.iter().map(|placed| {
                let box_id = placed.box_id;
                let unknown = PlacedBox { box_id, at: None };
                known.get(&box_id).copied().unwrap_or(unknown)
            });
            flow.set_placed(boxes.collect());
        }
        placed
    }

    fn positions_in(
        &self,
        block: FragmentId,
        candidates: &[OofCandidate],
    ) -> FxHashMap<BoxId, PlacedBox> {
        if self.fragments.flow(block).is_none() {
            return FxHashMap::default();
        }
        let known = candidates.iter().filter_map(|candidate| {
            let box_id = candidate.box_id;
            let style = self.boxes.style(box_id)?;
            let origin = candidate.origin;
            let offset = origin.and_then(|origin| self.fragments.offset_within(origin, block));
            let at = used_position(style, &candidate.static_pos, offset.unwrap_or_default());
            let uses_none = static_axes(style) == [false, false];
            let is_alone = uses_none || !self.is_in_waiting_box(box_id, block);
            let at = is_alone.then_some(at);
            Some((box_id, PlacedBox { box_id, at }))
        });
        known.collect()
    }

    fn is_in_waiting_box(&self, id: BoxId, block: FragmentId) -> bool {
        let block = self.fragments.get(block).map(|fragment| fragment.box_id);
        let parent = |&id: &BoxId| self.boxes.get(id)?.parent;
        std::iter::successors(parent(&id), parent)
            .take_while(|&id| Some(id) != block)
            .any(|id| self.boxes.style(id).is_some_and(is_waiting_kind))
    }

    /// Leave a box where it is if nothing that its place depends on is different: the area, unless
    /// it is the viewport, the static position, and its own size.
    fn keep_placed(
        &mut self,
        block: FragmentId,
        area: PhysicalRect,
        viewport: PhysicalSize,
        candidate: &OofCandidate,
        known: &FxHashMap<BoxId, PlacedBox>,
    ) -> Option<PlacedOof> {
        #[cfg(test)]
        crate::fragment_visits::visit();
        let box_id = candidate.box_id;
        let before = &self.in_place.as_ref()?.before;
        let &(fragment, old) = before.boxes.get(&box_id)?;
        let is_same_area = before.area == area;
        let is_resized = before.resized == Some(box_id);
        let at = known.get(&box_id)?.at?;
        let entry = self.cache.layout_of(box_id, fragment)?;
        let waits_further = entry.flags & CACHE_FLAG_UNRESOLVED_OOF != 0;
        let block_box = self.fragments.get(block)?.box_id;
        let own_area = containing_block_for(self, *candidate, block_box, block, area, viewport);
        let has_moved = old.at != Some(at) || !(is_same_area || own_area != area);
        if is_resized || waits_further || has_moved || candidate.inline_cb_owner.is_some() {
            return None;
        }
        let rect = self.fragments.get(fragment)?.border_rect;
        let is_in_viewport = candidate.is_fixed && self.boxes.root() == Some(block_box);
        if !is_in_viewport {
            expand_cb_scroll_overflow(self, block, fragment, rect);
        }
        Some(PlacedOof { fragment, box_id })
    }

    /// Link the placed boxes of a block that was laid out in place. If all of them were there and
    /// no new box can have changed the order, each stays behind the same sibling.
    pub(crate) fn link_placed(&mut self, order: LinkOrder) -> Vec<PlacedOof> {
        let Some(in_place) = self.in_place.as_mut() else {
            return Vec::new();
        };
        let (block, is_resumed) = (in_place.fragment, in_place.is_resumed);
        let placed = std::mem::take(&mut in_place.placed);
        let old = &in_place.before.boxes;
        let is_old = |placed: &PlacedOof| {
            let old = old.get(&placed.box_id);
            old.is_some_and(|&(fragment, _)| fragment == placed.fragment)
        };
        let are_the_same = placed.len() == old.len() && placed.iter().all(is_old);
        let old: Vec<FragmentId> = old.values().map(|&(fragment, _)| fragment).collect();
        if placed.is_empty() && old.is_empty() {
            return placed;
        }
        match order {
            LinkOrder::AsBefore(_) if are_the_same && is_resumed => {}
            LinkOrder::AsBefore(before) if are_the_same => {
                self.link_behind_siblings(block, &before, &old);
            }
            _ => {
                let children = self.fragments.children(block);
                let in_flow: Vec<FragmentId> = children.filter(|id| !old.contains(id)).collect();
                self.fragments.set_children(block, &in_flow);
                attach_in_tree_order(self, block, &placed);
            }
        }
        placed
    }

    /// The siblings can have other fragments by now, so they are compared by their boxes.
    /// A box with no sibling in front of it was the first one.
    fn link_behind_siblings(
        &mut self,
        block: FragmentId,
        before: &[FragmentId],
        placed: &[FragmentId],
    ) {
        let mut behind: FxHashMap<Option<BoxId>, Vec<FragmentId>> = FxHashMap::default();
        let mut sibling = None;
        for &id in before {
            if placed.contains(&id) {
                behind.entry(sibling).or_default().push(id);
            } else {
                sibling = self.fragments.get(id).map(|fragment| fragment.box_id);
            }
        }
        let mut children = behind.remove(&None).unwrap_or_default();
        for id in self.fragments.children(block) {
            children.push(id);
            let box_id = self.fragments.get(id).map(|fragment| fragment.box_id);
            children.extend(behind.remove(&box_id).unwrap_or_default());
        }
        self.fragments.set_children(block, &children);
    }

    /// The space in which a waiting box got its layout, if it only differs from this one in how
    /// high the block around it is. Nothing but vertical text reads that part.
    pub(super) fn space_before(&self, space: &ConstraintSpace) -> Option<ConstraintSpace> {
        let before = &self.in_place.as_ref()?.before;
        let mut old = space.clone();
        old.available.block = before.area.height.max(0.0);
        (!self.boxes.has_vertical_text()).then_some(old)
    }
}
