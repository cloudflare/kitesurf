// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-parent child subtree bounds for skipping off-viewport work in paint and hit tests.

use crate::fragment::{Fragment, FragmentPayload, FragmentTree};
use crate::geometry::PhysicalRect;
use crate::FragmentId;

pub(crate) const INDEX_CHILD_THRESHOLD: usize = 4;

/// A frame whose span block was not reserved, because it has too few children to index.
const NO_BLOCK: u32 = u32::MAX;

/// One child's band inside its parent: (child, suffix min top, prefix max bottom).
type Span = (FragmentId, f32, f32);

/// First index whose predicate is false, in `O(log n)` selects and no data-dependent branch.
/// The probe sequence matches `slice::partition_point` for every input, partitioned or not,
/// so callers keep bit-identical results while LLVM emits a `select` per step.
#[inline]
pub fn branchless_partition_point<T>(slice: &[T], pred: impl Fn(&T) -> bool) -> usize {
    let mut base = 0usize;
    let mut len = slice.len();
    while len > 1 {
        let half = len / 2;
        let mid = base + half;
        let hit = slice.get(mid).is_some_and(&pred);
        base = if hit { mid } else { base };
        len -= half;
    }
    let tail = len == 1 && slice.get(base).is_some_and(&pred);
    base + usize::from(tail)
}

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
        let lo = branchless_partition_point(self.spans, |span| span.2 < top);
        let hi = branchless_partition_point(self.spans, |span| span.1 <= bottom);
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
    /// A tree with more indexed parents than a slot holds falls back to walking every child.
    slots: Vec<u16>,
    /// Every indexed parent's spans, back to back.
    spans: Vec<Span>,
    /// Slots, relative to their parent's spans, whose subtree always moves.
    unbounded: Vec<u32>,
    entries: Vec<Entry>,
}

impl ChildIndex {
    pub fn get(&self, parent: FragmentId) -> Option<ParentIndex<'_>> {
        let slot = u32::from(*self.slots.get(parent.index() as usize)?);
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

    /// Clear the slots of fragments that the tree freed, whose ids it may hand out again.
    pub fn forget(&mut self, ids: impl Iterator<Item = FragmentId>) {
        for id in ids {
            self.forget_one(id);
        }
    }

    /// Clear one parent's slot, whose children or their bands changed.
    pub fn forget_one(&mut self, id: FragmentId) {
        if let Some(slot) = self.slots.get_mut(id.index() as usize) {
            *slot = 0;
        }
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
        let mut slots = vec![0u16; tree.slot_count()];
        let mut spans: Vec<Span> = Vec::with_capacity(node_count / 4);
        let mut unbounded: Vec<u32> = Vec::new();
        let mut entries: Vec<Entry> = Vec::with_capacity(node_count / 16);
        let mut stack: Vec<Frame> = Vec::with_capacity(node_count.min(64));
        let root_y = root_fragment.border_rect.y;
        let (top, bottom, transformed) =
            band(tree, root, root_fragment, root_y, false, has_transforms);
        let (block, reserved) = reserve_block(&mut spans, tree, root_fragment.first_child);
        stack.push(Frame {
            id: root,
            next: root_fragment.first_child,
            y: root_y,
            top,
            bottom,
            block,
            reserved,
            filled: 0,
            transformed,
        });
        loop {
            let Some(top_frame) = stack.last_mut() else {
                break;
            };
            if let Some(child) = top_frame.next {
                let Some(fragment) = tree.get(child) else {
                    top_frame.next = None;
                    continue;
                };
                top_frame.next = fragment.next_sibling;
                let y = top_frame.y + fragment.border_rect.y;
                let ancestor_transformed = top_frame.transformed;
                let (top, bottom, transformed) = band(
                    tree,
                    child,
                    fragment,
                    y,
                    ancestor_transformed,
                    has_transforms,
                );
                if fragment.first_child.is_none() {
                    fold_into_parent(&mut stack, &mut spans, child, top, bottom);
                } else {
                    let (block, reserved) = reserve_block(&mut spans, tree, fragment.first_child);
                    stack.push(Frame {
                        id: child,
                        next: fragment.first_child,
                        y,
                        top,
                        bottom,
                        block,
                        reserved,
                        filled: 0,
                        transformed,
                    });
                }
                continue;
            }
            let Some(frame) = stack.pop() else {
                break;
            };
            let is_complete = frame.block != NO_BLOCK && frame.filled == frame.reserved;
            if is_complete && entries.len() < usize::from(u16::MAX) {
                let start = frame.block as usize;
                let unb_start = unbounded.len() as u32;
                let region = spans
                    .get_mut(start..start + frame.filled as usize)
                    .unwrap_or_default();
                let unb_len = normalize(region, &mut unbounded);
                let slot = entries.len() as u16 + 1;
                entries.push(Entry {
                    span_start: frame.block,
                    span_len: frame.filled,
                    unb_start,
                    unb_len,
                });
                if let Some(entry) = slots.get_mut(frame.id.index() as usize) {
                    *entry = slot;
                }
            }
            fold_into_parent(&mut stack, &mut spans, frame.id, frame.top, frame.bottom);
        }
        if spans.capacity() > spans.len() * 2 {
            spans.shrink_to_fit();
        }
        if entries.capacity() > entries.len() * 2 {
            entries.shrink_to_fit();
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

/// Reserve one parent's span block, one slot per child it has. A parent with too few children to
/// be worth indexing gets `NO_BLOCK` and reserves nothing.
fn reserve_block(
    spans: &mut Vec<Span>,
    tree: &FragmentTree,
    first_child: Option<FragmentId>,
) -> (u32, u32) {
    let mut count = 0u32;
    let mut next = first_child;
    while let Some(id) = next {
        let Some(fragment) = tree.get(id) else {
            break;
        };
        count += 1;
        next = fragment.next_sibling;
    }
    if count < INDEX_CHILD_THRESHOLD as u32 {
        return (NO_BLOCK, 0);
    }
    let Ok(start) = u32::try_from(spans.len()) else {
        return (NO_BLOCK, 0);
    };
    // Every reserved slot is overwritten before the frame is popped; the filler never reaches a
    // span that an entry names.
    spans.resize(
        start as usize + count as usize,
        (FragmentId::FIRST, f32::NEG_INFINITY, f32::INFINITY),
    );
    (start, count)
}

/// Record a completed child's band in its parent's span block and widen the parent's band.
#[inline]
fn fold_into_parent(
    stack: &mut [Frame],
    spans: &mut [Span],
    id: FragmentId,
    top: f32,
    bottom: f32,
) {
    if let Some(parent) = stack.last_mut() {
        if parent.block != NO_BLOCK {
            let slot = parent.block as usize + parent.filled as usize;
            if let Some(span) = spans.get_mut(slot) {
                *span = (id, top - parent.y, bottom - parent.y);
                parent.filled += 1;
            }
        }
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
    // A transformed ancestor already makes the whole subtree unbounded, whatever the ink is.
    if ancestor_transformed {
        return (f32::NEG_INFINITY, f32::INFINITY, true);
    }
    let transformed = has_transforms && tree.transform(id).is_some();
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
    // follow the query shift. Only fixed, sticky, anchored and transformed subtrees move on their
    // own.
    let moving = transformed
        || fragment.is_fixed_position()
        || fragment.is_anchored()
        || matches!(fragment.payload(), FragmentPayload::Sticky(_));
    if moving || !dy.is_finite() || !height.is_finite() {
        (f32::NEG_INFINITY, f32::INFINITY, transformed)
    } else {
        (y + dy, y + dy + height, transformed)
    }
}

/// Band offsets for a fragment whose ink overflow reaches past its own border box.
#[inline]
fn extent(ink: PhysicalRect, border: PhysicalRect) -> (f32, f32) {
    if ink.width <= 0.0 || ink.height <= 0.0 {
        (0.0, border.height)
    } else if ink == border {
        (0.0, ink.height)
    } else {
        (ink.y, ink.height)
    }
}

struct Frame {
    id: FragmentId,
    next: Option<FragmentId>,
    y: f32,
    top: f32,
    bottom: f32,
    /// Where this parent's span block starts, or `NO_BLOCK`.
    block: u32,
    /// How many slots that block has, and how many of them hold a span so far.
    reserved: u32,
    filled: u32,
    transformed: bool,
}
