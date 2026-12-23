// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-parent child subtree bounds for skipping off-viewport work in paint and hit tests.

use rustc_hash::FxHashMap;

use crate::fragment::{Fragment, FragmentTree};
use crate::geometry::PhysicalRect;
use crate::FragmentId;

pub(crate) const INDEX_CHILD_THRESHOLD: usize = 4;

#[derive(Debug)]
pub struct ParentIndex {
    ids: Vec<FragmentId>,
    prefix_max_bottom: Vec<f32>,
    suffix_min_top: Vec<f32>,
    /// Slots whose subtree moves on its own, visited whatever the band is.
    unbounded: Vec<u32>,
}

impl ParentIndex {
    fn new(spans: Vec<(FragmentId, f32, f32)>) -> Self {
        let mut ids = Vec::with_capacity(spans.len());
        let mut prefix_max_bottom = Vec::with_capacity(spans.len());
        let mut suffix_min_top = Vec::with_capacity(spans.len());
        let mut unbounded = Vec::new();
        for (slot, (id, top, bottom)) in spans.into_iter().enumerate() {
            ids.push(id);
            if top.is_finite() && bottom.is_finite() {
                prefix_max_bottom.push(bottom);
                suffix_min_top.push(top);
            } else {
                unbounded.push(slot as u32);
                prefix_max_bottom.push(f32::NEG_INFINITY);
                suffix_min_top.push(f32::INFINITY);
            }
        }
        let mut max_bottom = f32::NEG_INFINITY;
        for value in &mut prefix_max_bottom {
            max_bottom = max_bottom.max(*value);
            *value = max_bottom;
        }
        let mut min_top = f32::INFINITY;
        for value in suffix_min_top.iter_mut().rev() {
            min_top = min_top.min(*value);
            *value = min_top;
        }
        Self {
            ids,
            prefix_max_bottom,
            suffix_min_top,
            unbounded,
        }
    }

    /// Visit the children that can cross `[top, bottom]`, in descending slot order, with the
    /// unbounded ones always included.
    pub fn visit_rev(&self, top: f32, bottom: f32, mut visit: impl FnMut(FragmentId)) {
        let lo = self.prefix_max_bottom.partition_point(|&v| v < top);
        let hi = self.suffix_min_top.partition_point(|&v| v <= bottom);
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
            visit(self.ids[slot]);
        }
    }
}

#[derive(Default, Debug)]
pub struct ChildIndex {
    parents: FxHashMap<FragmentId, ParentIndex>,
}

impl ChildIndex {
    pub fn get(&self, parent: FragmentId) -> Option<&ParentIndex> {
        self.parents.get(&parent)
    }

    pub fn of_tree(tree: &FragmentTree) -> Self {
        let mut index = Self::default();
        let Some(root) = tree.root() else {
            return index;
        };
        let root_y = tree.get(root).map_or(0.0, |f| f.border_rect.y);
        let Some(first) = Frame::new(tree, root, root_y, false) else {
            return index;
        };
        let mut stack = vec![first];
        loop {
            let next = stack.last_mut().and_then(|top| {
                let child = top.next?;
                top.next = tree.get(child).and_then(|f| f.next_sibling);
                let y = top.y + tree.get(child).map_or(0.0, |f| f.border_rect.y);
                Some((child, y, top.transformed))
            });
            if let Some((child, y, transformed)) = next {
                if let Some(frame) = Frame::new(tree, child, y, transformed) {
                    stack.push(frame);
                }
                continue;
            }
            let Some(frame) = stack.pop() else { break };
            if let Some(parent) = stack.last_mut() {
                parent
                    .spans
                    .push((frame.id, frame.top - parent.y, frame.bottom - parent.y));
                parent.top = parent.top.min(frame.top);
                parent.bottom = parent.bottom.max(frame.bottom);
            }
            if frame.spans.len() >= INDEX_CHILD_THRESHOLD {
                index
                    .parents
                    .insert(frame.id, ParentIndex::new(frame.spans));
            }
        }
        index
    }
}

struct Frame {
    id: FragmentId,
    y: f32,
    transformed: bool,
    top: f32,
    bottom: f32,
    spans: Vec<(FragmentId, f32, f32)>,
    next: Option<FragmentId>,
}

impl Frame {
    fn new(
        tree: &FragmentTree,
        id: FragmentId,
        y: f32,
        ancestor_transformed: bool,
    ) -> Option<Self> {
        let fragment: &Fragment = tree.get(id)?;
        let transformed = ancestor_transformed || tree.transform(id).is_some();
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
        Some(Self {
            id,
            y,
            transformed,
            top,
            bottom,
            spans: Vec::new(),
            next: fragment.first_child,
        })
    }
}
