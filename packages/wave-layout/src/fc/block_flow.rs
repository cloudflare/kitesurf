// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a block keeps of its layout, so that it can be laid out again without its container, and
//! without the children in front of the first one that changed.

use std::rc::Rc;

use style::selector_parser::PseudoElement;

use super::replaced_oof::PlacedOof;
use super::waiting::{PlacedBefore, PlacedBox, Waiting};
use super::cache::combine_cache_hash;
use super::{
    has_evicted_in_band, has_shaped_out_of_band, is_as_laid_out, LayoutCtx, CACHE_FLAG_EVICTED,
    CACHE_FLAG_SHAPED, CACHE_FLAG_SOLID, CACHE_FLAG_UNRESOLVED_OOF,
};
use crate::box_tree::{BoxKind, BoxNode, StyleId};
use crate::context::{ConstraintSpace, MarginStrut};
use crate::fragment::{FragmentPayload, FragmentTree, SubtreeFlags};
use crate::geometry::PhysicalRect;
use crate::style_extract::{BoxStyle, DisplayMode, LengthPctAuto, PositionKind, VerticalAlign};
use crate::{BoxId, FragmentId, LayoutCacheEntry};

/// Placing this many children again costs less than the memory for the state between them, which a
/// page would have for every block.
pub(super) const FEW_CHILDREN: usize = 8;

/// What a layout in place can deal with in a child that stays. Only floats do something to the
/// boxes around them that it would have to do again.
pub(crate) const KNOWN_FLAGS: u32 = CACHE_FLAG_EVICTED
    | CACHE_FLAG_SHAPED
    | CACHE_FLAG_SOLID
    | CACHE_FLAG_UNRESOLVED_OOF
    | SubtreeFlags::CONTAINS_STICKY;

/// What stays true of a block for the children that it keeps, wherever they go. All other flags
/// depend on how its layout ends.
pub(crate) const KEPT_FLAGS: u32 =
    CACHE_FLAG_EVICTED | CACHE_FLAG_SHAPED | SubtreeFlags::CONTAINS_STICKY;

/// Everything that the place of the next child of a block depends on, and what the children so far
/// add up to. Floats are not part of it, so a block beside or with some cannot go on from here.
#[derive(Clone, Debug)]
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
    pub(crate) waiting: Vec<Waiting>,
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

    fn renumber(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) -> bool {
        let states = [self.before_last.as_mut(), self.end.as_mut()];
        let mut states = states.into_iter().flatten();
        states.all(|state| {
            state.waiting.is_empty() || {
                let mut waiting = Rc::make_mut(state).waiting.iter_mut();
                waiting.all(|waiting| waiting.renumber(&new_id))
            }
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BlockFlow {
    pub(crate) space: Rc<ConstraintSpace>,
    pub(crate) offset: f32,
    pub(crate) ends: FlowEnds,
    /// The top strut and the boxes that waited for this block, only when either is not default.
    extra: Option<Box<FlowExtra>>,
}

/// The parts of a block's flow that most blocks do not have.
#[derive(Clone, Debug, Default)]
struct FlowExtra {
    top_strut: MarginStrut,
    placed: Box<[PlacedBox]>, // The boxes that waited for this block.
}

impl BlockFlow {
    pub(crate) fn new(
        space: Rc<ConstraintSpace>,
        offset: f32,
        top_strut: MarginStrut,
        ends: FlowEnds,
    ) -> Self {
        let extra = (top_strut != MarginStrut::default()).then(|| {
            Box::new(FlowExtra {
                top_strut,
                placed: Box::default(),
            })
        });
        Self {
            space,
            offset,
            ends,
            extra,
        }
    }

    pub(crate) fn top_strut(&self) -> MarginStrut {
        self.extra
            .as_ref()
            .map_or_else(MarginStrut::default, |extra| extra.top_strut)
    }

    /// The boxes that waited for this block.
    pub(crate) fn placed(&self) -> &[PlacedBox] {
        self.extra.as_ref().map_or(&[], |extra| &extra.placed)
    }

    pub(crate) fn set_placed(&mut self, placed: Box<[PlacedBox]>) {
        if placed.is_empty() && self.top_strut() == MarginStrut::default() {
            self.extra = None;
            return;
        }
        let extra = self
            .extra
            .get_or_insert_with(|| Box::new(FlowExtra::default()));
        extra.placed = placed;
    }

    /// Give all boxes that it names their ids in a new tree. Returns false if one of them is gone,
    /// since the block then has other content.
    pub(crate) fn renumber(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) -> bool {
        let are_there = self.extra.as_mut().is_none_or(|extra| {
            let mut placed = extra.placed.iter_mut();
            placed.all(|placed| {
                let id = new_id(placed.box_id);
                *placed = placed.with_box(id.unwrap_or(placed.box_id));
                id.is_some()
            })
        });
        ConstraintSpace::renumber_boxes(&mut self.space, &new_id);
        are_there && self.ends.renumber(&new_id)
    }

    /// The space of the last layout. Text far from the screen gets no lines, and only the caller
    /// knows where the block is by now.
    pub(crate) fn space_at(&self, abs_block_y: f32) -> ConstraintSpace {
        let mut space = ConstraintSpace {
            top_strut: self.top_strut(),
            abs_block_y,
            ..ConstraintSpace::clone(&self.space)
        };
        space.set_fragmentainer_offset(self.offset);
        space
    }
}

/// Where the layout of a block goes on. Without a next child, only the block itself is left, which
/// is the case after the last one was taken out.
#[derive(Clone, Debug)]
pub(crate) struct FlowStart {
    pub(crate) state: Rc<FlowState>,
    pub(crate) next: Option<BoxId>,
}

/// Contiguous run of newly inserted in-flow children in tree order, switched on at `first`
/// and off once the walk moves past `last`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FreshRun {
    range: Option<(BoxId, BoxId)>,
    active: bool,
    at_end: bool,
}

impl FreshRun {
    pub(crate) fn new(range: Option<(BoxId, BoxId)>) -> Self {
        Self {
            range,
            active: false,
            at_end: false,
        }
    }

    fn contains_in_order(&mut self, child: BoxId) -> bool {
        let Some((first, last)) = self.range else {
            return false;
        };
        if self.at_end && child != last {
            self.active = false;
            self.at_end = false;
        }
        if child == first {
            self.active = true;
        }
        if !self.active {
            return false;
        }
        if child == last {
            self.at_end = true;
        }
        true
    }
}

/// A block that is laid out in the fragment it has, around the fragments of its children. Only the
/// `fresh` ones get another layout, because nothing in the others changed.
#[derive(Debug)]
pub(crate) struct InPlace {
    pub(crate) block: BoxId,
    pub(crate) fragment: FragmentId,
    pub(crate) start: Option<FlowStart>,
    pub(crate) is_resumed: bool,
    pub(crate) fresh: FreshRun,
    pub(crate) flags: u32,
    pub(crate) needs_pass: bool,
    pub(crate) first_moved: Option<BoxId>, // The first child behind the one that changed.
    pub(crate) has_moved: bool,
    pub(crate) last_kept: Option<FragmentId>,
    pub(crate) before: PlacedBefore,
    pub(crate) placed: Vec<PlacedOof>,
}

/// Fragments in a child that is laid out once more because its old layout does not fit any more.
/// For a larger one a pass is better, as that can reuse what is in it.
const MAX_SMALL_CHILD: usize = 256;

/// Whether the last layout of a child is the one that it would get now. Text without lines is only
/// missing them if the child `can_move`, and looking for some takes a walk through all of it.
fn fits_in_place(
    tree: &FragmentTree,
    id: FragmentId,
    entry: &LayoutCacheEntry,
    space: &ConstraintSpace,
    can_move: bool,
) -> bool {
    let is_missing_lines = can_move
        && entry.flags & CACHE_FLAG_EVICTED != 0
        && space.keeps_inline_block(space.abs_block_y, entry.height)
        && has_evicted_in_band(tree, id, space);
    let has_extra_lines =
        can_move && entry.flags & CACHE_FLAG_SHAPED != 0 && has_shaped_out_of_band(tree, id, space);
    let has_waiting = entry.flags & CACHE_FLAG_UNRESOLVED_OOF != 0;
    entry.flags & !KNOWN_FLAGS == 0
        && (!has_waiting || tree.pending(id).is_some())
        && !is_missing_lines
        && !has_extra_lines
        && is_as_laid_out(tree, id, entry)
}

/// Whether the block is as high in this space whatever is in it. A trial layout that comes to such
/// a height has not read the content.
pub(crate) fn has_given_height(node: &BoxNode, style: &BoxStyle, space: &ConstraintSpace) -> bool {
    let is_fixed = |height: LengthPctAuto| matches!(height, LengthPctAuto::Px(_));
    let limits = [style.min_height(), style.max_height()];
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

    /// Keep what another layout of the block needs. The caller has seen that no float or column has
    /// a part in this one.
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
        if is_plain && self.cache_enabled && !self.suppress_cache {
            self.fragments.keep_flow(fragment, space, ends);
        }
    }

    /// Free the children of a plain block that is far from the band, keeping what lays them out
    /// again. Any doubt keeps them.
    pub(super) fn free_far_block_children(
        &mut self,
        box_id: BoxId,
        fragment: FragmentId,
        space: &ConstraintSpace,
        oof_mark: usize,
    ) {
        if self.suppress_cache || self.is_trying || self.is_rerun || self.in_place.is_some() {
            return;
        }
        if space.keep_inline_extent.is_some()
            || space.orthogonal
            || space.fragmentainer_block_size.is_some()
        {
            return;
        }
        // Columns cut the fragments in them after this, and an `auto` box skips its contents by
        // where it is, so neither would come back the same.
        if self.columns_depth > 0
            || self.column_trial.is_some()
            || !self.boxes.auto_nodes().is_empty()
        {
            return;
        }
        if self.oof_candidates.len() != oof_mark {
            return;
        }
        let Some(node) = self.boxes.get(box_id) else {
            return;
        };
        if node.node_id.is_none() || !matches!(node.kind, BoxKind::Block | BoxKind::TableCell) {
            return;
        }
        let style = self.boxes.style_by_id(node.style_id);
        let is_block = node.kind == BoxKind::Block && style.display != DisplayMode::ListItem;
        // A cell's layout is repeated with its recorded space, and only a top aligned cell leaves
        // its children where it laid them out.
        let is_cell = node.kind == BoxKind::TableCell
            && style.display == DisplayMode::TableCell
            && style.vertical_align == VerticalAlign::Top
            && space.border_override.is_some();
        let is_plain = (is_block || is_cell) && style.position != PositionKind::Sticky;
        if !is_plain || style.writing_mode.is_vertical() || style.is_multicol() {
            return;
        }
        let Some(block) = self.fragments.get(fragment).copied() else {
            return;
        };
        let abs_y = space.abs_block_y;
        let height = block.border_rect.height;
        if space.keeps_inline_block(abs_y, height) {
            return;
        }
        let ink = block.ink_overflow(self.fragments);
        if space.keeps_inline_block(abs_y + ink.y, ink.height.max(height)) {
            return;
        }
        let has_size_container = self.doc.is_some_and(|doc| doc.has_size_container());
        if has_size_container
            && node
                .node_id
                .zip(self.doc)
                .is_some_and(|(node, doc)| doc.is_size_container(node))
        {
            return;
        }
        let uses_anchors = self.boxes.uses_anchors();
        let has_split_inlines = self.boxes.has_split_inlines();
        let may_have_first_line = self
            .doc
            .is_some_and(|doc| doc.may_have_pseudo_rules(&PseudoElement::FirstLine));
        let may_have_first_letter = self
            .doc
            .is_some_and(|doc| doc.may_have_pseudo_rules(&PseudoElement::FirstLetter));
        let has_special =
            uses_anchors || has_split_inlines || may_have_first_line || may_have_first_letter;
        let mut freed = self.fragments.take_freed_scratch();
        freed.clear();
        freed.extend(self.fragments.children(fragment));
        let mut freed_count = 0usize;
        let mut at = 0usize;
        let mut can_free = true;
        while at < freed.len() {
            let id = freed[at];
            at += 1;
            let Some(child) = self.fragments.get(id).copied() else {
                continue;
            };
            if child.is_float() || matches!(child.payload(), FragmentPayload::Sticky(_)) {
                can_free = false;
                break;
            }
            let Some(child_box) = self.boxes.get(child.box_id) else {
                can_free = false;
                break;
            };
            if child_box.kind == BoxKind::Ruby {
                can_free = false;
                break;
            }
            let child_style = self.boxes.style(child.box_id);
            if let Some(style) = child_style {
                if style.display.is_ruby_part()
                    || style.display == DisplayMode::BlockRuby
                    || style.position == PositionKind::Sticky
                {
                    can_free = false;
                    break;
                }
            }
            // A size query needs the fragment of its container, also while it is far away.
            if has_size_container
                && child_box
                    .node_id
                    .zip(self.doc)
                    .is_some_and(|(node, doc)| doc.is_size_container(node))
            {
                can_free = false;
                break;
            }
            if has_special {
                if uses_anchors
                    && (child.is_anchored()
                        || self.fragments.anchor_link(id).is_some()
                        || child_style.is_some_and(|style| style.anchor_rare().is_some()))
                {
                    can_free = false;
                    break;
                }
                if has_split_inlines
                    && (self.boxes.split_block_node(child.box_id).is_some()
                        || child_box
                            .node_id
                            .is_some_and(|node| self.boxes.is_split_inline(node)))
                {
                    can_free = false;
                    break;
                }
                if may_have_first_line
                    && (self.first_line_sources.contains_key(&child.box_id)
                        || child_box
                            .node_id
                            .is_some_and(|node| self.boxes.first_line_box(node).is_some()))
                {
                    can_free = false;
                    break;
                }
                if may_have_first_letter
                    && self.boxes.made_by(child.box_id).is_some_and(|pseudo| {
                        pseudo.is_first_letter() || pseudo == PseudoElement::FirstLine
                    })
                {
                    can_free = false;
                    break;
                }
            }
            let stand_ins = usize::from(self.fragments.has_stand_in_children(id));
            freed_count +=
                1 + stand_ins + self.fragments.freed_block(id).map_or(0, |r| r.child_count);
            freed.extend(self.fragments.children(id));
        }
        if !can_free || freed_count < 2 {
            self.fragments.put_freed_scratch(freed);
            return;
        }
        self.fragments
            .free_block_children(self.doc, fragment, &mut freed, space, &mut *self.cache);
        self.fragments.put_freed_scratch(freed);
    }

    /// A child of the block that is laid out in place, or a box that waited for that, if it is
    /// already as it should be. A trial layout must not get it, since that would throw it away.
    pub(super) fn kept_child(
        &mut self,
        box_id: BoxId,
        cache_hash: u64,
        float_key: u64,
        space: &ConstraintSpace,
    ) -> Option<FragmentId> {
        let (block, is_waiting) = {
            let in_place = self.in_place.as_ref()?;
            (in_place.block, in_place.before.boxes.contains_key(&box_id))
        };
        let node = self.boxes.get(box_id)?;
        let is_oof = super::waiting::is_waiting_kind(self.boxes.style_by_id(node.style_id))
            && !node.is_outside_marker();
        let is_child = node.parent == Some(block) && !is_oof;
        let is_known = is_child || is_waiting;
        if !is_known || self.suppress_cache {
            return None;
        }
        if is_child && self.in_place.as_mut()?.fresh.contains_in_order(box_id) {
            return None;
        }
        #[cfg(test)]
        crate::fragment_visits::visit();
        let id = self.cache.last_fragment(box_id);
        let mut entry = self.cache.lookup(box_id, cache_hash);
        if is_waiting && entry.is_none() {
            entry = self.waiting_entry(box_id, cache_hash, float_key, space);
        }
        let in_place = self.in_place.as_mut()?;
        in_place.has_moved |= in_place.first_moved == Some(box_id);
        // A waiting box is laid out before its place is known, so a pass finds the same lines in it
        // wherever it goes.
        let can_move = in_place.has_moved && !is_waiting;
        let fits = |entry: &LayoutCacheEntry| {
            let id = entry.prev_frag_id;
            id.is_some_and(|id| fits_in_place(self.fragments, id, entry, space, can_move))
        };
        let entry = entry.filter(fits);
        in_place.last_kept = id;
        if let Some(entry) = entry {
            self.last_block_is_solid = entry.flags & CACHE_FLAG_SOLID != 0;
            self.cache_hits += 1;
            in_place.flags |= entry.flags & KEPT_FLAGS;
            if entry.flags & CACHE_FLAG_UNRESOLVED_OOF != 0 {
                let pending = id.and_then(|id| self.fragments.pending(id));
                self.oof_candidates
                    .extend_from_slice(pending.unwrap_or_default());
            }
            return id;
        }
        // A new fragment would go behind the old one, which is still linked in a block that goes on
        // from near its end.
        let is_linked = in_place.is_resumed && !is_waiting;
        let is_small = id.is_some_and(|id| self.fragments.has_at_most(id, MAX_SMALL_CHILD));
        if is_small && !is_linked {
            return None;
        }
        // A freed block has no old fragment for any of its children, and lays them out fresh.
        if id.is_none() && !in_place.is_resumed {
            return None;
        }
        in_place.needs_pass = true;
        id
    }

    /// The layout of a waiting box that was made while the block around it had another height. It
    /// gets the key that a pass would look for from now on.
    fn waiting_entry(
        &mut self,
        box_id: BoxId,
        cache_hash: u64,
        float_key: u64,
        space: &ConstraintSpace,
    ) -> Option<LayoutCacheEntry> {
        let style = self.boxes.get(box_id)?.style_id;
        let before = combine_cache_hash(
            self.cache_hash(box_id, style, &self.space_before(space)?),
            float_key,
        );
        self.cache.lookup(box_id, before)?;
        self.cache.rekey_layout(box_id, cache_hash);
        self.cache.lookup(box_id, cache_hash)
    }

    /// Whether `fragment` is a child that was there before, and that nothing was done to but give
    /// it its place. What it noted about the boxes around it is still right.
    pub(super) fn is_kept(&self, fragment: FragmentId) -> bool {
        let in_place = self.in_place.as_ref();
        in_place.is_some_and(|in_place| in_place.last_kept == Some(fragment))
    }

    /// Whether `fragment` is in the list of children already. A block that goes on from near its
    /// end does not take that apart.
    pub(super) fn is_linked(&self, fragment: FragmentId) -> bool {
        let in_place = self.in_place.as_ref();
        self.is_kept(fragment) && in_place.is_some_and(|in_place| in_place.is_resumed)
    }

    /// The flags for the cached layout of `box_id`. A block that is laid out in place adds those of
    /// its new children to the ones it had, as a look at all fragments in it would take too long.
    pub(super) fn flags_of_layout(&mut self, box_id: BoxId, fragment: FragmentId) -> u32 {
        let own = self.in_place.as_ref();
        let own = own.filter(|in_place| in_place.block == box_id);
        if let Some(flags) = own.map(|in_place| in_place.flags) {
            self.keep_pending(fragment);
            return flags;
        }
        let flags = self.subtree_flags(fragment);
        if let Some(in_place) = self.in_place.as_mut() {
            in_place.flags |= flags;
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
