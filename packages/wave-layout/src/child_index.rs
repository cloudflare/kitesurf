// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-parent child subtree bounds for skipping off-viewport work in paint and hit tests.

use crate::fragment::{Fragment, FragmentTree};
use crate::geometry::PhysicalRect;
use crate::FragmentId;

pub(crate) const INDEX_CHILD_THRESHOLD: usize = 4;

#[derive(Debug)]
pub struct ParentIndex {
    /// (child, suffix min top, prefix max bottom); unbounded slots carry the running values.
    spans: Vec<(FragmentId, f32, f32)>,
    /// Slots whose subtree moves on its own, visited whatever the band is.
    unbounded: Vec<u32>,
}

impl ParentIndex {
    fn new(mut spans: Vec<(FragmentId, f32, f32)>) -> Self {
        let mut unbounded = Vec::new();
        let mut max_bottom = f32::NEG_INFINITY;
        for (slot, span) in spans.iter_mut().enumerate() {
            if span.1.is_finite() && span.2.is_finite() {
                max_bottom = max_bottom.max(span.2);
            } else {
                unbounded.push(slot as u32);
            }
            span.2 = max_bottom;
        }
        let mut min_top = f32::INFINITY;
        for span in spans.iter_mut().rev() {
            if span.1.is_finite() {
                min_top = min_top.min(span.1);
            }
            span.1 = min_top;
        }
        Self { spans, unbounded }
    }

    /// Visit the children that can cross `[top, bottom]`, in descending slot order, with the
    /// unbounded ones always included.
    pub fn visit_rev(&self, top: f32, bottom: f32, mut visit: impl FnMut(FragmentId)) {
        let lo = self.spans.partition_point(|span| span.2 < top);
        let hi = self.spans.partition_point(|span| span.1 <= bottom);
        let mut bounded = hi;
        let mut moving = self.unbounded.len();
        loop {
            let next_bounded = (bounded > lo).then(|| bounded - 1);
            let next_moving = moving.checked_sub(1).map(|i| self.unbounded[i] as usize);
            let slot = match (next_bounded, next_moving) {
                (None, None) => break,
                (Some(slot), None) => {
                    bounded -= 1;
                    slot
                }
                (None, Some(slot)) => {
                    moving -= 1;
                    slot
                }
                (Some(slot), Some(moving_slot)) => match moving_slot.cmp(&slot) {
                    std::cmp::Ordering::Greater => {
                        moving -= 1;
                        moving_slot
                    }
                    std::cmp::Ordering::Less => {
                        bounded -= 1;
                        slot
                    }
                    std::cmp::Ordering::Equal => {
                        moving -= 1;
                        bounded -= 1;
                        slot
                    }
                },
            };
            visit(self.spans[slot].0);
        }
    }
}

#[derive(Default, Debug)]
pub struct ChildIndex {
    /// Slot per fragment index: 0 when it has no entry, else its entry index plus one.
    slots: Vec<u32>,
    entries: Vec<ParentIndex>,
}

impl ChildIndex {
    pub fn get(&self, parent: FragmentId) -> Option<&ParentIndex> {
        let slot = *self.slots.get(parent.index() as usize)?;
        if slot == 0 {
            return None;
        }
        self.entries.get((slot - 1) as usize)
    }

    pub fn of_tree(tree: &FragmentTree) -> Self {
        let Some(root) = tree.root() else {
            return Self::default();
        };
        let Some(root_fragment) = tree.get(root) else {
            return Self::default();
        };
        let has_transforms = tree.has_transforms();
        let mut slots = vec![0u32; tree.slot_count()];
        let mut entries: Vec<ParentIndex> = Vec::new();
        let mut spans: Vec<(FragmentId, f32, f32)> = Vec::new();
        let mut stack: Vec<Frame> = Vec::new();
        let root_y = root_fragment.border_rect.y;
        stack.push(Frame::new(
            tree,
            root,
            root_fragment,
            root_y,
            false,
            has_transforms,
            0,
        ));
        loop {
            let descend = stack.last_mut().and_then(|top| {
                let child = top.next?;
                let fragment = tree.get(child);
                top.next = fragment.and_then(|f| f.next_sibling);
                let y = top.y + fragment.map_or(0.0, |f| f.border_rect.y);
                Some((child, fragment, y, top.transformed))
            });
            if let Some((child, fragment, y, transformed)) = descend {
                if let Some(fragment) = fragment {
                    let start = spans.len();
                    stack.push(Frame::new(
                        tree,
                        child,
                        fragment,
                        y,
                        transformed,
                        has_transforms,
                        start,
                    ));
                }
                continue;
            }
            let Some(frame) = stack.pop() else { break };
            if spans.len() - frame.spans_start >= INDEX_CHILD_THRESHOLD {
                let owned = spans.split_off(frame.spans_start);
                let slot = entries.len() as u32 + 1;
                entries.push(ParentIndex::new(owned));
                if let Some(entry) = slots.get_mut(frame.id.index() as usize) {
                    *entry = slot;
                }
            } else {
                spans.truncate(frame.spans_start);
            }
            if let Some(parent) = stack.last_mut() {
                spans.push((frame.id, frame.top - parent.y, frame.bottom - parent.y));
                parent.top = parent.top.min(frame.top);
                parent.bottom = parent.bottom.max(frame.bottom);
            }
        }
        Self { slots, entries }
    }
}

struct Frame {
    id: FragmentId,
    y: f32,
    transformed: bool,
    top: f32,
    bottom: f32,
    spans_start: usize,
    next: Option<FragmentId>,
}

impl Frame {
    fn new(
        tree: &FragmentTree,
        id: FragmentId,
        fragment: &Fragment,
        y: f32,
        ancestor_transformed: bool,
        has_transforms: bool,
        spans_start: usize,
    ) -> Self {
        let transformed = ancestor_transformed || (has_transforms && tree.transform(id).is_some());
        // Positioned and clipped boxes stay at their layout offset on scroll; their children
        // follow the query shift. Only fixed, sticky and transformed subtrees move on their own.
        let moving = transformed
            || fragment.is_fixed_position()
            || matches!(
                fragment.payload(),
                crate::fragment::FragmentPayload::Sticky(_)
            );
        let ink = fragment.ink_overflow(tree);
        let border = fragment.border_rect;
        let (dy, height) = if ink.width <= 0.0 || ink.height <= 0.0 {
            (0.0, border.height)
        } else if ink == border {
            (0.0, ink.height)
        } else {
            (ink.y, ink.height)
        };
        let unbounded = moving || !dy.is_finite() || !height.is_finite();
        let (top, bottom) = if unbounded {
            (f32::NEG_INFINITY, f32::INFINITY)
        } else {
            (y + dy, y + dy + height)
        };
        Self {
            id,
            y,
            transformed,
            top,
            bottom,
            spans_start,
            next: fragment.first_child,
        }
    }
}
