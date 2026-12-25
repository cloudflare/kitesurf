// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Changing the children of a block that stays where it is, together with what it needs to be laid
//! out again.

use smallvec::SmallVec;

use super::{FragmentMark, FragmentTree};
use crate::context::ConstraintSpace;
use crate::fc::block_flow::{BlockFlow, FlowEnds};
use crate::geometry::PhysicalRect;
use crate::FragmentId;

impl FragmentTree {
    /// Most blocks of a page have the same few spaces, so they share them. What says where a block
    /// is would make every space a different one.
    pub(crate) fn keep_flow(&mut self, id: FragmentId, space: &ConstraintSpace, ends: FlowEnds) {
        let flow = BlockFlow {
            space: self.spaces.share(space.without_place()),
            offset: space.fragmentainer_offset,
            top_strut: space.top_strut,
            ends,
            placed: Box::default(),
        };
        self.flows.insert(id, flow);
    }

    pub(crate) fn flow(&self, id: FragmentId) -> Option<&BlockFlow> {
        self.flows.get(&id)
    }

    pub(crate) fn flow_mut(&mut self, id: FragmentId) -> Option<&mut BlockFlow> {
        self.flows.get_mut(&id)
    }

    pub(crate) fn take_flow(&mut self, id: FragmentId) -> Option<BlockFlow> {
        self.flows.remove(&id)
    }

    pub(crate) fn take_pending(&mut self, id: FragmentId) {
        self.pending_oofs.remove(&id);
    }

    /// Unlink the children of `parent` after `last`, or all of them. They keep their parent until a
    /// layout links them again or `drop_subtree` takes them out.
    pub(crate) fn unlink_after(&mut self, parent: FragmentId, last: Option<FragmentId>) {
        if let Some(last) = last.and_then(|last| self.get_mut(last)) {
            last.next_sibling = None;
        }
        if let Some(parent) = self.get_mut(parent) {
            parent.last_child = last;
            parent.first_child = parent.first_child.filter(|_| last.is_some());
        }
    }

    /// Take a fragment that is not linked any more out of all lookups, with everything in it.
    /// Its memory comes back with the next compaction.
    pub(crate) fn drop_subtree(&mut self, id: FragmentId) {
        if let Some(fragment) = self.get_mut(id) {
            fragment.next_sibling = None;
        }
        self.detach_child_subtree(Some(id));
    }

    /// Whether there are no more than `limit` fragments in `id`, with its own. This stops at that
    /// number, however many there are.
    pub(crate) fn has_at_most(&self, id: FragmentId, limit: usize) -> bool {
        let mut stack: SmallVec<[FragmentId; 8]> = SmallVec::new();
        stack.push(id);
        let mut count = 0;
        while let Some(id) = stack.pop() {
            count += 1;
            stack.extend(self.children(id).take(limit));
            if count + stack.len() > limit {
                return false;
            }
        }
        true
    }

    /// Fragments that were dropped, or whose content went to another one. Only a pass or a
    /// compaction frees them.
    pub(crate) fn dropped_count(&self) -> usize {
        self.replaced.len()
    }

    /// Like `swap_text`, for a text that gets another box. `rect` has the new size at the old
    /// place, and the container has to find out whether it stays there.
    pub(crate) fn resize_text(
        &mut self,
        old: FragmentId,
        new: FragmentId,
        rect: PhysicalRect,
        before: &FragmentMark,
    ) {
        let Some(text) = self.get(new).copied() else {
            return;
        };
        let (ink, scroll) = (text.ink_overflow(self), text.scroll_overflow(self));
        let margin = text.margin(self);
        let strut = self.collapsed_margin(new);
        let before_end = self.collapsed_margin_before_end(new);
        self.swap_text(old, new, before);
        if let Some(old) = self.get_mut(old) {
            old.border_rect = rect;
        }
        self.set_margin(old, margin);
        self.set_collapsed_margin(old, strut, before_end);
        self.set_ink_overflow(old, ink);
        self.set_scroll_overflow(old, scroll);
    }
}
