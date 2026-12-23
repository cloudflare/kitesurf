// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text far from the screen has no lines after a layout, but scrolling and rect reads shape it.
//! This takes the lines back once many have piled up, or a long page would end with all of them.

use rustc_hash::FxHashSet;

use crate::fragment::{Fragment, FragmentPayload};
use crate::geometry::PhysicalPoint;
use crate::{FragmentId, LayoutEngine};

/// Bytes of lines and glyphs that a page can have before those far from the screen go. This is
/// about 40 screens of dense text, and what layout keeps around the screen is 5 of them.
pub const TEXT_BUDGET: usize = 2 * 1024 * 1024;

impl LayoutEngine {
    /// Drop the lines of text far from the screen if there are too many. Call this before a frame
    /// or a read moves the page or shapes text, as what was read before can lose its lines.
    pub fn evict_far_text(&mut self) {
        // Text that has to stay can be over the budget alone. Waiting until there is twice as much
        // keeps the walk through the page as rare as it is for other pages.
        let limit = TEXT_BUDGET.max(2 * self.text_left);
        if !self.inline_eviction_disabled && self.fragments.text_bytes() > limit {
            self.drop_far_lines();
        }
    }

    /// Bytes of lines that text got after the last layout or drop. Those that a layout copies still
    /// count, but not those that it makes, or its first frame would look at the whole page.
    pub(crate) fn added_text(&self) -> usize {
        self.fragments.text_bytes().saturating_sub(self.text_left)
    }

    pub(crate) fn drop_far_lines(&mut self) {
        self.shaped_view = None;
        for id in self.far_text() {
            let payload = self.fragments.evict_text(id);
            self.round_backup.set_payload(id, payload);
        }
        // The next fragments get the ids of those that this frees.
        self.places.take();
        self.fragments.invalidate_child_index();
        let freed = self.fragments.compact(&mut self.round_backup);
        self.cache.forget_fragments(&freed);
        self.scroll.forget(&freed);
        self.text_left = self.fragments.text_bytes();
    }

    fn far_text(&self) -> Vec<FragmentId> {
        let around_scrolled = self.around_scrolled();
        let mut far = Vec::new();
        self.visit_frames(|id, fragment, frame| {
            if self.has_unknown_rows(id, fragment) {
                return false;
            }
            let has_lines = matches!(fragment.payload(), FragmentPayload::LineRange { .. });
            if has_lines
                && !self.is_near(fragment, frame)
                && self.fragments.evicted_layout(id).is_some()
                && !around_scrolled.contains(&id)
            {
                far.push(id);
            }
            true
        });
        far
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

    /// Whether the rows of the text in `id` depend on more than where its box is: on the text
    /// beside it in columns, or on a transform that does not only move it.
    fn has_unknown_rows(&self, id: FragmentId, fragment: &Fragment) -> bool {
        let is_moved = |matrix: [f32; 6]| matrix[..4] == [1.0, 0.0, 0.0, 1.0];
        matches!(fragment.payload(), FragmentPayload::Columns(_))
            || self
                .fragments
                .transform(id)
                .is_some_and(|matrix| !is_moved(matrix))
            || self.fragments.perspective_transform(id).is_some()
    }
}
