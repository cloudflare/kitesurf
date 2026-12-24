// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-parent child subtree bounds for skipping off-viewport work in paint and hit tests.

use crate::fragment::{Fragment, FragmentPayload, FragmentTree};
use crate::geometry::PhysicalRect;
use crate::FragmentId;

pub(crate) const INDEX_CHILD_THRESHOLD: usize = 4;

/// One child's band inside its parent: (child, suffix min top, prefix max bottom).
type Span = (FragmentId, f32, f32);

/// Borrowed view of one parent's spans and the slots whose subtree always moves.
#[derive(Clone, Copy, Debug)]
pub struct ParentIndex<'a> {
    spans: &'a [Span],
    unbounded: &'a [u32],
}

impl ParentIndex<'_> {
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

/// Where one parent's spans and unbounded slots live in the flat arrays.
#[derive(Clone, Copy, Debug)]
struct Entry {
    span_start: u32,
    span_len: u32,
    unb_start: u32,
    unb_len: u32,
}

#[derive(Default, Debug)]
pub struct ChildIndex {
    /// Slot per fragment index: 0 when it has no entry, else its entry index plus one.
    slots: Vec<u32>,
    /// Every indexed parent's spans, back to back.
    spans: Vec<Span>,
    /// Slots, relative to their parent's spans, whose subtree always moves.
    unbounded: Vec<u32>,
    entries: Vec<Entry>,
}

impl ChildIndex {
    pub fn get(&self, parent: FragmentId) -> Option<ParentIndex<'_>> {
        let slot = *self.slots.get(parent.index() as usize)?;
        if slot == 0 {
            return None;
        }
        let entry = *self.entries.get((slot - 1) as usize)?;
        let span_start = entry.span_start as usize;
        let spans = self
            .spans
            .get(span_start..span_start + entry.span_len as usize)?;
        let unb_start = entry.unb_start as usize;
        let unbounded = self
            .unbounded
            .get(unb_start..unb_start + entry.unb_len as usize)?;
        Some(ParentIndex { spans, unbounded })
    }

    pub fn of_tree(tree: &FragmentTree) -> Self {
        let Some(root) = tree.root() else {
            return Self::default();
        };
        let Some(root_fragment) = tree.get(root) else {
            return Self::default();
        };
        let has_transforms = tree.has_transforms();
        let node_count = tree.len();
        let mut slots = vec![0u32; tree.slot_count()];
        let mut scratch: Vec<Span> = Vec::with_capacity(node_count);
        let mut spans: Vec<Span> = Vec::with_capacity(node_count);
        let mut unbounded: Vec<u32> = Vec::new();
        let mut entries: Vec<Entry> = Vec::with_capacity(node_count / INDEX_CHILD_THRESHOLD + 1);
        let mut stack: Vec<Frame> = Vec::with_capacity(node_count.min(64));
        let root_y = root_fragment.border_rect.y;
        let (top, bottom, transformed) =
            band(tree, root, root_fragment, root_y, false, has_transforms);
        stack.push(Frame {
            id: root,
            next: root_fragment.first_child,
            y: root_y,
            top,
            bottom,
            spans_start: 0,
            transformed,
        });
        loop {
            let descend = {
                let Some(top_frame) = stack.last_mut() else {
                    break;
                };
                match top_frame.next {
                    Some(child) => {
                        let fragment = tree.get(child);
                        top_frame.next = fragment.and_then(|f| f.next_sibling);
                        let y = top_frame.y + fragment.map_or(0.0, |f| f.border_rect.y);
                        Some((child, fragment, y, top_frame.transformed))
                    }
                    None => None,
                }
            };
            if let Some((child, fragment, y, ancestor_transformed)) = descend {
                if let Some(fragment) = fragment {
                    let (top, bottom, transformed) = band(
                        tree,
                        child,
                        fragment,
                        y,
                        ancestor_transformed,
                        has_transforms,
                    );
                    if fragment.first_child.is_none() {
                        fold_into_parent(&mut stack, &mut scratch, child, top, bottom);
                    } else {
                        let spans_start = scratch.len();
                        stack.push(Frame {
                            id: child,
                            next: fragment.first_child,
                            y,
                            top,
                            bottom,
                            spans_start,
                            transformed,
                        });
                    }
                }
                continue;
            }
            let Some(frame) = stack.pop() else {
                break;
            };
            let start = frame.spans_start;
            let tail = scratch.get(start..).unwrap_or_default();
            if tail.len() >= INDEX_CHILD_THRESHOLD {
                let span_start = spans.len() as u32;
                spans.extend_from_slice(tail);
                let span_len = spans.len() as u32 - span_start;
                let unb_start = unbounded.len() as u32;
                let region = spans.get_mut(span_start as usize..).unwrap_or_default();
                let unb_len = normalize(region, &mut unbounded);
                let slot = entries.len() as u32 + 1;
                entries.push(Entry {
                    span_start,
                    span_len,
                    unb_start,
                    unb_len,
                });
                if let Some(entry) = slots.get_mut(frame.id.index() as usize) {
                    *entry = slot;
                }
            }
            scratch.truncate(start);
            if let Some(parent) = stack.last_mut() {
                scratch.push((frame.id, frame.top - parent.y, frame.bottom - parent.y));
                parent.top = parent.top.min(frame.top);
                parent.bottom = parent.bottom.max(frame.bottom);
            }
        }
        Self {
            slots,
            spans,
            unbounded,
            entries,
        }
    }
}

/// Fill the running prefix bottom and suffix top over one parent's spans, returning how many
/// of its slots are unbounded.
fn normalize(spans: &mut [Span], unbounded: &mut Vec<u32>) -> u32 {
    let mut max_bottom = f32::NEG_INFINITY;
    let mut count = 0u32;
    for (slot, span) in spans.iter_mut().enumerate() {
        if span.1.is_finite() && span.2.is_finite() {
            max_bottom = max_bottom.max(span.2);
        } else {
            unbounded.push(slot as u32);
            count += 1;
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
    count
}

/// Record a completed child's band in its parent's span list and widen the parent's band.
#[inline]
fn fold_into_parent(
    stack: &mut [Frame],
    scratch: &mut Vec<Span>,
    id: FragmentId,
    top: f32,
    bottom: f32,
) {
    if let Some(parent) = stack.last_mut() {
        scratch.push((id, top - parent.y, bottom - parent.y));
        parent.top = parent.top.min(top);
        parent.bottom = parent.bottom.max(bottom);
    }
}

/// One fragment's subtree band on the query axis, plus whether its subtree is transformed.
#[inline]
fn band(
    tree: &FragmentTree,
    id: FragmentId,
    fragment: &Fragment,
    y: f32,
    ancestor_transformed: bool,
    has_transforms: bool,
) -> (f32, f32, bool) {
    let transformed = ancestor_transformed || (has_transforms && has_transform(tree, id));
    let border = fragment.border_rect;
    let ink = fragment.ink_overflow(tree);
    let plain =
        ink.x == 0.0 && ink.y == 0.0 && ink.width == border.width && ink.height == border.height;
    let (dy, height) = if plain {
        (0.0, border.height)
    } else {
        extent(ink, border)
    };
    // Positioned and clipped boxes stay at their layout offset on scroll; their children
    // follow the query shift. Only fixed, sticky and transformed subtrees move on their own.
    let moving = transformed
        || fragment.is_fixed_position()
        || matches!(fragment.payload(), FragmentPayload::Sticky(_));
    if moving || !dy.is_finite() || !height.is_finite() {
        (f32::NEG_INFINITY, f32::INFINITY, transformed)
    } else {
        (y + dy, y + dy + height, transformed)
    }
}

/// Band offsets for a fragment whose ink overflow reaches past its own border box.
#[cold]
#[inline(never)]
fn extent(ink: PhysicalRect, border: PhysicalRect) -> (f32, f32) {
    if ink.width <= 0.0 || ink.height <= 0.0 {
        (0.0, border.height)
    } else if ink == border {
        (0.0, ink.height)
    } else {
        (ink.y, ink.height)
    }
}

#[cold]
#[inline(never)]
fn has_transform(tree: &FragmentTree, id: FragmentId) -> bool {
    tree.transform(id).is_some()
}

struct Frame {
    id: FragmentId,
    next: Option<FragmentId>,
    y: f32,
    top: f32,
    bottom: f32,
    spans_start: usize,
    transformed: bool,
}
