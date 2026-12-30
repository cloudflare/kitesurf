// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the layout of a box does to the boxes around it, so that reusing it can do the same again.
//! Where that may not have the result of a new layout, the box is laid out again.

use rustc_hash::FxHashMap;

use super::{replaced_oof, LayoutCtx, CACHE_FLAG_EVICTED, CACHE_FLAG_UNRESOLVED_OOF};
use crate::box_tree::{is_inline_level_box, BoxKind};
use crate::context::{ConstraintSpace, ExclusionSpace, FloatExclusion, MarginStrut, OofCandidate};
use crate::fragment::{Fragment, FragmentPayload, FragmentTree, SubtreeFlags};
use crate::style_extract::{FloatSide, LengthPctAuto, OverflowMode, PositionKind};
use crate::{BoxId, FragmentId};

/// Every box on the way to the containing block keeps the list, so this bounds the memory that
/// deep pages with thousands of such boxes take. A layout with a longer one is not reused.
const MAX_PENDING: usize = 1024;

/// Positions on the grid that layout rounds to add up without error below this limit, where they
/// use all bits of the number.
const EXACT_LIMIT: f32 = 131_072.0;

/// Where a box starts in its block formatting context, as far as the places of its floats depend
/// on it. The key of the cached layout has the inline offsets.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FloatPlace {
    block: f32,
    top_strut: MarginStrut,
    mirror: Option<f32>,
    /// Whether all floats before the box end above it and stay there. Its own floats are then where
    /// they would be if it was the first with any.
    is_clear: bool,
}

/// The floats a box added to the formatting context around it, where they were for `place`. A
/// copy keeps the place of the layout itself, so copies of copies add no rounding errors.
#[derive(Clone, Debug)]
pub(crate) struct LeftFloats {
    place: FloatPlace,
    block_size: f32,
    floats: Vec<FloatExclusion>,
}

/// How a caller that takes the floats of a reused box and `try_reuse_cached` work together: the
/// fragment it can take them from, and the copy that was made of it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FloatReplay {
    allowed: Option<FragmentId>,
    copy: Option<FragmentId>,
}

fn is_on_grid(value: f32) -> bool {
    value.abs() < EXACT_LIMIT && (value * 64.0).fract() == 0.0
}

impl LeftFloats {
    /// How far the floats move for a box at `place`, if they move along with it. Away from the
    /// grid a rounding error could put a line beside a float that ends right above it.
    fn shift_to(&self, place: &FloatPlace) -> Option<f32> {
        let from = &self.place;
        if from.top_strut != place.top_strut || from.mirror != place.mirror {
            return None;
        }
        if from.block == place.block {
            return Some(0.0);
        }
        let rects = self.floats.iter().map(|float| float.rect);
        let blocks = rects.flat_map(|rect| [rect.origin.block, rect.size.block]);
        let is_exact = [from.block, place.block, self.block_size]
            .into_iter()
            .chain(blocks)
            .all(is_on_grid);
        is_exact.then_some(place.block - from.block)
    }
}

/// Give `pending` the fragments that took the place of those they count from, or `None` if one has
/// no such fragment. A list with a box missing would lose that box.
pub(crate) fn copy_pending(
    pending: &[OofCandidate],
    copies: &FxHashMap<FragmentId, FragmentId>,
) -> Option<Vec<OofCandidate>> {
    let copy = |candidate: &OofCandidate| {
        let origin = copies.get(&candidate.origin?).copied();
        origin.map(|_| OofCandidate {
            origin,
            ..*candidate
        })
    };
    pending.iter().map(copy).collect()
}

/// Give `pending` the ids that their boxes have in a new box tree. Returns false if one of them is
/// gone, and with it the layout that the list belongs to.
pub(crate) fn renumber_pending(
    pending: &mut [OofCandidate],
    new_id: impl Fn(BoxId) -> Option<BoxId>,
) -> bool {
    pending.iter_mut().all(|candidate| {
        candidate.inline_cb_owner = candidate.inline_cb_owner.and_then(&new_id);
        let id = new_id(candidate.box_id);
        candidate.box_id = id.unwrap_or(candidate.box_id);
        id.is_some()
    })
}

impl LayoutCtx<'_> {
    /// Keep the out-of-flow boxes that `root` leaves to its ancestors. They are the last ones in
    /// the queue, and the only ones there that belong to a box inside of it.
    pub(super) fn keep_pending(&mut self, root: FragmentId) {
        let Some(root_box) = self.fragments.get(root).map(|fragment| fragment.box_id) else {
            return;
        };
        let queue = &self.oof_candidates;
        let own = queue.iter().rev().take(MAX_PENDING + 1);
        let count = own
            .take_while(|candidate| self.is_box_within(candidate.box_id, root_box))
            .count();
        let pending = &queue[queue.len() - count..];
        let is_complete = count <= MAX_PENDING
            && pending.iter().all(|candidate| {
                let origin = candidate.origin;
                origin.is_some_and(|origin| self.is_linked_within(origin, root))
            });
        if count > 0 && is_complete {
            let pending = pending.to_vec();
            self.fragments.keep_pending(root, pending);
        }
    }

    fn is_box_within(&self, id: BoxId, ancestor: BoxId) -> bool {
        let parent = |&id: &BoxId| self.boxes.get(id)?.parent;
        std::iter::successors(parent(&id), parent).any(|id| id == ancestor)
    }

    /// Whether a copy of `root` has a copy of `origin`. Boxes in evicted text have a parent, but
    /// are not among its children, and are copied without their contents.
    fn is_linked_within(&self, origin: FragmentId, root: FragmentId) -> bool {
        let mut current = origin;
        while current != root {
            let parent = self.fragments.get(current).and_then(|child| child.parent);
            let Some(parent) = parent else {
                return false;
            };
            let payload = self.fragments.get(parent).map(Fragment::payload);
            if matches!(payload, Some(FragmentPayload::EvictedInline { .. })) {
                return false;
            }
            current = parent;
        }
        true
    }

    /// Whether `replay` can do for a copy of `id` what its layout did around it. This only looks,
    /// because most of what it checks would be lost with a copy that cannot be used.
    pub(super) fn can_replay(&self, prev: &FragmentTree, id: FragmentId, flags: u32) -> bool {
        let has_pending = flags & CACHE_FLAG_UNRESOLVED_OOF != 0;
        let has_floats = flags & SubtreeFlags::CONTAINS_UNCONTAINED_FLOAT != 0;
        let payload = prev.get(id).map(Fragment::payload);
        let has_sticky = flags & SubtreeFlags::CONTAINS_STICKY != 0
            || matches!(payload, Some(FragmentPayload::Sticky(_)));
        // The copy of a text without lines lacks what is in its boxes, and a box anywhere on the
        // page can look for an anchor there.
        let has_evicted = flags & CACHE_FLAG_EVICTED != 0;
        let box_id = prev.get(id).map(|fragment| fragment.box_id);
        let anchors = self.anchors.get().filter(|_| has_evicted).zip(box_id);
        let loses_anchor = anchors.is_some_and(|(anchors, id)| anchors.is_around_anchor(id));
        !loses_anchor
            && (!has_pending || prev.pending(id).is_some())
            && (!has_floats || self.float_replay.allowed == Some(id))
            && (!has_sticky || self.can_stick_again(prev, id))
    }

    /// Do for `root`, the first of the `copied` fragments, what its layout did around it. Returns
    /// false without having done anything if the copy lacks something for that.
    pub(super) fn replay(
        &mut self,
        root: FragmentId,
        flags: u32,
        copied: &[(FragmentId, FragmentId)],
    ) -> bool {
        if flags & CACHE_FLAG_UNRESOLVED_OOF != 0 {
            let Some(pending) = self.fragments.pending(root) else {
                return false;
            };
            self.oof_candidates.extend_from_slice(pending);
        }
        if flags & SubtreeFlags::CONTAINS_UNCONTAINED_FLOAT != 0 {
            self.float_replay.copy = Some(root);
        }
        if flags & SubtreeFlags::CONTAINS_STICKY != 0 {
            let root_box = self.fragments.get(root).map(|fragment| fragment.box_id);
            let sticks_itself = root_box.is_some_and(|id| self.is_grid_item(id));
            let copies = copied.iter().map(|&(_, id)| id);
            for id in copies.filter(|&id| id != root || sticks_itself) {
                self.stick_again(id, root);
            }
        }
        true
    }
}

impl LayoutCtx<'_> {
    /// Lay out a child of a block, whose floats can reach into what follows it. Reusing the child
    /// adds the floats that its layout added, moved along with it.
    pub(crate) fn layout_among_floats(
        &mut self,
        box_id: BoxId,
        space: &ConstraintSpace,
        exclusions: &mut ExclusionSpace,
    ) -> FragmentId {
        let before = exclusions.len();
        let place = FloatPlace {
            block: space.fragmentainer_offset,
            top_strut: space.top_strut,
            mirror: exclusions.mirror_axis(),
            is_clear: exclusions.ends_above(space.fragmentainer_offset),
        };
        let replay = FloatReplay {
            allowed: self.replayable_floats(box_id, &place),
            copy: None,
        };
        let outer = std::mem::replace(&mut self.float_replay, replay);
        let fragment = self.layout_child(box_id, space, exclusions);
        let replay = std::mem::replace(&mut self.float_replay, outer);
        if replay.copy == Some(fragment) {
            self.replay_floats(fragment, &place, exclusions);
        } else if exclusions.len() > before {
            self.keep_left_floats(fragment, place, space, before, exclusions);
        }
        fragment
    }

    /// The fragment of `box_id` in the last tree whose floats would be the same at `place`. The
    /// constraints can differ, so the cache still decides whether it is the one to use.
    #[inline(never)]
    fn replayable_floats(&self, box_id: BoxId, place: &FloatPlace) -> Option<FragmentId> {
        let prev = self.prev_fragments.filter(|prev| prev.has_left_floats())?;
        let id = self.cache.last_fragment(box_id)?;
        let fits = prev.left_floats(id)?.shift_to(place).is_some();
        (fits && place.is_clear).then_some(id)
    }

    #[inline(never)]
    fn replay_floats(
        &mut self,
        fragment: FragmentId,
        place: &FloatPlace,
        exclusions: &mut ExclusionSpace,
    ) {
        let Some(left) = self.fragments.left_floats(fragment) else {
            return;
        };
        if let Some(shift) = left.shift_to(place) {
            exclusions.add_settled(&left.floats, shift);
        }
    }

    /// Keep the floats after the first `before` ones. If a margin can still move one of them, its
    /// place is not known yet, and then the box cannot be reused.
    #[inline(never)]
    fn keep_left_floats(
        &mut self,
        fragment: FragmentId,
        place: FloatPlace,
        space: &ConstraintSpace,
        before: usize,
        exclusions: &ExclusionSpace,
    ) {
        let is_known = place.is_clear && exclusions.is_settled();
        let Some(rect) = self.fragments.get(fragment).map(|child| child.border_rect) else {
            return;
        };
        if !is_known {
            return;
        }
        let left = LeftFloats {
            place,
            block_size: if space.writing_mode.is_vertical() {
                rect.width
            } else {
                rect.height
            },
            floats: exclusions.floats_from(before).to_vec(),
        };
        self.fragments.keep_left_floats(fragment, left);
    }
}

impl LayoutCtx<'_> {
    /// Whether every sticky box in `root` is stuck in it, or can be stuck again to what is outside.
    /// The container of a sticky `root` does that itself, unless it is a grid.
    fn can_stick_again(&self, prev: &FragmentTree, root: FragmentId) -> bool {
        let Some(root_box) = prev.get(root).map(|fragment| fragment.box_id) else {
            return false;
        };
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(fragment) = prev.get(id) else {
                return false;
            };
            stack.extend(prev.children(id));
            if !matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
                continue;
            }
            let can_stick = if id == root && !self.is_grid_item(root_box) {
                self.is_stuck_by_container(root_box)
            } else {
                self.is_stuck_within(fragment.box_id, root_box).is_some()
            };
            if !can_stick {
                return false;
            }
        }
        true
    }

    /// A grid leaves the constraint of a sticky item to the item. By then the grid has a fragment
    /// with its size, so the constraint is the one that a block would record.
    fn is_grid_item(&self, id: BoxId) -> bool {
        self.parent_kind(id) == Some(BoxKind::Grid)
    }

    fn parent_kind(&self, id: BoxId) -> Option<BoxKind> {
        let parent = self.boxes.get(id)?.parent?;
        Some(self.boxes.get(parent)?.kind)
    }

    /// Whether the container of an in-flow `sticky` box is in the tree when the constraint is
    /// recorded. In any other kind, the box takes sizes from whatever is laid out by then.
    fn is_stuck_by_container(&self, sticky: BoxId) -> bool {
        let boxes = self.boxes;
        let Some(node) = boxes.get(sticky) else {
            return false;
        };
        let style = boxes.style_by_id(node.style_id);
        let is_in_flow_block = matches!(node.kind, BoxKind::Block | BoxKind::Flex | BoxKind::Grid)
            && style.position == PositionKind::Sticky
            && style.float == FloatSide::None
            && !is_inline_level_box(node.kind, style.display);
        let parent = node.parent.and_then(|parent| boxes.get(parent));
        is_in_flow_block
            && parent.is_some_and(|parent| {
                let is_block = matches!(
                    parent.kind,
                    BoxKind::Block
                        | BoxKind::AnonymousBlock
                        | BoxKind::InlineBlock
                        | BoxKind::TableCell
                        | BoxKind::TableCaption
                        | BoxKind::Flex
                        | BoxKind::Grid
                );
                is_block && !self.is_fieldset(parent.node_id)
            })
    }

    /// A fieldset lays out its legend on its own, like a container that is not a block.
    /// Which child that is would take a search.
    pub(super) fn is_fieldset(&self, node: Option<wave_dom::NodeId>) -> bool {
        let Some((doc, node)) = self.doc.zip(node) else {
            return false;
        };
        doc.element(node)
            .is_some_and(|element| &**doc.tag_name(element) == "fieldset")
    }

    /// Whether the boxes that `sticky` sticks to are in `root`. `None` if only some of them are, or
    /// if its constraint depends on more than their fragments and its own style.
    fn is_stuck_within(&self, sticky: BoxId, root: BoxId) -> Option<bool> {
        let node = self.boxes.get(sticky)?;
        let is_part = is_table_part(node.kind);
        if !is_part && !self.is_stuck_by_container(sticky) {
            return None;
        }
        let port = |horizontal| replaced_oof::scroll_container_box(self, sticky, horizontal);
        let vertical = port(false);
        let horizontal = if is_part {
            vertical
        } else {
            port(true).or(vertical)
        };
        let is_inside = |port: Option<BoxId>| {
            port.is_some_and(|port| port == root || self.is_box_within(port, root))
        };
        let clips_inside = vertical.is_none() && is_inside(self.clipping_box(sticky));
        if clips_inside || is_inside(vertical) != is_inside(horizontal) {
            return None;
        }
        // With insets on both sides, one gives way to the size of the box and to the direction
        // of its container, and neither is kept with the constraint.
        let [top, right, bottom, left] = self.boxes.style_by_id(node.style_id).inset();
        let are_set = |a: LengthPctAuto, b: LengthPctAuto| !a.is_auto() && !b.is_auto();
        let gives_way = are_set(top, bottom) || are_set(left, right);
        (is_inside(vertical) || !gives_way).then_some(is_inside(vertical))
    }

    /// The box that `scroll_container_fragment` finds first. Unlike the port of a sticky box, it
    /// may clip without being able to scroll.
    fn clipping_box(&self, box_id: BoxId) -> Option<BoxId> {
        let mut current = self.boxes.get(box_id)?.parent;
        while let Some(ancestor) = current {
            let node = self.boxes.get(ancestor)?;
            let style = self.boxes.style_by_id(node.style_id);
            let is_visible = style.overflow_x == OverflowMode::Visible
                && style.overflow_y == OverflowMode::Visible;
            if !is_visible || style.clips_paint_contain() {
                return Some(ancestor);
            }
            current = self.containing_block_parent(node.parent, style);
        }
        None
    }

    /// Resolve the constraint of a copied sticky box against what is around the copy. One that is
    /// stuck inside of `root` was copied with everything that it depends on.
    fn stick_again(&mut self, id: FragmentId, root: FragmentId) {
        let (Some(fragment), Some(root)) = (self.fragments.get(id), self.fragments.get(root))
        else {
            return;
        };
        let FragmentPayload::Sticky(index) = fragment.payload() else {
            return;
        };
        let (sticky, root_box) = (fragment.box_id, root.box_id);
        if self.is_stuck_within(sticky, root_box) != Some(false) {
            return;
        }
        let boxes = self.boxes;
        let (Some(style), Some(old)) = (boxes.style(sticky), self.fragments.sticky(index)) else {
            return;
        };
        // A flex container does not look for boxes that clip without scrolling.
        // What sticks in one is stuck to the viewport then.
        let is_flex_item = self.parent_kind(sticky) == Some(BoxKind::Flex);
        let clipping = (!is_flex_item).then(|| self.scroll_container_fragment(sticky));
        let constraint = replaced_oof::sticky_constraint(
            self,
            id,
            style,
            old.containing_block,
            old.containing_block_fragment,
            clipping.flatten(),
        );
        self.fragments.set_sticky(index, constraint);
    }
}

pub(super) fn is_table_part(kind: BoxKind) -> bool {
    matches!(
        kind,
        BoxKind::TableCell
            | BoxKind::Table
            | BoxKind::TableRow
            | BoxKind::TableRowGroup
            | BoxKind::TableHeaderGroup
            | BoxKind::TableFooterGroup
    )
}
