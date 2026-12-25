// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The styles of a box tree. A style keeps its id for as long as something holds it, so the slots
//! of unused styles can go to new ones without renumbering boxes, layouts or caches.

use rustc_hash::FxHashMap;

use super::StyleId;
use crate::style_extract::{AnchorRare, BoxStyle, StyleInterner};

#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<StyleEntry>() == 168);

fn refers_to_anchor(style: &BoxStyle) -> bool {
    style
        .anchor_rare()
        .is_some_and(AnchorRare::refers_to_anchor)
}

/// The hash comes first, so the eight bytes it aligns to are not padding: the entry is 168
/// bytes, where the order before left eight bytes of padding after the style.
#[derive(Debug)]
struct StyleEntry {
    hash: u64,
    style: BoxStyle,
    /// Boxes with this style, plus the style whose inline text override it is. Boxes only count
    /// from the first restyle on, so nothing may be freed before that.
    holders: u32,
}

/// Entries are boxed so that a freed style gives its memory back and leaves one pointer behind.
/// The number of boxes bounds those pointers, and new boxes come with a new table.
#[derive(Debug, Default)]
pub(super) struct StyleTable {
    entries: Vec<Option<Box<StyleEntry>>>,
    vacant: Vec<StyleId>,
    /// Styles that had no holder at some point of the restyle. They can still get one before it
    /// ends, so they are only freed then.
    unheld: Vec<StyleId>,
    by_hash: FxHashMap<u64, StyleId>,
    inline_text: FxHashMap<StyleId, StyleId>,
    /// Shares the rare fields and fonts of the styles this table takes in.
    interner: StyleInterner,
    with_anchors: usize,
    with_vertical_text: usize,
    counts_boxes: bool,
}

impl StyleTable {
    /// Add a style, or return the equal one that is there. Most boxes that no element has, and
    /// elements whose computed styles differ in what layout does not read, come to a known style.
    pub(super) fn push(&mut self, mut style: BoxStyle, hash: u64) -> StyleId {
        if let Some(known) = self.find(&style, hash) {
            return known;
        }
        self.interner.adopt(&mut style);
        self.with_anchors += usize::from(refers_to_anchor(&style));
        self.with_vertical_text += usize::from(style.writing_mode.is_vertical());
        let entry = Some(Box::new(StyleEntry {
            style,
            hash,
            holders: 0,
        }));
        let id = if let Some(id) = self.vacant.pop() {
            self.entries[id.0 as usize] = entry;
            id
        } else {
            let index = u32::try_from(self.entries.len()).expect("style table exceeded u32");
            self.entries.push(entry);
            StyleId(index)
        };
        self.by_hash.entry(hash).or_insert(id);
        if self.counts_boxes {
            self.unheld.push(id);
        }
        id
    }

    /// The index holds one style of every hash, and only a collision looks at the slots after it.
    /// A style in an earlier slot is missed then, which does no more than store it twice.
    pub(super) fn find(&self, style: &BoxStyle, hash: u64) -> Option<StyleId> {
        let first = self.by_hash.get(&hash)?.0 as usize;
        let mut rest = self.entries.get(first..)?.iter();
        let head = rest.next()?;
        #[cfg(test)]
        crate::lookup_steps::record();
        if let Some(entry) = head.as_ref() {
            if entry.hash == hash && entry.style == *style {
                return Some(StyleId(first as u32));
            }
        }
        rest.position(|entry| {
            #[cfg(test)]
            crate::lookup_steps::record();
            entry
                .as_ref()
                .is_some_and(|entry| entry.hash == hash && entry.style == *style)
        })
        .map(|offset| StyleId((first + 1 + offset) as u32))
    }

    #[inline]
    fn entry(&self, id: StyleId) -> Option<&StyleEntry> {
        self.entries.get(id.0 as usize)?.as_deref()
    }

    #[inline]
    pub(super) fn get(&self, id: StyleId) -> Option<&BoxStyle> {
        Some(&self.entry(id)?.style)
    }

    #[inline]
    pub(super) fn hash(&self, id: StyleId) -> Option<u64> {
        Some(self.entry(id)?.hash)
    }

    #[inline]
    pub(super) fn slot_count(&self) -> usize {
        self.entries.len()
    }

    /// Give back the room the tables grew for a larger page, or for styles that a restyle freed.
    /// The interner only shares fields between the styles one build pushes, and each style holds
    /// its own reference, so its map is dead weight once that build is done.
    pub(super) fn shrink(&mut self) {
        self.entries.shrink_to_fit();
        self.vacant.shrink_to_fit();
        self.unheld.shrink_to_fit();
        self.by_hash.shrink_to_fit();
        self.inline_text.shrink_to_fit();
        self.interner.clear();
    }

    #[cfg(test)]
    pub(super) fn live_count(&self) -> usize {
        self.entries.len() - self.vacant.len()
    }

    #[inline]
    pub(super) fn has_anchors(&self) -> bool {
        self.with_anchors != 0
    }

    #[inline]
    pub(super) fn has_vertical_text(&self) -> bool {
        self.with_vertical_text != 0
    }

    #[inline]
    pub(super) fn inline_text(&self, base: StyleId) -> Option<StyleId> {
        self.inline_text.get(&base).copied()
    }

    /// The text of a plain inline element has the same style as the element. That one must not hold
    /// itself, or nothing would ever free it.
    pub(super) fn set_inline_text(&mut self, base: StyleId, text: StyleId) {
        if text != base {
            self.hold(text);
        }
        let old = self.inline_text.insert(base, text);
        if let Some(old) = old.filter(|&old| old != base) {
            self.release(old);
        }
    }

    /// Count the boxes at the first restyle after a build, and never again. A page that is not
    /// restyled does not pay for it, and later restyles only pay for the boxes they change.
    pub(super) fn count_boxes(&mut self, styles: impl Iterator<Item = StyleId>) {
        if self.counts_boxes {
            return;
        }
        self.counts_boxes = true;
        for id in styles {
            #[cfg(test)]
            crate::lookup_steps::record();
            self.hold(id);
        }
        self.unheld = (0..self.entries.len() as u32).map(StyleId).collect();
    }

    /// Take in the boxes that were added to a tree, with these styles. Of the ones from `start` on,
    /// those that none of them has were only steps on the way to another style.
    pub(super) fn settle_new(&mut self, start: usize, used: &[StyleId]) {
        self.interner.clear();
        if self.counts_boxes {
            for &id in used {
                self.hold(id);
            }
            self.free_unheld();
            return;
        }
        // Nobody knows yet which of the older styles are in use, and their slots are all taken. So
        // the new ones are at the end.
        let ends = used.iter().map(|id| id.0 as usize + 1);
        let end = ends.max().unwrap_or(0).max(start);
        for (index, entry) in (0u32..).zip(&self.entries).skip(end) {
            let Some(entry) = entry else {
                continue;
            };
            if self.by_hash.get(&entry.hash) == Some(&StyleId(index)) {
                self.by_hash.remove(&entry.hash);
            }
            self.with_anchors -= usize::from(refers_to_anchor(&entry.style));
            self.with_vertical_text -= usize::from(entry.style.writing_mode.is_vertical());
        }
        self.entries.truncate(end);
    }

    pub(super) fn hold(&mut self, id: StyleId) {
        if let Some(entry) = self.entry_mut(id) {
            entry.holders += 1;
        }
    }

    pub(super) fn release(&mut self, id: StyleId) {
        let Some(entry) = self.entry_mut(id) else {
            return;
        };
        entry.holders -= 1;
        if entry.holders == 0 {
            self.unheld.push(id);
        }
    }

    pub(super) fn free_unheld(&mut self) {
        self.interner.clear();
        while let Some(id) = self.unheld.pop() {
            let slot = &mut self.entries[id.0 as usize];
            let Some(entry) = slot.take_if(|entry| entry.holders == 0) else {
                continue;
            };
            if self.by_hash.get(&entry.hash) == Some(&id) {
                self.by_hash.remove(&entry.hash);
            }
            self.with_anchors -= usize::from(refers_to_anchor(&entry.style));
            self.with_vertical_text -= usize::from(entry.style.writing_mode.is_vertical());
            self.vacant.push(id);
            let text = self.inline_text.remove(&id);
            if let Some(text) = text.filter(|&text| text != id) {
                self.release(text);
            }
        }
    }

    fn entry_mut(&mut self, id: StyleId) -> Option<&mut StyleEntry> {
        self.entries.get_mut(id.0 as usize)?.as_deref_mut()
    }
}
