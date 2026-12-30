// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dropping the lines of text far from the rows that a print keeps.

use std::mem::size_of_val;

use crate::fragment::{Fragment, FragmentPayload, LineItem};
use crate::FragmentId;
use crate::LayoutEngine;
use crate::height_with_overflow;

/// Dead line bytes that print eviction lets pile up before compacting line storage.
const PRINT_COMPACT_BYTES: usize = 4 * 1024 * 1024;

impl LayoutEngine {
    /// Drop the lines of text far from the kept print rows, keeping lookups that eviction cannot
    /// change and compacting line storage only after enough dead lines have piled up.
    pub fn evict_far_text_for_print(&mut self) {
        let _calcs = self.calcs.enter();
        let limit = crate::far_text::TEXT_BUDGET.max(2 * self.text_left);
        if !self.inline_eviction_disabled && self.fragments.text_bytes() > limit {
            self.drop_far_lines_for_print();
        }
    }

    /// Drop the lines that a print rebuilt far from the view once the print has finished.
    pub fn release_far_text_for_print(&mut self) {
        let _calcs = self.calcs.enter();
        if !self.inline_eviction_disabled {
            self.drop_far_lines_for_print();
        }
    }

    fn drop_far_lines_for_print(&mut self) {
        self.shaped_view = None;
        self.evicted_inlines = None;
        let (around_scrolled, band) = (self.around_scrolled(), self.root_frame().band);
        let mut far = Vec::new();
        for id in self.fragments.evicted_layouts.keys() {
            let Some(f) = self.fragments.get(id) else {
                continue;
            };
            if !matches!(f.payload(), FragmentPayload::LineRange { .. })
                || self.print_rows_unknown(id, f)
                || around_scrolled.contains(&id)
            {
                continue;
            }
            let rect = crate::query::absolute_border_rect(&self.fragments, id, &self.scroll);
            let height = height_with_overflow(f, &self.fragments);
            // The page that prints next keeps its rows, or it would have to shape them again.
            let is_kept = |y: f32| {
                crate::intersects_range(y, height, band)
                    || self
                        .inline_keep_extent
                        .is_some_and(|rows| crate::intersects_range(y, height, rows))
            };
            if rect.is_some_and(|r| !is_kept(r.y)) {
                far.push(id);
            }
        }
        let mut freed = 0usize;
        for id in far {
            freed += self.line_storage_bytes(id);
            let payload = self.fragments.evict_text(id);
            self.round_backup.set_payload(id, payload);
        }
        self.print_dead_text += freed;
        self.places.take();
        // Eviction and compaction change neither child links nor ink boxes, so the child index
        // and its spans stay right.
        if self.print_dead_text >= PRINT_COMPACT_BYTES {
            let replaced = self.fragments.compact(&mut self.round_backup);
            let boxes = self.fragments.take_freed_boxes();
            self.cache.forget_freed(&replaced, &boxes);
            self.scroll.forget(&replaced);
            self.print_dead_text = 0;
            self.text_left = self.fragments.text_bytes();
        }
    }

    /// Whether the rows of the text in `id` depend on more than its box, as far text does.
    pub(super) fn print_rows_unknown(&self, id: FragmentId, fragment: &Fragment) -> bool {
        let is_moved = |matrix: [f32; 6]| matrix[..4] == [1.0, 0.0, 0.0, 1.0];
        matches!(fragment.payload(), FragmentPayload::Columns(_))
            || self
                .fragments
                .transform(id)
                .is_some_and(|matrix| !is_moved(matrix))
            || self.fragments.perspective_transform(id).is_some()
    }

    /// Bytes of the lines, items and glyphs that the text of `id` holds.
    fn line_storage_bytes(&self, id: FragmentId) -> usize {
        let Some(fragment) = self.fragments.get(id) else {
            return 0;
        };
        let lines = self.fragments.lines_for(fragment);
        let mut bytes = size_of_val(lines);
        for line in lines {
            let items = self.fragments.line_items(line);
            bytes += size_of_val(items);
            for item in items {
                let LineItem::TextRun {
                    glyph_start,
                    glyph_len,
                    ..
                } = item
                else {
                    continue;
                };
                let start = *glyph_start as usize;
                let end = start.saturating_add(*glyph_len as usize);
                let glyphs = self.fragments.glyphs().get(start..end).unwrap_or(&[]);
                bytes += size_of_val(glyphs);
            }
        }
        bytes
    }
}
