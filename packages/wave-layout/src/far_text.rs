// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text far from the screen has no lines after a layout, but scrolling and rect reads shape it.
//! This takes the lines back once many have piled up, or a long page would end with all of them.

use rustc_hash::FxHashSet;

use crate::fragment::{Fragment, FragmentPayload};
use crate::geometry::PhysicalPoint;
use crate::{BandFrame, FragmentId, FrameWalk, LayoutEngine, TextView};

/// Bytes of lines and glyphs that a page can have before those far from the screen go. This is
/// about 40 screens of dense text, and what layout keeps around the screen is 5 of them.
pub const TEXT_BUDGET: usize = 2 * 1024 * 1024;

impl LayoutEngine {
    /// Drop the lines of text far from the screen if there are too many. Call this before a frame
    /// or a read moves the page or shapes text, as what was read before can lose its lines.
    pub fn evict_far_text(&mut self) {
        if self.inline_eviction_disabled {
            return;
        }
        // Text that has to stay can be over the budget alone. Waiting until there is twice as much
        // keeps the walk through the page as rare as it is for other pages. So can one block that
        // a read laid out, and dropping it would lay it out again for the next node in it.
        let (bytes, room) = self.fragments.text_capacity();
        // That block only stays while the page does: a frame at another scroll reads other blocks.
        let is_same_view = |state: &TextView| state.scroll == self.scroll;
        let read_block = if self.far_state.as_ref().is_some_and(is_same_view) {
            self.largest_thaw
        } else {
            0
        };
        let limit = TEXT_BUDGET.max(2 * (self.text_left + read_block));
        if bytes > limit || room > limit {
            self.drop_far_lines();
        } else if room > bytes.saturating_mul(2) {
            // The vectors of lines grew for twice the room their text needs: give it back without
            // walking the page.
            self.fragments.shrink_text();
        }
    }

    /// Bytes of lines that text got after the last layout or drop. Those that a layout copies still
    /// count, but not those that it makes, or its first frame would look at the whole page.
    pub(crate) fn added_text(&self) -> usize {
        self.fragments.text_bytes().saturating_sub(self.text_left)
    }

    pub(crate) fn drop_far_lines(&mut self) {
        let state = TextView {
            scroll: self.scroll.clone(),
            keep_extent: self.inline_keep_extent,
            is_eviction_disabled: self.inline_eviction_disabled,
        };
        let (far, blocks) = if self.far_state.as_ref() != Some(&state) {
            self.far_text(None)
        } else {
            self.far_text_shaped()
        };
        // The scan lets a page keep some dead lines, and a few long ones can fill the budget.
        if far.is_empty()
            && blocks.is_empty()
            && self.fragments.text_bytes() <= self.text_left
            && !self.fragments.has_dead_lines()
        {
            self.fragments.shrink_text();
            self.text_left = self.fragments.text_bytes();
            self.largest_thaw = 0;
            self.shaped_text.clear();
            self.far_state = Some(state);
            return;
        }
        self.shaped_view = None;
        let mut cache = self.evicted_inlines.take();
        if let Some(cache) = cache.as_mut() {
            self.follow_scroll(cache);
            let ids: FxHashSet<FragmentId> = far.iter().map(|&(id, _, _)| id).collect();
            cache.remove_ids(&ids);
        }
        for id in blocks {
            self.fragments.free_block_again(id);
        }
        for &(id, _, _) in &far {
            let payload = self.fragments.evict_text(id);
            self.round_backup.set_payload(id, payload);
        }
        // The next fragments get the ids of those that this frees.
        self.places.take();
        let freed = self.fragments.compact(&mut self.round_backup);
        if let Some(cache) = cache.as_mut() {
            cache.remove_ids(&freed);
            cache.transformed = self.transformed_ancestors();
            for &(id, frame, is_complex) in &far {
                if self.fragments.get(id).is_none() {
                    continue;
                }
                self.insert_evicted(cache, id, frame, is_complex);
            }
        }
        self.evicted_inlines = cache;
        let boxes = self.fragments.take_freed_boxes();
        self.cache.forget_freed(&freed, &boxes);
        self.scroll.forget(&freed);
        self.text_left = self.fragments.text_bytes();
        self.largest_thaw = 0;
        self.shaped_text.clear();
        self.far_state = Some(TextView {
            scroll: self.scroll.clone(),
            keep_extent: self.inline_keep_extent,
            is_eviction_disabled: self.inline_eviction_disabled,
        });
    }

    #[cfg(test)]
    pub(crate) fn force_full_far_walk(&mut self) {
        self.far_state = None;
    }

    /// The far text of the fragments that got lines since the last drop, and of thawed blocks.
    fn far_text_shaped(&self) -> (Vec<(FragmentId, BandFrame, bool)>, Vec<FragmentId>) {
        let mut allowed: FxHashSet<FragmentId> = FxHashSet::default();
        let roots = self.fragments.thawed_blocks.keys().copied();
        for id in roots.chain(self.shaped_text.iter().copied()) {
            let parent = |&id: &FragmentId| self.fragments.get(id).and_then(|f| f.parent);
            for step in std::iter::successors(Some(id), parent) {
                if !allowed.insert(step) {
                    break;
                }
            }
        }
        self.far_text(Some(&allowed))
    }

    /// The shaped text far from the screen, and the blocks there that a read laid out.
    fn far_text(
        &self,
        allowed: Option<&FxHashSet<FragmentId>>,
    ) -> (Vec<(FragmentId, BandFrame, bool)>, Vec<FragmentId>) {
        let around_scrolled = self.around_scrolled();
        let mut walk = FarTextWalk {
            engine: self,
            around_scrolled: &around_scrolled,
            far: Vec::new(),
            blocks: Vec::new(),
            allowed,
        };
        self.visit_frames_where(&mut walk);
        (walk.far, walk.blocks)
    }

    /// How many texts each condition of `far_text` rejects: visited, with lines, near, without a
    /// kept layout, around a scrolled box, and far.
    #[cfg(test)]
    pub(crate) fn far_text_counts(&self) -> [usize; 6] {
        let around_scrolled = self.around_scrolled();
        let mut counts = [0usize; 6];
        self.visit_frames(|id, fragment, frame| {
            if self.print_rows_unknown(id, fragment) {
                return false;
            }
            counts[0] += 1;
            if !matches!(fragment.payload(), FragmentPayload::LineRange { .. }) {
                return true;
            }
            counts[1] += 1;
            if self.is_near(fragment, frame) {
                counts[2] += 1;
                return true;
            }
            if self.fragments.evicted_layout(id).is_none() {
                counts[3] += 1;
                return true;
            }
            if around_scrolled.contains(&id) {
                counts[4] += 1;
                return true;
            }
            counts[5] += 1;
            true
        });
        counts
    }

    /// Everything around a scrolled box. Text that gets its lines back also gets new inline blocks,
    /// and one that was scrolled would be at its start again.
    pub(crate) fn around_scrolled(&self) -> FxHashSet<FragmentId> {
        let offsets = self.scroll.offsets();
        let scrolled = offsets.filter(|&(_, offset)| offset != PhysicalPoint::default());
        let parent = |&id: &FragmentId| self.fragments.get(id)?.parent;
        scrolled
            .flat_map(|(id, _)| std::iter::successors(Some(id), parent))
            .collect()
    }
}

/// Collects the shaped text that is far from the screen, with the frame it moves in.
struct FarTextWalk<'a> {
    engine: &'a LayoutEngine,
    around_scrolled: &'a FxHashSet<FragmentId>,
    far: Vec<(FragmentId, BandFrame, bool)>,
    blocks: Vec<FragmentId>,
    /// The fragments to visit, or None to visit the whole page.
    allowed: Option<&'a FxHashSet<FragmentId>>,
}

impl FarTextWalk<'_> {
    fn is_near_block(&self, block: &Fragment, frame: BandFrame) -> bool {
        let ink = block.ink_overflow(&self.engine.fragments);
        let height = ink.height.max(block.border_rect.height);
        let (y, engine) = (frame.y + ink.y, self.engine);
        engine.is_near_at(y, height, frame.scroll, frame.band)
    }
}

impl FrameWalk for FarTextWalk<'_> {
    fn visit(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        frame: BandFrame,
        complex: bool,
    ) -> bool {
        #[cfg(test)]
        crate::lookup_steps::record();
        if self.engine.print_rows_unknown(id, fragment) {
            return false;
        }
        let is_thawed = self.engine.fragments.thawed_blocks.contains_key(&id);
        if is_thawed && !self.is_near_block(fragment, frame) && !self.around_scrolled.contains(&id)
        {
            self.blocks.push(id);
            return false;
        }
        let has_lines = matches!(fragment.payload(), FragmentPayload::LineRange { .. });
        if has_lines
            && !self.engine.is_near(fragment, frame)
            && self.engine.fragments.evicted_layout(id).is_some()
            && !self.around_scrolled.contains(&id)
        {
            self.far.push((id, frame, complex));
        }
        true
    }

    fn descend(&mut self, id: FragmentId) -> bool {
        self.allowed.is_none_or(|allowed| allowed.contains(&id))
    }
}
