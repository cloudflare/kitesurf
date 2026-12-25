// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line and paragraph parts of the scroll answers read from the sweep's records.

use super::*;
use crate::query;
use crate::sweep::read_ink::border_rect;
use crate::sweep::read_transform::{content_of, physical_size};
use crate::style_extract::FloatSide;

impl<'a, 't> ScrollView<'a, 't> {
    pub(super) fn paragraphs(&self, id: u32) -> SmallVec<[(u32, ParagraphRecord); 4]> {
        let index = self.paragraph_index();
        let start = index.partition_point(|&(block, _)| block < id);
        let end = index.partition_point(|&(block, _)| block <= id);
        let mut out = SmallVec::new();
        for &(_, paragraph) in &index[start..end] {
            if let Some(record) = self.records.paragraphs.get(paragraph) {
                out.push((paragraph, *record));
            }
        }
        out
    }

    /// Whether the old engine lays this block's contents out as lines directly on its box.
    pub(super) fn inline_mode(&self, id: u32) -> Option<bool> {
        let (children, _) = self.direct_children(id)?;
        let has_paragraph = self.has_paragraph(id);
        self.inline_mode_with(&children, has_paragraph)
    }

    /// Whether the block is inline-mode, given its flow children and paragraph presence.
    pub(super) fn inline_mode_with(&self, children: &[u32], has_paragraph: bool) -> Option<bool> {
        let (mut has_block, mut has_atomic, mut has_float) = (false, false, false);
        for &child in children {
            let flags = self.records.blocks.get(child)?.flags;
            if flags & RECORD_ATOMIC != 0 {
                has_atomic = true;
                continue;
            }
            let style = self.view.style(child)?;
            if style.float != FloatSide::None {
                has_float = true;
            } else {
                has_block = true;
            }
        }
        if has_block {
            return Some(false);
        }
        Some(has_paragraph || has_atomic || has_float)
    }

    pub(super) fn content_width(&self, block: &BlockRecord, facts: &Facts) -> f32 {
        content_of(border_rect(block), facts.border, facts.padding).width
    }

    pub(super) fn paragraph_extent(
        &self,
        index: u32,
        paragraph: &ParagraphRecord,
        block: &BlockRecord,
        facts: &Facts,
    ) -> Option<(PhysicalSize, PhysicalRect)> {
        let content_w = self.content_width(block, facts);
        let content_y = facts.border.top + facts.padding.top;
        let border = border_rect(block);
        let excluded = has_range(&self.records.atomic_ranges, index, |range| range.paragraph)
            || has_range(&self.records.exclusion_ranges, index, |range| {
                range.paragraph
            });
        if paragraph.widths[0] <= content_w
            && paragraph.y + paragraph.height <= block.height
            && !excluded
            && self.records.paragraph_overflow(index).is_none()
        {
            return Some((physical_size(block.width, block.height), border));
        }
        let mut band = self.band.borrow_mut();
        let mut finder = self.finder.borrow_mut();
        let finder = finder.as_mut()?;
        let mut styles = match self.styles.borrow_mut().take() {
            Some(cache) => Styles::with_cache(self.doc, *cache),
            None => Styles::new(self.doc),
        };
        band.shape(
            self.doc,
            &mut styles,
            finder,
            self.records,
            index,
            index + 1,
        );
        *self.styles.borrow_mut() = Some(Box::new(styles.into_cache()));
        let (scroll, ink) = band.extent(index)?;
        let delta = paragraph.y - content_y;
        Some((
            physical_size(scroll.width, scroll.height + delta),
            query::rect(ink.x, ink.y + delta, ink.width, ink.height),
        ))
    }
}

fn has_range<T>(ranges: &[T], index: u32, key: impl Fn(&T) -> u32) -> bool {
    ranges.binary_search_by_key(&index, key).is_ok()
}
