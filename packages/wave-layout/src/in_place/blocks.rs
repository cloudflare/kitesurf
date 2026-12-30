// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Blocks that get larger or smaller with their content. Each is laid out again around the children
//! that it has, from the changed one up to the first block that looks the same from outside.

use wave_dom::Document;
use wave_text::TextContext;

use super::waiting::Lifted;
use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, ExclusionSpace, MarginStrut};
use crate::fc::block_flow::{BlockFlow, FlowStart, FreshRun, InPlace, KEPT_FLAGS, KNOWN_FLAGS};
use crate::fc::replaced_oof::PlacedOof;
use crate::fc::waiting::LinkOrder;
use crate::fc::{LayoutCtx, CACHE_FLAG_SOLID};
use crate::fragment::SubtreeFlags;
use crate::geometry::{PhysicalRect, PhysicalSize};
use crate::round_grid;
use crate::style_extract::AlignValue;
use crate::{BoxId, FragmentId, LayoutCacheEntry, LayoutEngine};

/// What is new among the children of a block. `resized` is a child with another box, which already
/// has its new content.
#[derive(Debug, Default)]
pub(super) struct NewContent {
    pub(super) before: Option<BoxId>,
    pub(super) removed: Vec<BoxId>,
    pub(super) added: Vec<BoxId>,
    pub(super) resized: Option<BoxId>,
    pub(super) is_at_end: bool,
    /// A box that paints in a layer came or went, which waiting boxes around it are ordered by.
    /// This also counts for all blocks further up.
    pub(super) changes_layers: bool,
}

/// What a container reads of a block in it, besides the last baseline. That one follows from the
/// end of the content, and hardly any container asks for it.
#[derive(Debug, PartialEq)]
struct BlockLook {
    size: PhysicalSize,
    margins: (f32, f32),
    struts: [MarginStrut; 2],
    first_baseline: Option<f32>,
    is_baseline_in_children: bool,
    is_solid: bool,
    ink: Option<PhysicalRect>,
    scroll: Option<PhysicalSize>,
}

/// A child that a layout in place comes to again. Its place is the one before rounding while that
/// runs.
struct KeptChild {
    id: FragmentId,
    box_id: BoxId,
    rounded: PhysicalRect,
    unrounded: PhysicalRect,
}

/// A block without the children that a layout is going to put in again, and what that needs. The
/// order says how to link the boxes that waited for the block.
struct Opened {
    in_place: InPlace,
    order: LinkOrder,
    kept: Vec<KeptChild>,
    lifted: Lifted,
}

impl LayoutEngine {
    /// Lay out `block` with its new content, and the blocks around it for as long as they look
    /// different then. Returns false if one of them cannot be laid out like that.
    pub(super) fn lay_out_block(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        block: BoxId,
        content: NewContent,
    ) -> bool {
        let first = content.resized.unwrap_or(block);
        if !self.is_every_question_known(first) || !self.first_line_sources.is_empty() {
            return false;
        }
        let keeps_start = self.keeps_first_line(block, &content);
        let (mut current, mut content) = (block, content);
        loop {
            match self.lay_out_again(doc, text, current, &content) {
                None => return false,
                Some(true) => break,
                Some(false) => {}
            }
            let Some(next) = self.placing_box(current) else {
                break;
            };
            content = NewContent {
                resized: Some(current),
                is_at_end: self.is_last_child(next, current),
                changes_layers: content.changes_layers,
                ..NewContent::default()
            };
            current = next;
        }
        if content.changes_layers && self.reorder_waiting_around(doc, text, current).is_none() {
            return false;
        }
        self.pass_on_flags(current);
        self.is_unread_by_trials(first, current, keeps_start)
            && self.has_the_same_sizes(doc, text, first)
    }

    /// The blocks around `block` stay as they are, but can have their first sticky box in them now,
    /// or their first text without lines.
    fn pass_on_flags(&mut self, block: BoxId) {
        let id = self.cache.last_fragment(block);
        let entry = id.and_then(|id| self.cache.layout_of(block, id));
        let flags = entry.map_or(0, |entry| entry.flags & KEPT_FLAGS);
        if let Some(id) = id {
            let marks = self.fragments.get(id).map_or(0, |f| f.subtree_marks());
            self.fragments.add_subtree_marks_above(id, marks);
        }
        let around: Vec<BoxId> = self.boxes_around(block).skip(1).collect();
        for id in around {
            self.cache.add_flags(id, flags);
        }
    }

    pub(super) fn is_last_child(&self, parent: BoxId, child: BoxId) -> bool {
        self.boxes
            .get(child)
            .is_some_and(|node| node.parent == Some(parent) && node.next_sibling.is_none())
    }

    /// Whether the block starts with the same line of text for any width. Then a trial layout has
    /// found the same first baseline for it, and for all boxes around it.
    fn keeps_first_line(&self, block: BoxId, content: &NewContent) -> bool {
        let Some(first) = self.boxes.get(block).and_then(|node| node.first_child) else {
            return false;
        };
        let is_new = content.added.contains(&first) || content.resized == Some(first);
        let took_a_place = content.before.is_none() && !content.removed.is_empty();
        let fragment = self.cache.last_fragment(first);
        let fragment = fragment.and_then(|id| self.fragments.get(id));
        let has_line = fragment.is_some_and(|fragment| fragment.first_baseline().is_some());
        !is_new && !took_a_place && has_line && !self.is_waiting_box(first)
    }

    /// Whether no trial layout has read what changed. The boxes below `last` changed on the page,
    /// and in a trial it goes up to the first box that is as high whatever is in it.
    fn is_unread_by_trials(&self, first: BoxId, last: BoxId, keeps_start: bool) -> bool {
        let measures = &self.cache.measures;
        let (mut is_below, mut is_open) = (true, true);
        self.boxes_around(first).all(|id| {
            is_below &= id != last;
            is_open &= measures.has_open_trial(id);
            !measures.was_probed(id) || (!is_below && !is_open && keeps_start)
        })
    }

    /// Lay out one block around its children. Returns whether it looks the same from outside, or
    /// `None` if it needs more than that.
    fn lay_out_again(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        block: BoxId,
        content: &NewContent,
    ) -> Option<bool> {
        let id = self.cache.last_fragment(block)?;
        let is_freed = self.fragments.is_freed_block(id);
        if is_freed {
            self.fragments.remove_freed_block(id);
        }
        let entry = *self.cache.layout_of(block, id)?;
        let flow = self.fragments.take_flow(id)?;
        if entry.flags & !KNOWN_FLAGS != 0 {
            return None;
        }
        let place = self.round_backup.unrounded_rect(&self.fragments, id)?;
        let look = self.look_of_block(id, &entry)?;
        let waiting = self.waiting_in(id, &entry)?;
        let old = *self.fragments.get(id)?;
        let old_margin = old.margin(&self.fragments);
        let space = flow.space_at(self.cumulative_origins(id).1);

        let opened = self.open_block(id, &entry, content, &flow)?;
        self.fragments.take_pending(id);
        let mark = self.fragments.mark();
        let Some(placed) = self.run_in_place(doc, text, &space, opened.in_place, opened.order)
        else {
            self.fragments.release();
            return None;
        };
        self.put_back_lifted(opened.lifted);
        let Some(fresh) = self.settle_children(content, &opened.kept, &placed) else {
            self.fragments.release();
            return None;
        };
        self.fragments.drop_stand_ins(&mark);
        self.fragments.release();

        let entry = *self.cache.layout_of(block, id)?;
        let looks_the_same = self.look_of_block(id, &entry)? == look;
        let rect = self.fragments.get(id)?.border_rect;
        let is_root = old.parent.is_none();
        if is_root && (rect.x, rect.y) != (place.x, place.y) {
            return None;
        }
        let rect = if looks_the_same {
            self.fragments.set_margin(id, old_margin);
            place
        } else {
            PhysicalRect {
                x: place.x,
                y: place.y,
                ..rect
            }
        };
        self.put_block(id, rect);
        if is_freed {
            let origin = self.origin_around(id);
            let grid = self.round_grid.unwrap_or(round_grid::LAYOUT_UNIT);
            round_grid::round_subtree(
                &mut self.fragments,
                &self.boxes,
                grid,
                &mut self.round_backup,
                id,
                rect,
                origin,
            );
        } else {
            self.round_block(id, rect, &opened.kept, &fresh)?;
        }
        let is_same = looks_the_same && self.waiting_in(id, &entry)? == waiting;
        if is_same {
            self.pass_on_last_baseline(id, old.last_baseline())?;
        }
        Some(is_same)
    }

    /// Run the layout and link what it placed. Returns those boxes, or `None` if something in the
    /// block needs a pass, which also is so if it did not keep what the next layout needs.
    fn run_in_place(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        space: &ConstraintSpace,
        in_place: InPlace,
        order: LinkOrder,
    ) -> Option<Vec<PlacedOof>> {
        let (block, id) = (in_place.block, in_place.fragment);
        let mut ctx = LayoutCtx::new(
            Some(doc),
            &self.boxes,
            text,
            &mut self.fragments,
            &mut self.cache,
        );
        ctx.in_place = Some(Box::new(in_place));
        ctx.layout_child(block, space, &mut ExclusionSpace::new());
        let placed = ctx.link_placed(order);
        let needs_pass = ctx.in_place.take()?.needs_pass;
        self.fragments.flow(id).filter(|_| !needs_pass)?;
        Some(placed)
    }

    /// Where the layout of the block can go on, so that the children in front of that stay as they
    /// are. It starts over if the change is not at the end.
    fn start_of_flow(&self, content: &NewContent, flow: &BlockFlow) -> Option<FlowStart> {
        let ends = &flow.ends;
        let next = content.added.first().copied();
        let is_in_flow = |id: BoxId| !self.is_waiting_box(id);
        let (state, next) = match (content.resized, &content.removed[..]) {
            (Some(resized), _) if !is_in_flow(resized) => (&ends.end, None),
            _ if !content.is_at_end => return None,
            (Some(resized), _) => (&ends.before_last, Some(resized)),
            (None, []) => (&ends.end, next),
            // What the block placed can be linked behind the child that went. The list of children
            // cannot be cut off there then.
            (None, &[last]) if flow.placed().is_empty() && is_in_flow(last) => {
                content.before.filter(|&before| is_in_flow(before))?;
                (&ends.before_last, next)
            }
            _ => return None,
        };
        let state = state.clone()?;
        Some(FlowStart { state, next })
    }

    /// Take the children out of a block that a layout is going to put in again. Those in front of
    /// the place where that goes on stay.
    fn open_block(
        &mut self,
        id: FragmentId,
        entry: &LayoutCacheEntry,
        content: &NewContent,
        flow: &BlockFlow,
    ) -> Option<Opened> {
        let before = self.placed_before(id, entry, flow, content.resized)?;
        let placed: Vec<FragmentId> = before.boxes.values().map(|&(id, _)| id).collect();
        let start = self.start_of_flow(content, flow);

        // The fragment of a waiting box is with the block that placed it. That one drops it once
        // nobody asks for it any more.
        let mut removed = Vec::new();
        for &box_id in &content.removed {
            if !self.is_waiting_box(box_id) {
                removed.push(self.cache.last_fragment(box_id)?);
            }
        }
        let scrolled = self.around_scrolled();
        if removed.iter().any(|id| scrolled.contains(id)) {
            return None;
        }
        let resized = content.resized.filter(|&id| !self.is_waiting_box(id));
        let (mut children, mut again) = (Vec::new(), Vec::new());
        if start.is_none() {
            children.extend(self.fragments.children(id));
            self.fragments.unlink_after(id, None);
            let stays = |child: &FragmentId| !placed.contains(child) && !removed.contains(child);
            again.extend(children.iter().copied().filter(stays));
        } else if let Some(resized) = resized {
            again.push(self.cache.last_fragment(resized)?);
        } else if !removed.is_empty() {
            let last = self.cache.last_fragment(content.before?)?;
            self.fragments.unlink_after(id, Some(last));
        }
        for id in removed {
            self.drop_layouts_in(id);
        }
        again.extend(placed);
        let kept: Option<Vec<KeptChild>> = again.iter().map(|&id| self.keep_child(id)).collect();
        let lifted = self.lift_origins(id, start.as_ref(), &again)?;

        // New children can go in front of a waiting box or behind it, and a new layer in one of
        // them can move that to the other side of the child.
        let is_resumed = start.is_some();
        let keeps_order = if content.resized.is_some() {
            !content.changes_layers
        } else {
            is_resumed
        };
        let order = if keeps_order {
            LinkOrder::AsBefore(children)
        } else {
            LinkOrder::ByTree
        };
        let block = self.fragments.get(id)?.box_id;
        let mut in_flow = content
            .added
            .iter()
            .copied()
            .filter(|&id| !self.is_waiting_box(id));
        let fresh = FreshRun::new(
            in_flow
                .next()
                .map(|first| (first, in_flow.next_back().unwrap_or(first))),
        );
        let in_place = InPlace {
            block,
            fragment: id,
            start,
            is_resumed,
            fresh,
            flags: entry.flags & KEPT_FLAGS,
            needs_pass: false,
            first_moved: self.first_moved(block, content),
            has_moved: false,
            last_kept: None,
            before,
            placed: Vec::new(),
        };
        Some(Opened {
            in_place,
            order,
            kept: kept?,
            lifted,
        })
    }

    /// The first child that can have another place because of the ones in front of it.
    /// A waiting box moves none, and is none of those that the others move.
    fn first_moved(&self, block: BoxId, content: &NewContent) -> Option<BoxId> {
        let next_of = |id: BoxId| self.boxes.get(id)?.next_sibling;
        if content.resized.is_some_and(|id| self.is_waiting_box(id)) {
            return None;
        }
        let changed = content.resized.or(content.added.last().copied());
        let first = match changed.or(content.before) {
            Some(last) => next_of(last),
            None => self.boxes.get(block)?.first_child,
        };
        let mut children = std::iter::successors(first, |&id| next_of(id));
        children.find(|&id| !self.is_waiting_box(id))
    }

    fn keep_child(&mut self, id: FragmentId) -> Option<KeptChild> {
        let unrounded = self.round_backup.unrounded_rect(&self.fragments, id)?;
        let fragment = self.fragments.get_mut(id)?;
        let rounded = std::mem::replace(&mut fragment.border_rect, unrounded);
        Some(KeptChild {
            id,
            box_id: fragment.box_id,
            rounded,
            unrounded,
        })
    }

    /// Drop a fragment with the cached layouts of all boxes in it. The fragments of those go too,
    /// and other boxes get their ids.
    fn drop_layouts_in(&mut self, id: FragmentId) {
        let own = self.fragments.get(id).map(|fragment| fragment.box_id);
        for box_id in self.fragments.boxes_in(id).into_iter().chain(own) {
            #[cfg(test)]
            crate::fragment_visits::visit();
            self.cache.forget_layout(box_id);
            self.cache.forget_prepared(box_id);
        }
        self.fragments.drop_subtree(id);
    }

    /// Take over the layouts of the children, and return the fragments that are new. A child that
    /// was there can get another one too, for example because its text needs its lines back.
    fn settle_children(
        &mut self,
        content: &NewContent,
        kept: &[KeptChild],
        placed: &[PlacedOof],
    ) -> Option<Vec<FragmentId>> {
        let scrolled = self.around_scrolled();
        let is_placed = |id: BoxId| placed.iter().any(|placed| placed.box_id == id);
        let mut fresh: Vec<BoxId> = Vec::new();
        for &KeptChild { id, box_id, .. } in kept {
            let is_new = self.cache.new_flags(box_id).is_some();
            let is_gone = self.is_waiting_box(box_id) && !is_placed(box_id);
            if !is_new && !is_gone {
                continue;
            }
            if scrolled.contains(&id) {
                return None;
            }
            self.drop_layouts_in(id);
            fresh.extend(is_new.then_some(box_id));
        }
        let added = content.added.iter().copied();
        fresh.extend(added.filter(|&id| !self.is_waiting_box(id)));
        for &PlacedOof { box_id, .. } in placed {
            if !kept.iter().any(|kept| kept.box_id == box_id) {
                fresh.push(box_id);
            }
        }

        let flags = fresh.iter().map(|&id| self.cache.new_flags(id));
        let flags: Option<Vec<u32>> = flags.collect();
        self.cache.keep_new_layouts();
        let fragments = fresh.iter().map(|&id| self.cache.last_fragment(id));
        let fragments = fragments.collect::<Option<Vec<FragmentId>>>()?;
        let are_known = flags?.into_iter().zip(&fragments).all(|(flags, &id)| {
            let has_sticky = flags & SubtreeFlags::CONTAINS_STICKY != 0;
            flags & !KNOWN_FLAGS == 0 && (!has_sticky || self.sticks_like_in_a_pass(id))
        });
        are_known.then_some(fragments)
    }

    fn look_of_block(&self, id: FragmentId, entry: &LayoutCacheEntry) -> Option<BlockLook> {
        let tree = &self.fragments;
        let fragment = tree.get(id)?;
        let margin = fragment.margin(tree);
        let ink = fragment.ink_overflow(tree);
        let scroll = fragment.scroll_overflow(tree);
        // What a box clips takes no room outside of it, however far its content goes. That is what
        // keeps a new message inside of a log.
        let is_open = !fragment.clips_overflow();
        Some(BlockLook {
            size: PhysicalSize {
                width: entry.width,
                height: entry.height,
            },
            margins: (margin.top, margin.bottom),
            struts: [
                tree.collapsed_margin(id),
                tree.collapsed_margin_before_end(id),
            ],
            first_baseline: fragment.first_baseline(),
            is_baseline_in_children: fragment.baseline_in_children(),
            is_solid: entry.flags & CACHE_FLAG_SOLID != 0,
            ink: (ink != fragment.border_local()).then_some(ink),
            scroll: (is_open && scroll != fragment.border_size()).then_some(scroll),
        })
    }

    /// Put a block where its container had it. The container can have stretched it, and then what
    /// reaches out of the block counts from there.
    fn put_block(&mut self, id: FragmentId, rect: PhysicalRect) {
        let Some(fragment) = self.fragments.get(id) else {
            return;
        };
        let (local, size) = (fragment.border_local(), fragment.border_size());
        let ink = fragment.ink_overflow(&self.fragments);
        let scroll = fragment.scroll_overflow(&self.fragments);
        let has_own_ink = ink != local;
        if let Some(fragment) = self.fragments.get_mut(id) {
            fragment.border_rect = rect;
        }
        let local = PhysicalRect {
            x: 0.0,
            y: 0.0,
            ..rect
        };
        let is_stretched = (size.width, size.height) != (rect.width, rect.height);
        let ink = if !has_own_ink {
            local
        } else if is_stretched {
            crate::query::union_rects([local, ink].into_iter()).unwrap_or(ink)
        } else {
            ink
        };
        let scroll = PhysicalSize {
            width: scroll.width.max(rect.width),
            height: scroll.height.max(rect.height),
        };
        self.fragments.set_ink_overflow(id, ink);
        self.fragments.set_scroll_overflow(id, scroll);
    }

    /// Round the block and those of its children that moved or are new. All others keep the rects
    /// that they had, as everything they count from is where it was.
    fn round_block(
        &mut self,
        id: FragmentId,
        rect: PhysicalRect,
        kept: &[KeptChild],
        fresh: &[FragmentId],
    ) -> Option<()> {
        let origin = self.origin_around(id);
        let (tree, backup) = (&mut self.fragments, &mut self.round_backup);
        let boxes = &self.boxes;
        let origin = round_grid::round_box(tree, boxes, backup, id, rect, origin)?;
        for child in kept {
            // One that was laid out again is not in the tree any more, and its new fragment is
            // among the `fresh` ones.
            if tree.is_detached(child.id) {
                continue;
            }
            let fragment = tree.get_mut(child.id)?;
            let rect = fragment.border_rect;
            if rect == child.unrounded {
                fragment.border_rect = child.rounded;
            } else {
                round_grid::round_moved(tree, boxes, backup, child.id, rect, origin);
            }
        }
        for &id in fresh {
            let rect = tree.get(id)?.border_rect;
            round_grid::round_moved(tree, boxes, backup, id, rect, origin);
        }
        Some(())
    }

    pub(super) fn origin_around(&self, id: FragmentId) -> (f32, f32, f32, f32) {
        let parent = self.fragments.get(id).and_then(|fragment| fragment.parent);
        parent.map_or((0.0, 0.0, 0.0, 0.0), |id| self.cumulative_origins(id))
    }

    /// Give the boxes around a block the baseline that they end with, if they have it from there.
    /// They need a pass if something else can have read it.
    fn pass_on_last_baseline(&mut self, id: FragmentId, old: Option<f32>) -> Option<()> {
        let (mut id, mut old) = (id, old);
        loop {
            let child = *self.fragments.get(id)?;
            let Some(parent_id) = child.parent.filter(|_| child.last_baseline() != old) else {
                return Some(());
            };
            if self.is_waiting_box(child.box_id) {
                return Some(());
            }
            let parent = *self.fragments.get(parent_id)?;
            let node = self.boxes.get(parent.box_id)?;
            let style = self.boxes.style_by_id(node.style_id);
            let own = self.boxes.style(child.box_id)?.align_self();
            let is_aligned = [style.align_items(), own].contains(&AlignValue::LastBaseline);
            match node.kind {
                // It starts and ends with the first baselines of its items, so the last one of an
                // item goes no further.
                BoxKind::Flex => return (!is_aligned).then_some(()),
                BoxKind::Grid if !is_aligned => {}
                BoxKind::Block if !style.is_multicol() => {}
                _ => return None,
            }
            let top = self.round_backup.unrounded_rect(&self.fragments, id)?.y;
            let children = self.fragments.children(parent_id);
            let mut others = children.filter(|&other| other != id);
            let is_of_other =
                others.any(|other| self.last_baseline_in_parent(other) == parent.last_baseline());
            if parent.last_baseline() != Some(top + old?) {
                return is_of_other.then_some(());
            }
            if is_of_other || self.cache.measures.was_probed(parent.box_id) {
                return None;
            }
            let new = Some(top + child.last_baseline()?);
            old = parent.last_baseline();
            self.fragments.get_mut(parent_id)?.set_last_baseline(new);
            let is_last_child = self.is_last_child(parent.box_id, child.box_id);
            if let Some(flow) = self.fragments.flow_mut(parent_id) {
                flow.ends.set_last_baseline(new, is_last_child);
            }
            id = parent_id;
        }
    }

    fn last_baseline_in_parent(&self, id: FragmentId) -> Option<f32> {
        #[cfg(test)]
        crate::fragment_visits::visit();
        let fragment = self.fragments.get(id)?;
        if self.is_waiting_box(fragment.box_id) {
            return None;
        }
        let own = fragment.last_baseline().or(fragment.first_baseline())?;
        Some(self.round_backup.unrounded_rect(&self.fragments, id)?.y + own)
    }
}
