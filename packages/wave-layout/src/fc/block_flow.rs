// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a block keeps of its layout, so that it can be laid out again without its container, and
//! without the children in front of the first one that changed.

use std::rc::Rc;

use super::{
    has_evicted_in_band, is_as_laid_out, LayoutCtx, CACHE_FLAG_EVICTED, CACHE_FLAG_SHAPED,
    CACHE_FLAG_SOLID,
};
use crate::box_tree::{BoxKind, BoxNode, StyleId};
use crate::context::{ConstraintSpace, MarginStrut};
use crate::fragment::FragmentTree;
use crate::geometry::PhysicalRect;
use crate::style_extract::{BoxStyle, DisplayMode, LengthPctAuto, PositionKind};
use crate::{BoxId, FragmentId, LayoutCacheEntry};

/// Placing this many children again costs less than the memory for the state between them, which a
/// page would have for every block.
pub(super) const FEW_CHILDREN: usize = 8;

/// Everything that the place of the next child of a block depends on, and what the children so far
/// add up to. Floats are not part of it, so a block beside or with some cannot go on from here.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FlowState {
    pub(super) cursor: f32,
    pub(super) pending: MarginStrut,
    pub(super) collapse_top_open: bool,
    pub(super) collapsed_top: MarginStrut,
    pub(super) open_strut: MarginStrut,
    pub(super) bfc_block_offset: f32,
    pub(super) first_baseline: Option<f32>,
    pub(super) last_baseline: Option<f32>,
    pub(super) baseline_in_children: bool,
    pub(super) ink: PhysicalRect,
    pub(super) max: (f32, f32),
    pub(super) min: (f32, f32),
    pub(super) has_solid_child: bool,
}

/// The state in front of the last child and after it, where most changes are.
/// A block with few children has neither.
#[derive(Clone, Debug, Default)]
pub(crate) struct FlowEnds {
    pub(crate) before_last: Option<Rc<FlowState>>,
    pub(crate) end: Option<Rc<FlowState>>,
}

impl FlowEnds {
    /// The child that a block ends its baselines with got another one. The state in front of that
    /// child stays, and any other place in front of the last one is not known any more.
    pub(crate) fn set_last_baseline(&mut self, baseline: Option<f32>, is_last_child: bool) {
        if !is_last_child {
            self.before_last = None;
        }
        if let Some(end) = self.end.as_mut() {
            Rc::make_mut(end).last_baseline = baseline;
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BlockFlow {
    pub(crate) space: Rc<ConstraintSpace>,
    pub(crate) offset: f32,
    pub(crate) top_strut: MarginStrut,
    pub(crate) ends: FlowEnds,
}

impl BlockFlow {
    /// The space of the last layout. Text far from the screen gets no lines, and only the caller
    /// knows where the block is by now.
    pub(crate) fn space_at(&self, abs_block_y: f32) -> ConstraintSpace {
        ConstraintSpace {
            fragmentainer_offset: self.offset,
            top_strut: self.top_strut,
            abs_block_y,
            ..ConstraintSpace::clone(&self.space)
        }
    }
}

/// Where the layout of a block goes on. Without a next child, only the block itself is left, which
/// is the case after the last one was taken out.
#[derive(Clone, Debug)]
pub(crate) struct FlowStart {
    pub(crate) state: Rc<FlowState>,
    pub(crate) next: Option<BoxId>,
}

/// A block that is laid out in the fragment it has, around the fragments of its children. Only the
/// `fresh` ones get another layout, because nothing in the others changed.
#[derive(Debug)]
pub(crate) struct InPlace {
    pub(crate) block: BoxId,
    pub(crate) fragment: FragmentId,
    pub(crate) start: Option<FlowStart>,
    pub(crate) fresh: Vec<BoxId>,
    pub(crate) flags: u32,
    pub(crate) needs_pass: bool,
}

/// Fragments in a child that is laid out once more because its old layout does not fit any more.
/// For a larger one a pass is better, as that can reuse what is in it.
const MAX_SMALL_CHILD: usize = 256;

/// Whether the last layout of a child is the one that it would get now. It must not have done
/// anything to the boxes around it either, as nobody would do that again.
fn fits_in_place(
    tree: &FragmentTree,
    id: FragmentId,
    entry: &LayoutCacheEntry,
    space: &ConstraintSpace,
) -> bool {
    let is_missing_lines = entry.flags & CACHE_FLAG_EVICTED != 0
        && space.keeps_inline_block(space.abs_block_y, entry.height)
        && has_evicted_in_band(tree, id, space);
    let is_plain = entry.flags & !(CACHE_FLAG_EVICTED | CACHE_FLAG_SHAPED | CACHE_FLAG_SOLID) == 0;
    is_plain && !is_missing_lines && is_as_laid_out(tree, id, entry)
}

/// Whether the block is as high in this space whatever is in it. A trial layout that comes to such
/// a height has not read the content.
pub(crate) fn has_given_height(node: &BoxNode, style: &BoxStyle, space: &ConstraintSpace) -> bool {
    let is_fixed = |height: LengthPctAuto| matches!(height, LengthPctAuto::Px(_));
    let limits = [style.min_height, style.max_height];
    let has_own_height = is_fixed(style.height)
        && limits
            .into_iter()
            .all(|limit| limit.is_auto() || is_fixed(limit));
    matches!(node.kind, BoxKind::Block | BoxKind::Flex | BoxKind::Grid)
        && (space.used_block.is_some() || has_own_height)
}

impl LayoutCtx<'_> {
    /// The fragment in which `box_id` is laid out in place, and where to go on in it. All other
    /// boxes get a new one.
    pub(super) fn take_flow_start(
        &mut self,
        box_id: BoxId,
    ) -> Option<(FragmentId, Option<FlowStart>)> {
        let in_place = self.in_place.as_mut()?;
        (in_place.block == box_id).then(|| (in_place.fragment, in_place.start.take()))
    }

    /// Keep what another layout of the block needs. The caller has seen that no float, column or
    /// box that waits for an ancestor has a part in this one.
    #[inline(never)]
    pub(super) fn keep_flow(
        &mut self,
        box_id: BoxId,
        fragment: FragmentId,
        space: &ConstraintSpace,
        ends: FlowEnds,
    ) {
        let Some(node) = self.boxes.get(box_id) else {
            return;
        };
        let style = self.boxes.style_by_id(node.style_id);
        let is_plain = node.kind == BoxKind::Block
            && style.display != DisplayMode::ListItem
            && style.position != PositionKind::Sticky
            && !space.orthogonal
            && space.fragmentainer_block_size.is_none();
        if is_plain && self.cache_enabled && !self.suppress_cache && !self.boxes.has_ruby() {
            self.fragments.keep_flow(fragment, space, ends);
        }
    }

    /// The child of a block that is laid out in place, if it is already as it should be. A trial
    /// layout must not get it, since that would throw it away.
    pub(super) fn kept_child(
        &mut self,
        box_id: BoxId,
        cache_hash: u64,
        space: &ConstraintSpace,
    ) -> Option<FragmentId> {
        let in_place = self.in_place.as_mut()?;
        let is_child = self.boxes.get(box_id)?.parent == Some(in_place.block);
        if !is_child || self.suppress_cache || in_place.fresh.contains(&box_id) {
            return None;
        }
        #[cfg(test)]
        crate::fragment_visits::visit();
        let id = self.cache.last_fragment(box_id);
        let entry = self.cache.lookup(box_id, cache_hash);
        let fits = |entry: &LayoutCacheEntry| {
            let id = entry.prev_frag_id;
            id.is_some_and(|id| fits_in_place(self.fragments, id, entry, space))
        };
        if let Some(entry) = entry.filter(fits) {
            self.last_block_is_solid = entry.flags & CACHE_FLAG_SOLID != 0;
            self.cache_hits += 1;
            return id;
        }
        let is_small = id.is_some_and(|id| self.fragments.has_at_most(id, MAX_SMALL_CHILD));
        if is_small {
            return None;
        }
        in_place.needs_pass = true;
        id
    }

    /// The flags for the cached layout of `box_id`. A block that is laid out in place adds those of
    /// its new children to the ones it had, as a look at all fragments in it would take too long.
    pub(super) fn flags_of_layout(&mut self, box_id: BoxId, fragment: FragmentId) -> u32 {
        let own = self.in_place.as_ref();
        let own = own.filter(|in_place| in_place.block == box_id);
        if let Some(in_place) = own {
            return in_place.flags;
        }
        let flags = self.subtree_flags(fragment);
        let parent = self.boxes.get(box_id).and_then(|node| node.parent);
        if let Some(in_place) = self.in_place.as_mut() {
            if parent == Some(in_place.block) {
                in_place.flags |= flags;
            }
        }
        flags
    }

    /// Note that a trial layout read this box, whose height can follow from what is in it. A layout
    /// in place does not repeat trials, so it has to stay away from such a box.
    pub(super) fn note_trial(&mut self, box_id: BoxId, style: StyleId, space: &ConstraintSpace) {
        let is_trial = self.suppress_cache || self.is_trying;
        if !is_trial || self.is_rerun {
            return;
        }
        let Some(node) = self.boxes.get(box_id) else {
            return;
        };
        if !has_given_height(node, self.boxes.style_by_id(style), space) {
            self.cache.measures.note_open_trial(box_id);
        }
    }
}
