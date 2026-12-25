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

/// Slots per chunk of the style arena. A chunk never moves, so growing the arena leaves every id
/// where it is, and the room a page does not use stays under one chunk.
const CHUNK_SHIFT: u32 = 5;
const CHUNK_LEN: usize = 1 << CHUNK_SHIFT;
const CHUNK_MASK: usize = CHUNK_LEN - 1;

/// Holder count of a slot whose style is gone. No style has this many holders, so a vacant slot
/// needs no byte of its own.
const VACANT: u32 = u32::MAX;

fn refers_to_anchor(style: &BoxStyle) -> bool {
    style
        .anchor_rare()
        .is_some_and(AnchorRare::refers_to_anchor)
}

/// The hash comes first, so the eight bytes it aligns to are not padding: the entry is 168
/// bytes, where the order before left eight bytes of padding after the style.
#[derive(Clone, Debug)]
struct StyleEntry {
    hash: u64,
    style: BoxStyle,
    /// Boxes with this style, plus the style whose inline text override it is, or `VACANT`. Boxes
    /// only count from the first restyle on, so nothing may be freed before that.
    holders: u32,
}

impl StyleEntry {
    /// A slot with nothing in it, ready to be filled by the next style.
    fn vacant() -> Self {
        Self {
            hash: 0,
            style: BoxStyle::default(),
            holders: VACANT,
        }
    }

    #[inline]
    fn is_live(&self) -> bool {
        self.holders != VACANT
    }

    /// Let go of the style this slot held, so the shared fields and fonts it points at are not kept
    /// alive by a slot that nothing can reach.
    fn vacate(&mut self) {
        self.hash = 0;
        self.style = BoxStyle::default();
        self.holders = VACANT;
    }
}

/// Slot numbers plus one by style hash, zero for an empty bucket. The hash itself stays in the
/// entry, so a bucket costs four bytes where a `u64` key would cost sixteen.
#[derive(Debug, Default)]
struct HashIndex {
    buckets: Vec<u32>,
    len: usize,
}

impl HashIndex {
    /// The bucket `hash` probes first, in a table of `mask + 1` buckets. The multiply spreads the
    /// low bits a 32-bit hasher returns over the top of the word, which the mask then reads.
    #[inline]
    fn home(hash: u64, mask: usize) -> usize {
        let mixed = (hash ^ (hash >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ((mixed >> 32) as usize) & mask
    }

    #[inline]
    fn mask(&self) -> Option<usize> {
        self.buckets.len().checked_sub(1)
    }

    /// Whether one more style fits without more than seven eighths of the buckets being taken.
    #[inline]
    fn fits_one_more(&self) -> bool {
        let capacity = self.buckets.len();
        capacity > 0 && self.len + 1 <= capacity - capacity / 8
    }
}

/// Styles live in fixed-size chunks, so growing the table never copies a style and the room a page
/// does not use stays under one chunk.
#[derive(Debug, Default)]
pub(super) struct StyleTable {
    chunks: Vec<Vec<StyleEntry>>,
    /// Slots that exist, live or vacant: one past the highest id this table hands out.
    slots: usize,
    vacant: Vec<StyleId>,
    /// Styles that had no holder at some point of the restyle. They can still get one before it
    /// ends, so they are only freed then.
    unheld: Vec<StyleId>,
    by_hash: HashIndex,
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
        if let Some(known) = self.probe(&style, hash) {
            return known;
        }
        self.interner.adopt(&mut style);
        self.with_anchors += usize::from(refers_to_anchor(&style));
        self.with_vertical_text += usize::from(style.writing_mode.is_vertical());
        let entry = StyleEntry {
            hash,
            style,
            holders: 0,
        };
        let id = self.place(entry, hash);
        if self.counts_boxes {
            self.unheld.push(id);
        }
        id
    }

    /// The slot of an equal style, or none. The hash leads to a cluster of buckets and the entry
    /// confirms the style, so two styles that share a hash only cost one more bucket.
    fn probe(&self, style: &BoxStyle, hash: u64) -> Option<StyleId> {
        let mask = self.by_hash.mask()?;
        let mut bucket = HashIndex::home(hash, mask);
        loop {
            let raw = *self.by_hash.buckets.get(bucket)?;
            if raw == 0 {
                return None;
            }
            let id = StyleId(raw - 1);
            if let Some(entry) = self.slot_at(id.0 as usize) {
                if entry.hash == hash && entry.style == *style {
                    return Some(id);
                }
            }
            bucket = (bucket + 1) & mask;
        }
    }

    /// The index holds one style of every hash, and only a collision walks past its first bucket.
    pub(super) fn find(&self, style: &BoxStyle, hash: u64) -> Option<StyleId> {
        let found = self.probe(style, hash);
        #[cfg(test)]
        {
            if found.is_some() {
                crate::lookup_steps::record();
            }
        }
        found
    }

    /// Put a style in the first free slot, or in a new one at the end.
    fn place(&mut self, entry: StyleEntry, hash: u64) -> StyleId {
        self.reserve_bucket();
        if let Some(id) = self.vacant.pop().filter(|&id| (id.0 as usize) < self.slots) {
            if let Some(slot) = self.slot_at_mut(id.0 as usize) {
                *slot = entry;
                self.index_write(id, hash);
                return id;
            }
        }
        let id = self.append_new(entry);
        self.index_write(id, hash);
        id
    }

    /// Add a slot at the end of the arena, in a new chunk when the last one is full.
    fn append_new(&mut self, entry: StyleEntry) -> StyleId {
        let index = u32::try_from(self.slots).expect("style table exceeded u32");
        if index & CHUNK_MASK == 0 {
            self.chunks.push(vec![StyleEntry::vacant(); CHUNK_LEN]);
        }
        let slot = self
            .chunks
            .get_mut(index >> CHUNK_SHIFT)
            .and_then(|chunk| chunk.get_mut(index & CHUNK_MASK));
        if let Some(slot) = slot {
            *slot = entry;
        }
        self.slots = index + 1;
        StyleId(index)
    }

    #[inline]
    fn slot_at(&self, index: usize) -> Option<&StyleEntry> {
        if index >= self.slots {
            return None;
        }
        self.chunks
            .get(index >> CHUNK_SHIFT)?
            .get(index & CHUNK_MASK)
            .filter(|entry| entry.is_live())
    }

    /// The slot at `index`, live or vacant: a caller that must leave a freed style alone checks
    /// `is_live` itself.
    #[inline]
    fn slot_at_mut(&mut self, index: usize) -> Option<&mut StyleEntry> {
        if index >= self.slots {
            return None;
        }
        self.chunks
            .get_mut(index >> CHUNK_SHIFT)?
            .get_mut(index & CHUNK_MASK)
    }

    #[inline]
    fn entry(&self, id: StyleId) -> Option<&StyleEntry> {
        self.slot_at(id.0 as usize)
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
        self.slots
    }

    /// Give back the room the tables grew for a larger page, or for styles that a restyle freed.
    /// The interner only shares fields between the styles one build pushes, and each style holds
    /// its own reference, so its map is dead weight once that build is done.
    pub(super) fn shrink(&mut self) {
        self.chunks.shrink_to_fit();
        self.vacant.shrink_to_fit();
        self.unheld.shrink_to_fit();
        self.compact_index();
        self.inline_text.shrink_to_fit();
        self.interner.clear();
    }

    /// Give the index the room that its live styles need, and none that freed ones left behind.
    fn compact_index(&mut self) {
        let live = self.by_hash.len;
        let mut capacity = 0usize;
        if live > 0 {
            capacity = 8;
            while live > capacity - capacity / 8 {
                capacity *= 2;
            }
        }
        if capacity == self.by_hash.buckets.len() {
            self.by_hash.buckets.shrink_to_fit();
            return;
        }
        self.rehash(capacity);
    }

    /// Make room for one more bucket, doubling the index when more than seven eighths are taken.
    fn reserve_bucket(&mut self) {
        if self.by_hash.fits_one_more() {
            return;
        }
        let capacity = if self.by_hash.buckets.is_empty() {
            8
        } else {
            self.by_hash.buckets.len() * 2
        };
        self.rehash(capacity);
    }

    /// Lay the index out again with room for `capacity` buckets, one for every live style.
    fn rehash(&mut self, capacity: usize) {
        let mut buckets = vec![0u32; capacity];
        if capacity > 0 {
            let mask = capacity - 1;
            for index in 0..self.slots {
                let Some(entry) = self.slot_at(index) else {
                    continue;
                };
                let mut bucket = HashIndex::home(entry.hash, mask);
                while buckets[bucket] != 0 {
                    bucket = (bucket + 1) & mask;
                }
                buckets[bucket] = index as u32 + 1;
            }
        }
        self.by_hash.buckets = buckets;
    }

    /// Point `hash` at `id`, which is live and holds that hash.
    fn index_write(&mut self, id: StyleId, hash: u64) {
        let Some(mask) = self.by_hash.mask() else {
            return;
        };
        let mut bucket = HashIndex::home(hash, mask);
        while self.by_hash.buckets[bucket] != 0 {
            bucket = (bucket + 1) & mask;
        }
        self.by_hash.buckets[bucket] = id.0 + 1;
        self.by_hash.len += 1;
    }

    /// Take `id` out of the index and shift the rest of its cluster back, so no bucket needs a
    /// tombstone and a lookup never walks through freed styles.
    fn index_remove(&mut self, id: StyleId, hash: u64) {
        let Some(mask) = self.by_hash.mask() else {
            return;
        };
        let raw = id.0 + 1;
        let mut hole = HashIndex::home(hash, mask);
        loop {
            let found = self.by_hash.buckets[hole];
            if found == raw {
                break;
            }
            if found == 0 {
                return;
            }
            hole = (hole + 1) & mask;
        }
        self.by_hash.len -= 1;
        let mut next = (hole + 1) & mask;
        loop {
            let moved = self.by_hash.buckets[next];
            if moved == 0 {
                break;
            }
            let home = self
                .slot_at(moved as usize - 1)
                .map_or(next, |entry| HashIndex::home(entry.hash, mask));
            if (hole.wrapping_sub(home) & mask) < (next.wrapping_sub(home) & mask) {
                self.by_hash.buckets[hole] = moved;
                hole = next;
            }
            next = (next + 1) & mask;
        }
        self.by_hash.buckets[hole] = 0;
    }

    #[cfg(test)]
    pub(super) fn live_count(&self) -> usize {
        self.slots - self.vacant.len()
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
        self.unheld = (0..self.slots as u32).map(StyleId).collect();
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
        let end = ends.max().unwrap_or(0).max(start).min(self.slots);
        for index in end..self.slots {
            let id = StyleId(index as u32);
            let Some(entry) = self.slot_at(index) else {
                continue;
            };
            let (hash, anchor, vertical) = (
                entry.hash,
                refers_to_anchor(&entry.style),
                entry.style.writing_mode.is_vertical(),
            );
            if let Some(slot) = self.slot_at_mut(index) {
                slot.vacate();
            }
            self.index_remove(id, hash);
            self.with_anchors -= usize::from(anchor);
            self.with_vertical_text -= usize::from(vertical);
        }
        self.slots = end;
        self.trim_chunks();
    }

    /// Drop the chunks that hold no slot any more, and the ids that named them.
    fn trim_chunks(&mut self) {
        self.chunks.truncate(self.slots.div_ceil(CHUNK_LEN));
        self.vacant.retain(|id| (id.0 as usize) < self.slots);
    }

    pub(super) fn hold(&mut self, id: StyleId) {
        if let Some(entry) = self
            .slot_at_mut(id.0 as usize)
            .filter(|entry| entry.is_live())
        {
            entry.holders += 1;
        }
    }

    pub(super) fn release(&mut self, id: StyleId) {
        let Some(entry) = self
            .slot_at_mut(id.0 as usize)
            .filter(|entry| entry.is_live())
        else {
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
            let Some(entry) = self.entry(id) else {
                continue;
            };
            if entry.holders != 0 {
                continue;
            }
            let (hash, anchor, vertical) = (
                entry.hash,
                refers_to_anchor(&entry.style),
                entry.style.writing_mode.is_vertical(),
            );
            if let Some(slot) = self.slot_at_mut(id.0 as usize) {
                slot.vacate();
            }
            self.index_remove(id, hash);
            self.with_anchors -= usize::from(anchor);
            self.with_vertical_text -= usize::from(vertical);
            self.vacant.push(id);
            let text = self.inline_text.remove(&id);
            if let Some(text) = text.filter(|&text| text != id) {
                self.release(text);
            }
        }
    }
}
