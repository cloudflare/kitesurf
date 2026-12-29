// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use crate::box_tree::{BoxChildren, BoxTree};
use crate::fc::LayoutCtx;
use crate::sort::sort_keyed;
use crate::style_extract::PositionKind;
use crate::{BoxId, FragmentId};

/// A laid-out box that is not linked under its containing block yet. The box is kept because
/// the fragment of an anonymous table wrapper names the table inside it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PlacedOof {
    pub(crate) fragment: FragmentId,
    pub(crate) box_id: BoxId,
}

struct Sibling {
    fragment: FragmentId,
    box_id: BoxId,
    owns_layer: bool,
}

/// Preorder place of a box. Out-of-flow descendants before `lead_end` go ahead of an in-flow
/// box, because nothing positioned inside it has to paint below them yet.
#[derive(Clone, Copy)]
struct Slot {
    position: u32,
    lead_end: u32,
}

impl Slot {
    fn leaf(position: u32) -> Self {
        Self {
            position,
            lead_end: position,
        }
    }
}

struct Frame<'a> {
    box_id: BoxId,
    children: BoxChildren<'a>,
    needs_lead: bool,
    lead_end: Option<u32>,
}

impl<'a> Frame<'a> {
    fn new(boxes: &'a BoxTree, box_id: BoxId, needs_lead: bool) -> Self {
        Self {
            box_id,
            children: boxes.children(box_id),
            needs_lead,
            lead_end: None,
        }
    }
}

/// Link `placed` where inserting each box before the first sibling it precedes would put it.
/// A sibling reduces to one position bound, so no box has to scan the others.
pub(crate) fn attach_in_tree_order(
    ctx: &mut LayoutCtx<'_>,
    cb_fragment: FragmentId,
    placed: &[PlacedOof],
) {
    let Some(cb_box) = ctx.fragments.get(cb_fragment).map(|f| f.box_id) else {
        return;
    };
    if placed.is_empty() {
        return;
    }
    let siblings = linked_siblings(ctx, cb_fragment);
    if let ([], [only]) = (siblings.as_slice(), placed) {
        ctx.fragments.append_child(cb_fragment, only.fragment);
        return;
    }
    let slots = number_boxes(ctx, cb_box, &siblings, placed);
    let end = siblings.len();
    let (mut last, mut highest) = (0, 0);
    let mut bounds = Vec::with_capacity(end);
    for sibling in &siblings {
        last = slots.get(&sibling.box_id).map_or(0, |slot| {
            if sibling.owns_layer {
                slot.position
            } else {
                slot.lead_end
            }
        });
        highest = last.max(highest);
        bounds.push(highest);
    }
    // Siblings can be out of tree order, as flex `order` makes them. A box that does not
    // precede the last child then goes to the end even if an earlier sibling follows it.
    let mut tail = last;
    let mut inserts = Vec::with_capacity(placed.len());
    for oof in placed {
        let position = slots
            .get(&oof.box_id)
            .map_or(u32::MAX, |slot| slot.position);
        let index = if position >= tail {
            end
        } else {
            bounds.partition_point(|&bound| bound <= position)
        };
        if index == end {
            tail = tail.max(position);
        }
        inserts.push((index, position, oof.fragment));
    }
    sort_keyed(&mut inserts, &mut |insert| (insert.0, insert.1 as usize));
    let mut inserts = inserts.into_iter().peekable();
    let mut children = Vec::with_capacity(end + placed.len());
    for (index, sibling) in siblings.iter().enumerate() {
        while let Some((_, _, fragment)) = inserts.next_if(|insert| insert.0 == index) {
            children.push(fragment);
        }
        children.push(sibling.fragment);
    }
    children.extend(inserts.map(|(_, _, fragment)| fragment));
    ctx.fragments.set_children(cb_fragment, &children);
}

fn linked_siblings(ctx: &LayoutCtx<'_>, cb_fragment: FragmentId) -> Vec<Sibling> {
    ctx.fragments
        .children(cb_fragment)
        .filter_map(|id| {
            let fragment = ctx.fragments.get(id)?;
            Some(Sibling {
                fragment: id,
                box_id: fragment.box_id,
                owns_layer: fragment.is_positioned() || fragment.is_stacking_context(),
            })
        })
        .collect()
}

/// Number the boxes that order `placed` among `siblings`, entering only their ancestors, so
/// nested containing blocks do not walk each other's contents again.
fn number_boxes(
    ctx: &LayoutCtx<'_>,
    cb_box: BoxId,
    siblings: &[Sibling],
    placed: &[PlacedOof],
) -> FxHashMap<BoxId, Slot> {
    let boxes = ctx.boxes;
    let ordered_count = siblings.len() + placed.len();
    let mut wanted = FxHashSet::with_capacity_and_hasher(ordered_count + 1, FxBuildHasher);
    wanted.insert(cb_box);
    let ordered = siblings
        .iter()
        .map(|sibling| sibling.box_id)
        .chain(placed.iter().map(|oof| oof.box_id))
        .inspect(|&box_id| {
            wanted.insert(box_id);
        });
    let branches = ancestors_below(boxes, cb_box, ordered);
    wanted.reserve(branches.len());
    wanted.extend(branches.iter().copied());
    let mut waiting: FxHashSet<BoxId> = placed.iter().map(|oof| oof.box_id).collect();
    let mut slots = FxHashMap::with_capacity_and_hasher(wanted.len(), FxBuildHasher);
    let mut position = 0u32;
    slots.insert(cb_box, Slot::leaf(position));
    // The containing block's own box is a sibling when a table or a sticky box wraps its
    // in-flow content in a second fragment.
    let wraps_content = siblings.iter().any(|sibling| sibling.box_id == cb_box);
    let mut open = vec![Frame::new(boxes, cb_box, wraps_content)];
    while let Some(frame) = open.last_mut() {
        let Some(child) = frame.children.next() else {
            close_frame(ctx, &mut open, &mut slots, position + 1);
            continue;
        };
        position += 1;
        waiting.remove(&child);
        if wanted.contains(&child) {
            slots.insert(child, Slot::leaf(position));
        }
        if branches.contains(&child) {
            open.push(Frame::new(boxes, child, true));
            continue;
        }
        let undecided = frame.needs_lead && frame.lead_end.is_none() && !waiting.is_empty();
        if undecided && subtree_has_positioned(ctx, child) {
            frame.lead_end = Some(position + 1);
        }
    }
    slots
}

fn close_frame(
    ctx: &LayoutCtx<'_>,
    open: &mut Vec<Frame<'_>>,
    slots: &mut FxHashMap<BoxId, Slot>,
    end: u32,
) {
    let Some(closed) = open.pop() else {
        return;
    };
    let start = slots
        .get(&closed.box_id)
        .map_or(end, |slot| slot.position + 1);
    if let Some(slot) = slots.get_mut(&closed.box_id) {
        slot.lead_end = closed.lead_end.unwrap_or(end);
    }
    let Some(parent) = open.last_mut() else {
        return;
    };
    if parent.lead_end.is_none() {
        // A positioned box paints before the boxes it holds, so it ends the lead at its start.
        parent.lead_end = if paints_in_positioned_layer(ctx, closed.box_id) {
            Some(start)
        } else {
            closed.lead_end
        };
    }
}

fn ancestors_below(
    boxes: &BoxTree,
    cb_box: BoxId,
    ordered: impl Iterator<Item = BoxId>,
) -> FxHashSet<BoxId> {
    let mut ancestors = FxHashSet::default();
    for mut current in ordered {
        while current != cb_box {
            let Some(parent) = boxes.get(current).and_then(|node| node.parent) else {
                break;
            };
            if !ancestors.insert(parent) {
                break;
            }
            current = parent;
        }
    }
    ancestors
}

fn subtree_has_positioned(ctx: &LayoutCtx<'_>, root: BoxId) -> bool {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if paints_in_positioned_layer(ctx, id) {
            return true;
        }
        stack.extend(ctx.boxes.children(id));
    }
    false
}

fn paints_in_positioned_layer(ctx: &LayoutCtx<'_>, box_id: BoxId) -> bool {
    let Some(style) = ctx.boxes.style(box_id) else {
        return false;
    };
    match style.position {
        PositionKind::Relative | PositionKind::Sticky => true,
        PositionKind::Absolute | PositionKind::Fixed => false,
        PositionKind::Static => ctx.creates_stacking_context(box_id),
    }
}

#[cfg(test)]
mod tests;
