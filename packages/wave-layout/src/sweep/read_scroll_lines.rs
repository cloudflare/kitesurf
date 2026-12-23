// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line and paragraph parts of the scroll answers read from the sweep's records.

use super::*;

impl<'a, 't> ScrollView<'a, 't> {
    pub(super) fn paragraphs(&self, id: u32) -> SmallVec<[(u32, ParagraphRecord); 4]> {
        self.records
            .paragraphs
            .iter()
            .enumerate()
            .filter(|(_, paragraph)| paragraph.block == id)
            .map(|(index, paragraph)| (index as u32, *paragraph))
            .collect()
    }

    /// Whether the old engine lays this block's contents out as lines directly on its box.
    pub(super) fn inline_mode(&self, id: u32) -> Option<bool> {
        let (children, _) = self.direct_children(id)?;
        let has_paragraph = self.records.paragraphs.iter().any(|p| p.block == id);
        let (mut has_block, mut has_atomic, mut has_float) = (false, false, false);
        for child in children {
            let flags = self.records.blocks.get(child)?.flags;
            if flags & RECORD_ATOMIC != 0 {
                has_atomic = true;
                continue;
            }
            let facts = self.facts(child)?;
            if facts.float != FloatSide::None {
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

    pub(super) fn content_rect(&self, block: &BlockRecord, facts: &Facts) -> (f32, f32) {
        let x = facts.border.left + facts.padding.left;
        let width = (block.width
            - facts.border.left
            - facts.border.right
            - facts.padding.left
            - facts.padding.right)
            .max(0.0);
        (x, width)
    }

    fn has_atomic(&self, index: u32) -> bool {
        self.records
            .atomic_ranges
            .binary_search_by_key(&index, |range| range.paragraph)
            .is_ok()
    }

    fn has_exclusion(&self, index: u32) -> bool {
        self.records
            .exclusion_ranges
            .binary_search_by_key(&index, |range| range.paragraph)
            .is_ok()
    }

    pub(super) fn paragraph_extent(
        &self,
        index: u32,
        paragraph: &ParagraphRecord,
        block: &BlockRecord,
        facts: &Facts,
    ) -> Option<(PhysicalSize, PhysicalRect)> {
        let (_, content_w) = self.content_rect(block, facts);
        let content_y = facts.border.top + facts.padding.top;
        let border = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: block.width,
            height: block.height,
        };
        let excluded = self.has_atomic(index) || self.has_exclusion(index);
        if paragraph.widths[0] <= content_w
            && paragraph.y + paragraph.height <= block.height
            && !excluded
            && self.records.paragraph_overflow(index).is_none()
        {
            return Some((
                PhysicalSize {
                    width: block.width,
                    height: block.height,
                },
                border,
            ));
        }
        let mut band = self.band.borrow_mut();
        let mut finder = self.finder.borrow_mut();
        let finder = finder.as_mut()?;
        let mut styles = Styles::new(self.doc);
        band.shape(
            self.doc,
            &mut styles,
            finder,
            self.records,
            index,
            index + 1,
        );
        let (scroll, ink) = band.extent(index)?;
        let delta = paragraph.y - content_y;
        Some((
            PhysicalSize {
                width: scroll.width,
                height: scroll.height + delta,
            },
            PhysicalRect {
                x: ink.x,
                y: ink.y + delta,
                width: ink.width,
                height: ink.height,
            },
        ))
    }
}
