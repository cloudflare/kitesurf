// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-parent child subtree bounds for skipping off-viewport work in paint and hit tests.

use rustc_hash::FxHashMap;

use crate::fragment::{FragmentTree, Fragment};
use crate::geometry::PhysicalRect;
use crate::FragmentId;

pub(crate) const INDEX_CHILD_THRESHOLD: usize = 4;

#[derive(Debug)]
pub struct ParentIndex {
    pub spans: Vec<(FragmentId, f32, f32)>,
    prefix_max_bottom: Vec<f32>,
    suffix_min_top: Vec<f32>,
}

impl ParentIndex {
    fn new(spans: Vec<(FragmentId, f32, f32)>) -> Self {
        let mut prefix = Vec::with_capacity(spans.len());
        let mut max_bottom = f32::NEG_INFINITY;
        for span in &spans {
            max_bottom = max_bottom.max(span.2);
            prefix.push(max_bottom);
        }
        let mut suffix = vec![f32::INFINITY; spans.len()];
        let mut min_top = f32::INFINITY;
        for (slot, span) in spans.iter().enumerate().rev() {
            min_top = min_top.min(span.1);
            suffix[slot] = min_top;
        }
        Self {
            spans,
            prefix_max_bottom: prefix,
            suffix_min_top: suffix,
        }
    }

    pub fn range(&self, top: f32, bottom: f32) -> Option<(usize, usize)> {
        let lo = self.prefix_max_bottom.partition_point(|&v| v < top);
        let hi = self.suffix_min_top.partition_point(|&v| v <= bottom);
        (lo < hi).then_some((lo, hi - 1))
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
                Some((child, y, top.unbounded))
            });
            if let Some((child, y, unbounded)) = next {
                if let Some(frame) = Frame::new(tree, child, y, unbounded) {
                    stack.push(frame);
                }
                continue;
            }
            let Some(frame) = stack.pop() else { break };
            if let Some(parent) = stack.last_mut() {
                parent.spans.push((
                    frame.id,
                    frame.top - parent.y - parent.child_scroll,
                    frame.bottom - parent.y - parent.child_scroll,
                ));
                parent.top = parent.top.min(frame.top);
                parent.bottom = parent.bottom.max(frame.bottom);
                parent.unbounded |= frame.unbounded;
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
    child_scroll: f32,
    unbounded: bool,
    top: f32,
    bottom: f32,
    spans: Vec<(FragmentId, f32, f32)>,
    next: Option<FragmentId>,
}

impl Frame {
    fn new(tree: &FragmentTree, id: FragmentId, y: f32, ancestor_unbounded: bool) -> Option<Self> {
        let fragment: &Fragment = tree.get(id)?;
        let moving = fragment.is_positioned()
            || fragment.is_fixed_position()
            || matches!(
                fragment.payload(),
                crate::fragment::FragmentPayload::Sticky(_)
            )
            || tree.transform(id).is_some()
            || fragment.clips_overflow();
        let unbounded = ancestor_unbounded || moving;
        let ink = fragment.ink_overflow(tree);
        let border = fragment.border_rect;
        let (dy, height) = if ink.width <= 0.0 || ink.height <= 0.0 {
            (0.0, border.height)
        } else if ink == border {
            (0.0, ink.height)
        } else {
            (ink.y, ink.height)
        };
        let finite = dy.is_finite() && height.is_finite();
        let unbounded = unbounded || !finite;
        let (top, bottom) = if unbounded {
            (f32::NEG_INFINITY, f32::INFINITY)
        } else {
            (y + dy, y + dy + height)
        };
        let child_scroll = if fragment.clips_overflow() && Some(id) != tree.root() {
            // A scrolled box moves its children without a new layout, so never skip them.
            0.0
        } else {
            0.0
        };
        let _ = child_scroll;
        Some(Self {
            id,
            y,
            child_scroll,
            unbounded,
            top,
            bottom,
            spans: Vec::new(),
            next: fragment.first_child,
        })
    }
}
