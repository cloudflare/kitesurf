// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-document string interner backed by a text buffer.

use std::hash::{Hash, Hasher};
use std::mem::{size_of, size_of_val};
use std::num::NonZeroU32;

use rustc_hash::{FxHashMap, FxHasher};

use crate::inline_style::DeferredText;

use super::bytes::{bytes_eq, match_byte};
use super::{GROUP_WIDTH, TextBuffer, TextSpan, more_than_eighth_spare};

/// Identifier of a string owned by a [`StringInterner`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct InternedStr(NonZeroU32);

impl InternedStr {
    /// Identifier returned once the index space is exhausted; reads as the empty string.
    pub const EMPTY: Self = Self(match NonZeroU32::new(u32::MAX) {
        Some(raw) => raw,
        None => NonZeroU32::MIN,
    });

    fn new(index: u32) -> Self {
        let raw = index
            .checked_add(1)
            .expect("interned string index space is exhausted");
        Self(NonZeroU32::new(raw).expect("interned string id is non-zero"))
    }

    fn from_raw(raw: u32) -> Self {
        Self(NonZeroU32::new(raw).expect("bucket slot is non-zero"))
    }

    fn raw(self) -> u32 {
        self.0.get()
    }

    /// Return the zero-based slot index of this interned string.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }
}

/// Largest number of interned strings before pushes degrade to [`InternedStr::EMPTY`].
const MAX_INTERNED: usize = (u32::MAX - 1) as usize;

/// The span of a string in `StringInterner::deferred`. Chunk `u16::MAX` is reserved by
/// `MAX_CHUNKS`, so no real buffer span can collide with this sentinel.
const DEFERRED: TextSpan = TextSpan {
    chunk: u16::MAX,
    offset: u16::MAX,
    len: 0,
};

/// In a box of their own, as every document has this and few have any.
#[derive(Debug, Default)]
struct DeferredTexts {
    texts: FxHashMap<u32, DeferredText>,
}

/// The slots a new bucket table starts with; one 16-slot group.
const INITIAL_BUCKETS: usize = 16;

/// Control byte of a slot that holds no string.
pub(super) const EMPTY: u8 = 0x80;

/// The seven hash bits a control byte keeps for every occupied slot.
#[inline]
fn h2(hash: u64) -> u8 {
    (hash >> 57) as u8
}
/// Per-document deduplicated string pool backed by a [`TextBuffer`].
#[derive(Debug, Default)]
pub struct StringInterner {
    buffer: TextBuffer,
    spans: Vec<TextSpan>,
    /// Strings that are only made when something reads them, by index. No two attributes share
    /// one.
    deferred: Box<DeferredTexts>,
    /// SwissTable control bytes: one per slot plus a 16-byte tail mirroring the first 16, so a
    /// group load never wraps or leaves the vector. `EMPTY` marks a free slot; an occupied one
    /// holds the top seven hash bits. A string is never removed before `clear`.
    pub(super) ctrl: Vec<u8>,
    /// Raw id of the string in each slot; zero where `ctrl` is `EMPTY`.
    pub(super) slots: Vec<u32>,
    used: usize,
}

/// Threshold above which attribute values bypass hash-table deduplication.
const MAX_INTERN_BYTES: usize = 32;

const _: () = assert!(size_of::<Option<InternedStr>>() == 4);
const _: () = assert!(size_of::<u32>() == 4);

impl StringInterner {
    /// Create an empty interner.
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern `value`, returning its stable identifier within this interner.
    pub fn intern(&mut self, value: &str) -> InternedStr {
        let hash = hash_str(value);
        if let Some(existing) = self.find_existing(hash, value) {
            return existing;
        }
        let interned = self.push_raw(value);
        if interned != InternedStr::EMPTY {
            self.insert_bucket(hash, interned);
        }
        interned
    }

    /// Intern short attribute tokens and store long unique values directly.
    pub fn intern_attr_value(&mut self, value: &str) -> InternedStr {
        if value.len() <= MAX_INTERN_BYTES {
            return self.intern(value);
        }
        self.push_unindexed(value)
    }

    /// Append `value` without hashing or adding it to the dedup index.
    pub fn push_unindexed(&mut self, value: &str) -> InternedStr {
        self.push_raw(value)
    }

    fn push_raw(&mut self, value: &str) -> InternedStr {
        if self.spans.len() >= MAX_INTERNED {
            return InternedStr::EMPTY;
        }
        let index = self.spans.len() as u32;
        let span = self.buffer.push(value);
        self.spans.push(span);
        InternedStr::new(index)
    }

    /// Store `text` in the place of `old` if that is a deferred text too, or as a new string.
    /// Repeated writes of one attribute therefore leave nothing behind.
    pub(crate) fn defer(&mut self, old: InternedStr, text: DeferredText) -> InternedStr {
        if let Some(slot) = self.deferred.texts.get_mut(&old.index()) {
            *slot = text;
            return old;
        }
        self.push_deferred(text)
    }

    /// Let go of the declarations in the slot of `id` while a change mutates them in place.
    pub(crate) fn suspend_deferred(&mut self, id: InternedStr) -> bool {
        match self.deferred.texts.get_mut(&id.index()) {
            Some(slot) => {
                *slot = DeferredText::pending();
                true
            }
            None => false,
        }
    }

    /// Put back the text of a slot whose change turned out to change nothing.
    pub(crate) fn restore_deferred(&mut self, id: InternedStr, text: DeferredText) {
        if let Some(slot) = self.deferred.texts.get_mut(&id.index()) {
            *slot = text;
        }
    }

    fn push_deferred(&mut self, text: DeferredText) -> InternedStr {
        if self.spans.len() >= MAX_INTERNED {
            return InternedStr::EMPTY;
        }
        let index = self.spans.len() as u32;
        self.spans.push(DEFERRED);
        self.deferred.texts.insert(index, text);
        InternedStr::new(index)
    }

    /// Drop the text `id` if it is deferred, when its attribute is gone or got another value. Its
    /// declarations would stay until the next compaction.
    pub(crate) fn forget_deferred(&mut self, id: InternedStr) {
        self.deferred.texts.remove(&id.index());
    }

    /// Take over the attribute value `id` of `other`. A text that nothing has read yet is not made
    /// for this either.
    pub(crate) fn adopt_attr_value(&mut self, other: &Self, id: InternedStr) -> InternedStr {
        match other.deferred.texts.get(&id.index()) {
            Some(text) => self.push_deferred(text.clone()),
            None => self.intern_attr_value(other.get(id)),
        }
    }

    /// Clone an attribute value within this interner; deferred style slots cannot be aliased.
    pub(crate) fn clone_attr_value(&mut self, id: InternedStr) -> InternedStr {
        if let Some(text) = self.deferred.texts.get(&id.index()).cloned() {
            return self.push_deferred(text);
        }
        id
    }

    /// Bytes that `id` takes in the buffer. A deferred text takes none, even after something read
    /// it.
    pub(crate) fn stored_bytes(&self, id: InternedStr) -> usize {
        if id == InternedStr::EMPTY {
            return 0;
        }
        self.spans[id.index() as usize].len as usize
    }

    #[cfg(test)]
    pub(crate) fn deferred_count(&self) -> usize {
        self.deferred.texts.len()
    }

    /// Return the text for `id`.
    #[inline]
    pub fn get(&self, id: InternedStr) -> &str {
        if id == InternedStr::EMPTY {
            return "";
        }
        let span = self.spans[id.index() as usize];
        // Chunk `u16::MAX` is the deferred sentinel; no buffer span reaches it.
        if span.chunk == DEFERRED.chunk {
            return self
                .deferred
                .texts
                .get(&id.index())
                .map_or("", DeferredText::text);
        }
        self.buffer.get_stored(span)
    }

    /// Number of unique strings currently interned.
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    /// Total bytes stored in the backing text buffer.
    pub fn total_bytes(&self) -> usize {
        self.buffer.total_bytes()
    }

    /// Bytes reserved for the strings and their spans, including strings that nothing refers to
    /// any more.
    pub fn reserved_bytes(&self) -> usize {
        self.buffer.reserved_bytes()
            + size_of_val(self.spans.as_slice())
            + size_of_val(self.ctrl.as_slice())
            + size_of_val(self.slots.as_slice())
    }

    /// Whether no strings are currently interned.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Give back spare capacity after a parse when more than an eighth is unused.
    pub fn shrink_to_fit(&mut self) {
        self.buffer.shrink_to_fit();
        if more_than_eighth_spare(self.spans.capacity(), self.spans.len()) {
            self.spans.shrink_to_fit();
        }
        let needed = (self.used * 8 / 7 + 1)
            .next_power_of_two()
            .max(INITIAL_BUCKETS);
        if self.slots.len() > needed {
            self.rehash(needed);
        }
        if more_than_eighth_spare(self.deferred.texts.capacity(), self.deferred.texts.len()) {
            self.deferred.texts.shrink_to_fit();
        }
    }

    /// Drop all interned strings and reset the arena.
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.spans.clear();
        self.deferred.texts.clear();
        self.ctrl.clear();
        self.slots.clear();
        self.used = 0;
    }

    fn find_existing(&self, hash: u64, value: &str) -> Option<InternedStr> {
        let capacity = self.slots.len();
        if capacity == 0 {
            return None;
        }
        let mask = capacity - 1;
        let tag = h2(hash);
        let mut pos = (hash as usize) & mask;
        for _ in 0..capacity / GROUP_WIDTH {
            let candidates = match_byte(&self.ctrl, pos, tag);
            if let Some(found) = self.match_slots(pos, mask, candidates, value) {
                return Some(found);
            }
            if match_byte(&self.ctrl, pos, EMPTY) != 0 {
                return None;
            }
            pos = (pos + GROUP_WIDTH) & mask;
        }
        None
    }

    /// The candidate slot of the group at `pos` whose text equals `value`.
    fn match_slots(
        &self,
        pos: usize,
        mask: usize,
        mut candidates: u16,
        value: &str,
    ) -> Option<InternedStr> {
        while candidates != 0 {
            let bit = candidates.trailing_zeros() as usize;
            candidates &= candidates - 1;
            let slot = (pos + bit) & mask;
            let interned = InternedStr::from_raw(self.slots[slot]);
            if bytes_eq(self.text_of(interned).as_bytes(), value.as_bytes()) {
                return Some(interned);
            }
        }
        None
    }

    /// The text an indexed string holds. A deferred one has no text in the buffer.
    fn text_of(&self, interned: InternedStr) -> &str {
        self.buffer
            .get_stored(self.spans[interned.index() as usize])
    }

    fn insert_bucket(&mut self, hash: u64, interned: InternedStr) {
        let capacity = self.slots.len();
        if capacity == 0 || self.used * 8 >= capacity * 7 {
            let grown = if capacity == 0 {
                INITIAL_BUCKETS
            } else {
                capacity * 2
            };
            self.rehash(grown);
        }
        self.place(hash, interned);
    }

    /// Write the control byte of `slot`, keeping the mirror tail in step.
    #[inline]
    fn write_ctrl(&mut self, slot: usize, tag: u8) {
        self.ctrl[slot] = tag;
        if slot < GROUP_WIDTH {
            let mirror = self.slots.len() + slot;
            self.ctrl[mirror] = tag;
        }
    }

    /// Put `interned` in the first free slot of the probe sequence of `hash`.
    fn place(&mut self, hash: u64, interned: InternedStr) {
        let capacity = self.slots.len();
        let mask = capacity - 1;
        let tag = h2(hash);
        let mut pos = (hash as usize) & mask;
        loop {
            let empties = match_byte(&self.ctrl, pos, EMPTY);
            if empties != 0 {
                let bit = empties.trailing_zeros() as usize;
                let slot = (pos + bit) & mask;
                self.write_ctrl(slot, tag);
                self.slots[slot] = interned.raw();
                self.used += 1;
                return;
            }
            pos = (pos + GROUP_WIDTH) & mask;
        }
    }

    /// Place every indexed string again in a table of `capacity` slots, by the hash of its text.
    /// The control bytes keep only seven hash bits, so this hashes each text again; that is one
    /// hash per string per doubling, the same cost as before.
    fn rehash(&mut self, capacity: usize) {
        let old_ctrl = std::mem::replace(&mut self.ctrl, vec![EMPTY; capacity + GROUP_WIDTH]);
        let old_slots = std::mem::replace(&mut self.slots, vec![0; capacity]);
        self.used = 0;
        for (&tag, &raw) in old_ctrl.iter().zip(&old_slots) {
            if tag == EMPTY {
                continue;
            }
            let interned = InternedStr::from_raw(raw);
            let hash = hash_str(self.text_of(interned));
            self.place(hash, interned);
        }
    }
}

pub(crate) fn hash_str(value: &str) -> u64 {
    let mut hasher = FxHasher::default();
    value.hash(&mut hasher);
    hasher.finish()
}
