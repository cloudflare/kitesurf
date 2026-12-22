// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Blocks that get larger or smaller with their content. Each is laid out again around the children
//! that it has, from the changed one up to the first block that looks the same from outside.

use wave_dom::Document;
use wave_text::TextContext;

use crate::box_tree::BoxKind;
use crate::context::{ExclusionSpace, MarginStrut};
use crate::fc::block_flow::{BlockFlow, FlowStart, InPlace};
use crate::fc::{LayoutCtx, CACHE_FLAG_EVICTED, CACHE_FLAG_SHAPED, CACHE_FLAG_SOLID};
use crate::geometry::{PhysicalRect, PhysicalSize};
use crate::round_grid;
use crate::style_extract::AlignValue;
use crate::{BoxId, FragmentId, LayoutCacheEntry, LayoutEngine};

/// A layout with anything else did something to the boxes around it, which would have to be done
/// again.
const PLAIN_FLAGS: u32 = CACHE_FLAG_EVICTED | CACHE_FLAG_SHAPED | CACHE_FLAG_SOLID;

/// What is new among the children of a block. `resized` is a child with another box, which already
/// has its new content.
#[derive(Debug, Default)]
pub(super) struct NewContent {
    pub(super) before: Option<BoxId>,
    pub(super) removed: Vec<BoxId>,
    pub(super) added: Vec<BoxId>,
    pub(super) resized: Option<BoxId>,
    pub(super) is_at_end: bool,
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
            let Some(parent) = self.boxes.get(current).and_then(|node| node.parent) else {
                break;
            };
            content = NewContent {
                resized: Some(current),
                is_at_end: self.is_last_child(parent, current),
                ..NewContent::default()
            };
            current = parent;
        }
        self.is_unread_by_trials(first, current, keeps_start)
            && self.has_the_same_sizes(doc, text, first)
    }

    fn is_last_child(&self, parent: BoxId, child: BoxId) -> bool {
        let last = self.boxes.get(parent).and_then(|node| node.last_child);
        last == Some(child)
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
        !is_new && !took_a_place && has_line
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
        let entry = *self.cache.layout_of(block, id)?;
        let flow = self.fragments.take_flow(id)?;
        if entry.flags & !PLAIN_FLAGS != 0 {
            return None;
        }
        let place = self.round_backup.unrounded_rect(id)?;
        let before = self.look_of_block(id, &entry)?;
        let old = *self.fragments.get(id)?;
        let old_margin = old.margin(&self.fragments);

        let kept_flags = entry.flags & (CACHE_FLAG_EVICTED | CACHE_FLAG_SHAPED);
        let (start, kept) = self.open_block(id, content, &flow)?;
        let in_place = InPlace {
            block,
            fragment: id,
            start,
            fresh: content.added.clone(),
            flags: kept_flags,
            needs_pass: false,
        };
        let space = flow.space_at(self.cumulative_origins(id).1);
        let mark = self.fragments.mark();
        let mut ctx = LayoutCtx::new(
            Some(doc),
            &self.boxes,
            text,
            &mut self.fragments,
            &mut self.cache,
        );
        ctx.in_place = Some(Box::new(in_place));
        ctx.layout_child(block, &space, &mut ExclusionSpace::new());
        let in_place = ctx.in_place.take();
        // A block with something new that reaches out of it did not keep what this needs. Its place
        // depends on more than the children in front of it.
        let needs_pass = in_place.is_none_or(|in_place| in_place.needs_pass);
        self.fragments.flow(id).filter(|_| !needs_pass)?;
        let fresh = self.settle_children(content, &kept)?;
        self.fragments.drop_stand_ins(&mark);

        let entry = *self.cache.layout_of(block, id)?;
        let is_same = self.look_of_block(id, &entry)? == before;
        let rect = self.fragments.get(id)?.border_rect;
        let is_root = old.parent.is_none();
        if is_root && (rect.x, rect.y) != (place.x, place.y) {
            return None;
        }
        let rect = if is_same {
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
        self.round_block(id, rect, &kept, &fresh)?;
        if is_same {
            self.pass_on_last_baseline(id, old.last_baseline())?;
        }
        Some(is_same)
    }

    /// Take the children out of a block that a layout is going to put in again. Those in front of
    /// the place where that goes on stay.
    fn open_block(
        &mut self,
        id: FragmentId,
        content: &NewContent,
        flow: &BlockFlow,
    ) -> Option<(Option<FlowStart>, Vec<KeptChild>)> {
        let last = self.fragments.get(id)?.last_child;
        let last_box = last.and_then(|last| self.fragments.get(last));
        let last_box = last_box.map(|fragment| fragment.box_id);
        let next = content.resized.or(content.added.first().copied());
        let changed = content.removed.iter().chain(&content.resized);
        let mut changed = changed.copied();
        let (first_changed, others) = (changed.next(), changed.next());
        let is_last_alone = first_changed.is_some() && first_changed == last_box;
        let state = if !content.is_at_end || others.is_some() {
            None
        } else if first_changed.is_none() && content.before == last_box {
            flow.ends.end.clone()
        } else if is_last_alone {
            flow.ends.before_last.clone()
        } else {
            None
        };
        let start = state.map(|state| FlowStart { state, next });

        let mut removed = Vec::new();
        for &box_id in &content.removed {
            removed.push(self.cache.last_fragment(box_id)?);
        }
        let scrolled = self.around_scrolled();
        if removed.iter().any(|id| scrolled.contains(id)) {
            return None;
        }
        let mut children = Vec::new();
        if start.is_none() {
            children.extend(self.fragments.children(id));
            self.fragments.unlink_after(id, None);
        } else if content.resized.is_some() {
            children.extend(last);
        } else if first_changed.is_some() {
            let before = self.cache.last_fragment(content.before?)?;
            self.fragments.unlink_after(id, Some(before));
        }
        children.retain(|child| !removed.contains(child));
        for id in removed {
            self.drop_layouts_in(id);
        }
        let kept: Option<Vec<KeptChild>> =
            children.into_iter().map(|id| self.keep_child(id)).collect();
        Some((start, kept?))
    }

    fn keep_child(&mut self, id: FragmentId) -> Option<KeptChild> {
        let unrounded = self.round_backup.unrounded_rect(id)?;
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
            self.cache.prepared.forget(box_id);
        }
        self.fragments.drop_subtree(id);
    }

    /// Take over the layouts of the children, and return the fragments that are new. A child that
    /// was there can get another one too, for example because its text needs its lines back.
    fn settle_children(
        &mut self,
        content: &NewContent,
        kept: &[KeptChild],
    ) -> Option<Vec<FragmentId>> {
        let scrolled = self.around_scrolled();
        let mut fresh = content.added.clone();
        for child in kept {
            if self.cache.new_flags(child.box_id).is_none() {
                continue;
            }
            if scrolled.contains(&child.id) {
                return None;
            }
            self.drop_layouts_in(child.id);
            fresh.push(child.box_id);
        }
        let mut are_plain = true;
        for &box_id in &fresh {
            let flags = self.cache.new_flags(box_id);
            are_plain &= flags.is_some_and(|flags| flags & !PLAIN_FLAGS == 0);
        }
        self.cache.keep_new_layouts();
        if !are_plain {
            return None;
        }
        fresh
            .into_iter()
            .map(|box_id| self.cache.last_fragment(box_id))
            .collect()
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
            let parent = *self.fragments.get(parent_id)?;
            let node = self.boxes.get(parent.box_id)?;
            let style = self.boxes.style_by_id(node.style_id);
            let own = self.boxes.style(child.box_id)?.align_self;
            let is_aligned = [style.align_items, own].contains(&AlignValue::LastBaseline);
            match node.kind {
                // It starts and ends with the first baselines of its items, so the last one of an
                // item goes no further.
                BoxKind::Flex => return (!is_aligned).then_some(()),
                BoxKind::Grid if !is_aligned => {}
                BoxKind::Block if !style.is_multicol() => {}
                _ => return None,
            }
            let top = self.round_backup.unrounded_rect(id)?.y;
            let is_of_other = self.fragments.children(parent_id).any(|other| {
                other != id && self.last_baseline_in_parent(other) == parent.last_baseline()
            });
            if parent.last_baseline() != Some(top + old?) {
                return is_of_other.then_some(());
            }
            if is_of_other || self.cache.measures.was_probed(parent.box_id) {
                return None;
            }
            let new = Some(top + child.last_baseline()?);
            old = parent.last_baseline();
            self.fragments.get_mut(parent_id)?.set_last_baseline(new);
            if let Some(flow) = self.fragments.flow_mut(parent_id) {
                let is_last_child = parent.last_child == Some(id);
                flow.ends.set_last_baseline(new, is_last_child);
            }
            id = parent_id;
        }
    }

    fn last_baseline_in_parent(&self, id: FragmentId) -> Option<f32> {
        #[cfg(test)]
        crate::fragment_visits::visit();
        let fragment = self.fragments.get(id)?;
        let own = fragment.last_baseline().or(fragment.first_baseline())?;
        Some(self.round_backup.unrounded_rect(id)?.y + own)
    }
}
