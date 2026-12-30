// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! One-based slot arena with free-list reuse shared by all data arenas. All mutable access goes
//! through it, so it can tell the collector which old slots may refer to something young.

use core::ops::{Deref, DerefMut, Range};
use alloc::vec;
use alloc::vec::Vec;

use super::bits::BitSet;
use super::parts::Parts;
use super::trim::MIN_TRIM_BYTES;
use crate::value::Value;
mod pieces;
pub(crate) use pieces::{ArenaSweep, PIECE};
/// How much the buffers of an arena may gain before anything looks at the size of the heap. It is
/// a fraction of what a small heap may gain between two collections.
pub(super) const UNNOTICED_BYTES: usize = 128 * 1024;

/// Backing size at which `Arena::slots` switches from doubling to quarter steps.
/// Keeps small arenas fast while avoiding huge unused tails and pinning moves in large heaps.
const QUARTER_GROW_BYTES: usize = 512 * 1024;
const ROOM_MIN_BYTES: usize = 256 * 1024;
const ROOM_LOOKAHEAD_BYTES: usize = 256 * 1024;

/// Owned buffers held by a value stored in an arena slot.
/// The collector adds this to the heap live bytes so garbage with large buffers triggers GC.
pub trait BufferBytes {
    /// `false` for plain data, whose writes do not concern the collector. Typed arrays are
    /// written in the hottest loops there are.
    const HOLDS_VALUES: bool = true;

    /// How many entries there are, for a value whose references are all in one list. A write to a
    /// large list only makes the collector read the part around it.
    fn entries(&self) -> usize {
        0
    }

    /// Bytes of heap storage owned outside the slot itself.
    fn buffer_bytes(&self) -> usize {
        0
    }
}

/// Mutable arena slot handle that updates the arena's buffer total when it is dropped.
pub struct ArenaMut<'a, T: BufferBytes> {
    slot: &'a mut T,
    bytes: &'a mut usize,
    before: usize,
}

impl<T: BufferBytes> Deref for ArenaMut<'_, T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &T {
        self.slot
    }
}

impl<T: BufferBytes> DerefMut for ArenaMut<'_, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        self.slot
    }
}

impl<T: BufferBytes> Drop for ArenaMut<'_, T> {
    #[inline]
    fn drop(&mut self) {
        let after = self.slot.buffer_bytes();
        if after != self.before {
            *self.bytes = self.bytes.saturating_sub(self.before) + after;
        }
    }
}

/// Mutable arena slot handle for a change that does not alter the buffer bytes.
pub struct ArenaMutFixed<'a, T: BufferBytes> {
    slot: &'a mut T,
    #[cfg(debug_assertions)]
    before: usize,
}

impl<'a, T: BufferBytes> ArenaMutFixed<'a, T> {
    #[inline(always)]
    pub(super) fn new(slot: &'a mut T) -> Self {
        Self {
            #[cfg(debug_assertions)]
            before: slot.buffer_bytes(),
            slot,
        }
    }
}

impl<T: BufferBytes> Deref for ArenaMutFixed<'_, T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &T {
        self.slot
    }
}

impl<T: BufferBytes> DerefMut for ArenaMutFixed<'_, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        self.slot
    }
}

impl<T: BufferBytes> Drop for ArenaMutFixed<'_, T> {
    #[inline(always)]
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        debug_assert_eq!(self.slot.buffer_bytes(), self.before);
    }
}

/// The bookkeeping of an arena that does not depend on `T`. Its cold methods are compiled once
/// and shared by every arena, so the generic code stays small.
#[derive(Debug, Clone)]
pub(super) struct ArenaMeta {
    // The free slots, up to `unused`. The ones after that have been handed out since the last
    // sweep, so a young sweep looks at those and at the slots from `swept_len` on.
    pub(super) free: Vec<u32>,
    // Handed-out free slots, copied here by `prepare_sweep` so a sweep does not allocate.
    scratch: Vec<u32>,
    pub(super) unused: usize,
    swept_len: usize,
    // Slots that the last collection reached and that nobody has written to since. They refer
    // to nothing young. While a collection runs, these are the slots that it has seen.
    // A large one stays among them when it is known which parts of it were written to.
    clean: BitSet,
    written: Vec<u32>,
    parts: Parts,
    // The buffers of all live values and the slots they are in. A promise owns no buffer and its
    // slot is twice as large as its cell, so without the slots a heap would look half empty.
    pub(super) bytes: usize,
    notice_at: usize, // what `bytes` has to reach for `has_grown`
    // The most values there were at the start of a collection since the last full one.
    needed: usize,
}

impl ArenaMeta {
    #[inline(never)]
    pub(super) fn new() -> Self {
        Self {
            free: Vec::new(),
            scratch: Vec::new(),
            unused: 0,
            swept_len: 1,
            clean: BitSet::default(),
            written: Vec::new(),
            parts: Parts::default(),
            bytes: 0,
            notice_at: 0,
            needed: 0,
        }
    }

    #[inline(never)]
    #[optimize(size)]
    pub(super) fn clone_for_snapshot(&self, live_bytes: usize) -> Self {
        Self {
            bytes: live_bytes,
            notice_at: 0,
            needed: 0,
            scratch: Vec::new(),
            ..self.clone()
        }
    }

    #[cold]
    #[inline(never)]
    fn record_write(&mut self, raw: u32) {
        self.clean.remove(raw);
        self.written.push(raw);
    }

    #[cold]
    #[inline(never)]
    fn record_write_at(&mut self, raw: u32, at: usize, entries: usize) {
        if !self.parts.note(raw, at, entries) {
            self.record_write(raw);
        }
    }

    #[cold]
    #[inline(never)]
    fn push_free_cold(&mut self, raw: u32) {
        self.free.push(raw);
        self.unused = self.free.len();
    }

    /// Takes a slot's bytes out of the total and returns the slot to the free list.
    #[inline]
    pub(super) fn release_slot(&mut self, raw: u32, bytes: usize) {
        self.bytes = self.bytes.saturating_sub(bytes);
        self.clean.remove(raw);
        if self.free.len() > self.unused {
            self.free.truncate(self.unused);
        }
        if self.free.len() < self.free.capacity() {
            self.free.push(raw);
            self.unused = self.free.len();
        } else {
            self.push_free_cold(raw);
        }
    }

    #[inline(never)]
    fn prepare_collection(&mut self, slots_len: usize, full: bool) -> Option<Vec<u32>> {
        self.needed = self.needed.max(self.live_len(slots_len));
        let written = core::mem::take(&mut self.written);
        self.clean.resize(slots_len);
        if full {
            self.clean.clear();
            return None;
        }
        Some(written)
    }

    #[inline(never)]
    fn prepare_sweep(&mut self, full: bool) {
        self.scratch.clear();
        if full {
            self.free.clear();
            return;
        }
        self.scratch.extend_from_slice(&self.free[self.unused..]);
        self.free.truncate(self.unused);
    }

    #[inline(always)]
    fn sweep_candidates(
        clean: &BitSet,
        swept_len: usize,
        recent: &[u32],
        slots_len: usize,
        full: bool,
        mut visit: impl FnMut(u32),
    ) {
        if full {
            clean.each_absent(slots_len, |raw| {
                if raw != 0 {
                    visit(raw);
                }
            });
        } else {
            let added = (swept_len as u32..slots_len as u32).rev();
            for raw in recent.iter().copied().chain(added) {
                if !clean.contains(raw) {
                    visit(raw);
                }
            }
        }
    }

    #[inline(never)]
    fn finish_sweep(&mut self, slots_len: usize) {
        self.unused = self.free.len();
        self.swept_len = slots_len;
        self.scratch.clear();
        if self.scratch.capacity() > 4096 {
            self.scratch = Vec::new();
        }
    }

    #[inline(never)]
    pub(super) fn should_trim(
        &mut self,
        slots_len: usize,
        slots_capacity: usize,
        slot_bytes: usize,
        at_once: bool,
    ) -> bool {
        let mut needed = core::mem::take(&mut self.needed);
        if at_once {
            needed = self.live_len(slots_len);
        }
        let is_small = slots_capacity * slot_bytes < MIN_TRIM_BYTES;
        !is_small && (needed + 1) * 4 <= slots_capacity
    }

    #[inline(never)]
    fn finish_trim(&mut self, new_len: usize) {
        self.clean.truncate(new_len);
        self.unused = self.free.len();
        self.swept_len = new_len;
    }

    #[cold]
    #[inline(never)]
    pub(super) fn expect_growth(&mut self) {
        self.notice_at = self.bytes + UNNOTICED_BYTES;
    }

    #[inline(always)]
    pub(super) fn has_grown(&mut self) -> bool {
        if self.bytes < self.notice_at {
            return false;
        }
        self.expect_growth();
        true
    }

    #[inline(always)]
    pub(super) fn take_free(&mut self) -> Option<u32> {
        let last = self.unused.checked_sub(1)?;
        let raw = *self.free.get(last)?;
        self.unused = last;
        Some(raw)
    }

    #[inline(always)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[inline(always)]
    pub(super) fn bytes_mut(&mut self) -> &mut usize {
        &mut self.bytes
    }

    #[inline(always)]
    pub(super) fn set_bytes(&mut self, bytes: usize) {
        self.bytes = bytes;
    }

    #[inline(always)]
    pub(super) fn add_bytes(&mut self, bytes: usize) {
        self.bytes += bytes;
    }

    #[inline(always)]
    pub(super) fn free_slots(&self, slots_len: usize, capacity: usize) -> usize {
        self.unused + (capacity - slots_len)
    }

    #[inline(always)]
    pub(super) fn note_needed(&mut self, live: usize) {
        self.needed = self.needed.max(live);
    }

    #[inline(always)]
    pub(super) fn finish_trim_with_free(&mut self, new_len: usize, free: Vec<u32>) {
        self.clean.truncate(new_len);
        self.free = free;
        self.unused = self.free.len();
        self.swept_len = new_len;
    }

    #[inline(always)]
    #[cfg(test)]
    pub(super) fn free_capacity(&self) -> usize {
        self.free.capacity()
    }

    #[inline(always)]
    pub(super) fn live_len(&self, slots_len: usize) -> usize {
        slots_len.saturating_sub(1 + self.unused)
    }
}

/// One-based slot arena for GC-managed data with free-list reuse.
#[derive(Debug)]
pub struct Arena<T: BufferBytes> {
    pub(super) slots: Vec<Option<T>>,
    pub(super) meta: ArenaMeta,
}

/// The copy of a buffer has no room to spare, so the total of the original is too high for it.
/// Every realm starts as a copy of a snapshot, and its total would never become right again.
impl<T: BufferBytes + Clone> Clone for Arena<T> {
    #[inline(never)]
    #[optimize(size)]
    fn clone(&self) -> Self {
        let mut copy = Self {
            slots: self.slots.clone(),
            meta: self.meta.clone_for_snapshot(0),
        };
        copy.meta.bytes = copy.recompute_bytes() + copy.live_len() * Self::SLOT_BYTES;
        copy
    }
}

impl<T: BufferBytes> Default for Arena<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: BufferBytes> Arena<T> {
    pub(super) const SLOT_BYTES: usize = size_of::<Option<T>>();

    /// Creates an arena with reserved slot zero.
    pub fn new() -> Self {
        Self {
            slots: vec![None],
            meta: ArenaMeta::new(),
        }
    }

    /// Builds a zero-allocation placeholder arena for the static VM swap slot.
    /// Avoids the sentinel-slot `Vec` allocation that would sit behind `Heap::cells`.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            slots: Vec::new(),
            meta: ArenaMeta::new(),
        }
    }

    /// Allocates a slot and returns its one-based raw index.
    #[inline(always)]
    pub fn alloc_raw(&mut self, value: T) -> u32 {
        let bytes = value.buffer_bytes();
        self.alloc_raw_with_bytes(value, bytes)
    }

    /// Allocates a slot when the caller already knows the value's buffer bytes.
    #[inline(always)]
    pub fn alloc_raw_with_bytes(&mut self, value: T, bytes: usize) -> u32 {
        self.meta.bytes += bytes + Self::SLOT_BYTES;
        if let Some(last) = self.meta.unused.checked_sub(1)
            && let Some(&raw) = self.meta.free.get(last)
            && let Some(slot) = self.slots.get_mut(raw as usize)
        {
            self.meta.unused = last;
            *slot = Some(value);
            return raw;
        }
        if self.slots.len() == self.slots.capacity() {
            return self.push_slot_cold(value);
        }
        self.slots.push(Some(value));
        (self.slots.len() - 1) as u32
    }

    /// Fires when free room drops to an eighth of `old_bytes` (capped at 256 KiB), and sets bit 0
    /// of the dedup key in the final quarter so a gap shrunk by other allocations is re-checked.
    #[inline]
    pub(crate) fn imminent_growth(&self) -> Option<(usize, usize, usize)> {
        let cap = self.slots.capacity();
        let old_bytes = cap.saturating_mul(Self::SLOT_BYTES);
        if old_bytes < ROOM_MIN_BYTES / 2 {
            return None;
        }
        let free_slots = self.meta.free_slots(self.slots.len(), cap);
        let free_bytes = free_slots.saturating_mul(Self::SLOT_BYTES);
        let lookahead = (old_bytes / 8).min(ROOM_LOOKAHEAD_BYTES);
        if free_bytes > lookahead {
            return None;
        }
        let add = if old_bytes >= QUARTER_GROW_BYTES {
            (cap / 4).max(1)
        } else {
            cap.max(4)
        };
        let new_bytes = cap.saturating_add(add).saturating_mul(Self::SLOT_BYTES);
        let ptr = (self.slots.as_ptr() as usize) | usize::from(free_bytes <= lookahead / 4);
        (new_bytes >= ROOM_MIN_BYTES).then_some((ptr, old_bytes, new_bytes))
    }

    #[inline(always)]
    pub(crate) fn at_capacity_for_room(&self) -> bool {
        self.meta.unused == 0
            && self.slots.len() == self.slots.capacity()
            && self.slots.capacity().saturating_mul(Self::SLOT_BYTES) >= ROOM_MIN_BYTES / 2
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn exact_growth_request(&self) -> Option<(usize, usize, usize)> {
        let cap = self.slots.capacity();
        let old_bytes = cap.saturating_mul(Self::SLOT_BYTES);
        let add = if old_bytes >= QUARTER_GROW_BYTES {
            (cap / 4).max(1)
        } else {
            cap.max(4)
        };
        let new_bytes = cap.saturating_add(add).saturating_mul(Self::SLOT_BYTES);
        (new_bytes >= ROOM_MIN_BYTES).then_some((
            self.slots.as_ptr() as usize,
            old_bytes,
            new_bytes,
        ))
    }

    /// Grows `slots` by a quarter once large so multi-megabyte arenas do not double into holes.
    /// Kept out of line so the common append path only checks `len == capacity`.
    #[cold]
    #[inline(never)]
    fn push_slot_cold(&mut self, value: T) -> u32 {
        let len = self.slots.len();
        let raw = super::budget::checked_arena_slot(len);
        if len.saturating_mul(Self::SLOT_BYTES) >= QUARTER_GROW_BYTES {
            self.slots.reserve_exact((len / 4).max(1));
        } else {
            self.slots.reserve(1);
        }
        self.slots.push(Some(value));
        raw
    }

    #[inline(always)]
    fn pop_free(&mut self) -> Option<(u32, &mut Option<T>)> {
        let last = self.meta.unused.checked_sub(1)?;
        let raw = *self.meta.free.get(last)?;
        let slot = self.slots.get_mut(raw as usize)?;
        self.meta.unused = last;
        Some((raw, slot))
    }

    /// Populates a free slot using `build`, returning `None` if the free list is empty.
    /// Keeps `push_slot_cold` and its by-value `T` argument out of hot callers' frames.
    #[inline(always)]
    pub(crate) fn alloc_free_with(&mut self, build: impl FnOnce() -> Option<T>) -> Option<u32> {
        let last = self.meta.unused.checked_sub(1)?;
        let raw = *self.meta.free.get(last)?;
        let slot = self.slots.get_mut(raw as usize)?;
        let value = build()?;
        let bytes = value.buffer_bytes();
        self.meta.unused = last;
        self.meta.bytes += bytes + Self::SLOT_BYTES;
        *slot = Some(value);
        Some(raw)
    }

    /// Writes a zero-buffer value into a `None` free-list slot without `buffer_bytes` or `Drop`.
    /// Returns `None` when the free list is empty so callers route growth to a cold helper.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_free_zero_bytes(&mut self, build: impl FnOnce() -> T) -> Option<u32> {
        let last = self.meta.unused.checked_sub(1)?;
        let raw = *self.meta.free.get(last)?;
        let slot = self.slots.get_mut(raw as usize)?;
        if slot.is_some() {
            return None;
        }
        self.meta.unused = last;
        self.meta.bytes += Self::SLOT_BYTES;
        *slot = Some(build());
        Some(raw)
    }

    /// Writes a value with known `bytes` into a `None` free-list slot without `Drop` glue.
    /// Returns `Err(value)` when the free list is empty so callers route growth to a cold helper.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn try_alloc_free_with_bytes(&mut self, value: T, bytes: usize) -> Result<u32, T> {
        let Some(last) = self.meta.unused.checked_sub(1) else {
            return Err(value);
        };
        let Some(&raw) = self.meta.free.get(last) else {
            return Err(value);
        };
        let Some(slot) = self.slots.get_mut(raw as usize) else {
            return Err(value);
        };
        if slot.is_some() {
            return Err(value);
        }
        self.meta.unused = last;
        self.meta.bytes += bytes + Self::SLOT_BYTES;
        *slot = Some(value);
        Ok(raw)
    }

    #[inline(always)]
    pub(crate) fn alloc_with_fallback(
        &mut self,
        value: T,
        bytes: usize,
        has_fallback: bool,
        fallback: impl FnOnce(&mut Self),
    ) -> u32 {
        self.meta.bytes += bytes + Self::SLOT_BYTES;
        if let Some((raw, slot)) = self.pop_free() {
            *slot = Some(value);
            return raw;
        }
        if has_fallback {
            return self.alloc_fallback_slow(value, fallback);
        }
        if self.slots.len() == self.slots.capacity() {
            return self.push_slot_cold(value);
        }
        self.slots.push(Some(value));
        (self.slots.len() - 1) as u32
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn alloc_fallback_slow(&mut self, value: T, fallback: impl FnOnce(&mut Self)) -> u32 {
        fallback(self);
        if let Some((raw, slot)) = self.pop_free() {
            *slot = Some(value);
            return raw;
        }
        if self.slots.len() == self.slots.capacity() {
            return self.push_slot_cold(value);
        }
        self.slots.push(Some(value));
        (self.slots.len() - 1) as u32
    }
    pub(crate) fn buffer_bytes_with_pending(&self, free_pending: usize) -> usize {
        let live = (self.slots.len() - 1).saturating_sub(self.meta.unused + free_pending);
        self.meta.bytes.saturating_sub(live * Self::SLOT_BYTES)
    }
    /// Allocates a slot and returns its nonzero one-based index.
    pub fn alloc_id(&mut self, value: T) -> core::num::NonZeroU32 {
        let raw = self.alloc_raw(value);
        core::num::NonZeroU32::new(raw).expect("arena slots are one-based")
    }

    /// Borrows the live slot at `raw`.
    #[inline]
    pub fn get_raw(&self, raw: u32) -> Option<&T> {
        self.slots.get(raw as usize)?.as_ref()
    }

    #[inline(always)]
    pub(crate) fn slots_slice(&self) -> &[Option<T>] {
        &self.slots
    }

    /// The caller has to call `note_write` itself when it stores something that the collector
    /// has to know about.
    #[inline(always)]
    pub(crate) fn slot_mut(&mut self, raw: u32) -> Option<&mut T> {
        self.slots.get_mut(raw as usize)?.as_mut()
    }

    /// Mutably borrows the live slot at `raw` and tracks its buffer bytes when the handle drops.
    #[inline]
    pub fn get_raw_mut(&mut self, raw: u32) -> Option<ArenaMut<'_, T>> {
        self.note_write(raw);
        self.get_raw_mut_removing(raw)
    }

    /// As `get_raw_mut`, for a change that adds references to the entry `at` only, which may be
    /// the one behind the last. No other entry may move.
    #[inline]
    pub(crate) fn get_raw_mut_at(&mut self, raw: u32, at: usize) -> Option<ArenaMut<'_, T>> {
        self.note_write_at(raw, at);
        self.get_raw_mut_removing(raw)
    }

    /// As `get_raw_mut_at`, for a change that keeps the buffer bytes and stores only `value`.
    #[inline(always)]
    pub(crate) fn get_raw_mut_storing_at(
        &mut self,
        raw: u32,
        at: usize,
        value: Value,
    ) -> Option<ArenaMutFixed<'_, T>> {
        if value.is_gc_managed() {
            self.note_write_at(raw, at);
        }
        self.slot_mut(raw).map(ArenaMutFixed::new)
    }

    /// For a change that adds no reference at all.
    /// If entries move, the caller has to call `note_write` afterwards.
    #[inline]
    pub(crate) fn get_raw_mut_removing(&mut self, raw: u32) -> Option<ArenaMut<'_, T>> {
        let Self { slots, meta } = self;
        let slot = slots.get_mut(raw as usize)?.as_mut()?;
        let before = slot.buffer_bytes();
        Some(ArenaMut {
            slot,
            bytes: &mut meta.bytes,
            before,
        })
    }

    /// Mutates slot `raw`; `change` returns `Some((before, after))` only if buffer bytes changed.
    /// In-place entry updates return `None` and skip capacity accounting altogether.
    #[inline]
    pub(crate) fn mutate_bytes<R>(
        &mut self,
        raw: u32,
        change: impl FnOnce(&mut T) -> (R, Option<(usize, usize)>),
    ) -> Option<R> {
        let Self { slots, meta } = self;
        let slot = slots.get_mut(raw as usize)?.as_mut()?;
        let (result, delta) = change(slot);
        if let Some((before, after)) = delta
            && after != before
        {
            meta.bytes = meta.bytes.saturating_sub(before) + after;
        }
        Some(result)
    }

    /// Mutably borrows a live slot whose buffer bytes stay the same.
    #[inline(always)]
    pub fn get_raw_mut_same_bytes(&mut self, raw: u32) -> Option<ArenaMutFixed<'_, T>> {
        self.note_write(raw);
        self.slot_mut(raw).map(ArenaMutFixed::new)
    }

    /// Like `get_raw_mut_same_bytes`, for a change that adds no reference except `value`. What
    /// loops store most are numbers, and those do not concern the collector.
    #[inline(always)]
    pub(crate) fn get_raw_mut_storing(
        &mut self,
        raw: u32,
        value: Value,
    ) -> Option<ArenaMutFixed<'_, T>> {
        if value.is_gc_managed() {
            self.note_write(raw);
        }
        self.slot_mut(raw).map(ArenaMutFixed::new)
    }

    /// Tells the next young collection to read an old slot again. Only the first write after a
    /// collection has to, whatever it stores.
    #[inline(always)]
    pub(crate) fn note_write(&mut self, raw: u32) {
        if T::HOLDS_VALUES && self.meta.clean.contains(raw) {
            self.meta.record_write(raw);
        }
    }

    /// As `note_write`, when nothing but the entry `at` is written. The check is the same, so this
    /// costs a write to a young or small container nothing.
    #[inline(always)]
    pub(crate) fn note_write_at(&mut self, raw: u32, at: usize) {
        if T::HOLDS_VALUES && self.meta.clean.contains(raw) {
            self.record_write_at(raw, at);
        }
    }

    #[cold]
    #[inline(never)]
    fn record_write_at(&mut self, raw: u32, at: usize) {
        let entries = self.get_raw(raw).map_or(0, BufferBytes::entries);
        self.meta.record_write_at(raw, at, entries);
    }

    /// Passes on the parts that were written to since the last collection, and forgets them. This
    /// has to come before `begin_collection`, which counts other values as clean again.
    #[inline(never)]
    pub(super) fn revisit_parts(&mut self, mut revisit: impl FnMut(&T, Range<usize>)) {
        for (raw, range) in self.meta.parts.take() {
            if self.meta.clean.contains(raw)
                && let Some(value) = self.get_raw(raw)
            {
                revisit(value, range);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn parts(&self) -> &Parts {
        &self.meta.parts
    }

    /// Frees a slot that an object owns. Slots that several can share are left to `sweep`,
    /// which is why this may forget what has been handed out since the last one.
    #[inline(always)]
    pub fn free_raw(&mut self, raw: u32) -> Option<T> {
        let value = self.slots.get_mut(raw as usize)?.take()?;
        let bytes = value.buffer_bytes() + Self::SLOT_BYTES;
        self.meta.release_slot(raw, bytes);
        Some(value)
    }

    /// Drops a slot that an object owns in place without moving `T` out to the caller.
    /// Avoids unaligned stack copies when sweeping dead 16-byte `ElementsKind` slots.
    #[inline(always)]
    pub fn drop_raw(&mut self, raw: u32) {
        let Some(slot) = self.slots.get_mut(raw as usize) else {
            return;
        };
        let Some(value) = slot.as_ref() else {
            return;
        };
        let bytes = value.buffer_bytes() + Self::SLOT_BYTES;
        *slot = None;
        self.meta.release_slot(raw, bytes);
    }

    /// Borrows the raw `Option<T>` slot at `raw` for specialized in-place drop paths.
    /// Callers clearing a live slot must follow immediately with `record_freed_raw`.
    #[inline(always)]
    pub(crate) fn slot_option_mut(&mut self, raw: u32) -> Option<&mut Option<T>> {
        self.slots.get_mut(raw as usize)
    }

    /// Updates arena byte accounting, clean bits, and the free list after clearing slot `raw`.
    /// Caller must have already set `self.slots[raw]` to `None` and computed its `buffer_bytes`.
    #[inline(always)]
    pub(crate) fn record_freed_raw(&mut self, raw: u32, bytes: usize) {
        self.meta.release_slot(raw, bytes + Self::SLOT_BYTES);
    }

    /// Prepares for a collection and passes on what was written since the last one. A slot can
    /// have a new owner by now, but then it only refers to what was alive after that write.
    #[inline(never)]
    pub(crate) fn begin_collection(&mut self, full: bool, mut revisit: impl FnMut(u32, &T)) {
        let Some(written) = self.meta.prepare_collection(self.slots.len(), full) else {
            return;
        };
        for raw in written {
            if let Some(value) = self.settle(raw) {
                revisit(raw, value);
            }
        }
    }

    /// Returns the value at `raw` when this collection has not seen it yet. A young collection
    /// counts old values as seen, unless they were written to.
    #[inline]
    pub(crate) fn settle(&mut self, raw: u32) -> Option<&T> {
        let word = self.meta.clean.word_mut(raw)?;
        let prev = *word;
        let bit = 1u64 << (raw & 63);
        if prev & bit != 0 {
            return None;
        }
        let value = self.slots.get(raw as usize)?.as_ref()?;
        *word = prev | bit;
        Some(value)
    }

    #[inline]
    pub(crate) fn is_clean(&self, raw: u32) -> bool {
        self.meta.clean.contains(raw)
    }

    #[inline(always)]
    pub(crate) fn clean_words_mut(&mut self) -> &mut [u64] {
        self.meta.clean.words_mut()
    }

    #[inline(always)]
    pub(crate) fn mark_parts(&mut self) -> (&mut [u64], &[Option<T>]) {
        (self.meta.clean.words_mut(), self.slots.as_slice())
    }

    /// Changes a value for the collector, which does not add references that it has not seen.
    /// Otherwise each collection would make the next one read all weak collections again.
    pub(crate) fn revise<R>(&mut self, raw: u32, change: impl FnOnce(&mut T) -> R) -> Option<R> {
        let value = self.slots.get_mut(raw as usize)?.as_mut()?;
        let before = value.buffer_bytes();
        let result = change(value);
        self.meta.bytes = self.meta.bytes.saturating_sub(before) + value.buffer_bytes();
        Some(result)
    }

    /// The slots that a collection may have to free: all of them, or only those handed out
    /// since the last sweep.
    pub(crate) fn candidates(&self, full: bool) -> impl Iterator<Item = u32> + '_ {
        let (reused, added) = if full {
            (&[][..], 1)
        } else {
            (&self.meta.free[self.meta.unused..], self.meta.swept_len)
        };
        let added = added as u32..self.slots_len();
        reused.iter().copied().chain(added)
    }

    /// Visits every live candidate slot before `sweep` clears dead ones.
    /// Lets `StringArena` promote surviving nursery slices in place before resetting chunks.
    pub(crate) fn evacuate_live_candidates(&mut self, full: bool, mut visit: impl FnMut(&mut T)) {
        if !full {
            for &raw in &self.meta.free[self.meta.unused..] {
                if self.meta.clean.contains(raw)
                    && let Some(value) = self.slots.get_mut(raw as usize).and_then(Option::as_mut)
                {
                    visit(value);
                }
            }
        }
        let start = if full { 1 } else { self.meta.swept_len };
        let end = self.slots.len();
        if start >= end {
            return;
        }
        let first_word = start >> 6;
        let last_word = (end - 1) >> 6;
        let words = self.meta.clean.words();
        let limit = (last_word + 1).min(words.len());
        for (offset, &word) in words[first_word..limit].iter().enumerate() {
            let w = first_word + offset;
            let mut bits = word;
            if w == first_word {
                bits &= !0u64 << (start & 63);
            }
            if w == last_word && (end & 63) != 0 {
                bits &= (1u64 << (end & 63)) - 1;
            }
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                let raw = (w as u32) * 64 + bit;
                if let Some(value) = self.slots.get_mut(raw as usize).and_then(Option::as_mut) {
                    visit(value);
                }
            }
        }
    }

    /// Frees the slots that the collection did not reach, hands their values to `freed` and
    /// returns how many there were.
    #[inline(never)]
    pub(crate) fn sweep(&mut self, full: bool, mut freed: impl FnMut(T)) -> usize {
        let Self { slots, meta } = self;
        let len = slots.len();
        let before = meta.live_len(len);
        meta.prepare_sweep(full);
        let swept_len = meta.swept_len;
        {
            let ArenaMeta {
                free,
                clean,
                bytes,
                scratch,
                ..
            } = meta;
            let release = |raw: u32| {
                if let Some(value) = slots.get_mut(raw as usize).and_then(Option::take) {
                    *bytes = bytes.saturating_sub(value.buffer_bytes() + Self::SLOT_BYTES);
                    freed(value);
                }
                free.push(raw);
            };
            ArenaMeta::sweep_candidates(clean, swept_len, scratch.as_slice(), len, full, release);
        }
        meta.finish_sweep(len);
        before - meta.live_len(len)
    }

    /// Gives back the slots behind the last live one when hardly any are in use. This also puts
    /// the free ones in order, so that the next values fill the gaps at the front.
    #[inline(never)]
    pub(super) fn trim(&mut self, at_once: bool) {
        let capacity = self.slots.capacity();
        if !self
            .meta
            .should_trim(self.slots.len(), capacity, Self::SLOT_BYTES, at_once)
        {
            return;
        }
        let last = self.slots.iter().rposition(Option::is_some);
        let len = last.unwrap_or(0) + 1;
        self.slots.truncate(len);
        let shrink = capacity >= len.saturating_mul(4);
        if shrink {
            self.slots.shrink_to_fit();
        }
        self.meta.free.clear();
        for raw in (1..len as u32).rev() {
            if self.get_raw(raw).is_none() {
                self.meta.free.push(raw);
            }
        }
        if shrink {
            self.meta.free.shrink_to_fit();
            self.meta.scratch.shrink_to_fit();
        }
        self.meta.finish_trim(len);
    }

    /// The memory of the arena itself, whether anything is in it or not.
    /// The buffers of its values are not part of it.
    #[cfg(test)]
    pub(crate) fn capacity_bytes(&self) -> usize {
        self.slots.capacity() * Self::SLOT_BYTES
            + (self.meta.free.capacity() + self.meta.written.capacity()) * size_of::<u32>()
            + self.meta.scratch.capacity() * size_of::<u32>()
            + self.meta.clean.capacity_bytes()
            + self.meta.parts.capacity_bytes()
    }

    /// Returns the number of allocated slot entries including slot zero.
    #[inline]
    pub fn slots_len(&self) -> u32 {
        self.slots.len() as u32
    }

    /// Returns the number of live slots.
    #[inline]
    pub fn live_len(&self) -> usize {
        self.meta.live_len(self.slots.len())
    }

    /// Returns `true` when no slots are live.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_len() == 0
    }

    /// Returns what the live values take, with their slots.
    #[inline(always)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.meta.bytes
    }

    /// Returns the tracked buffer bytes of every live slot.
    pub fn buffer_bytes(&self) -> usize {
        let slots = self.live_len() * Self::SLOT_BYTES;
        self.meta.bytes.saturating_sub(slots)
    }

    /// Whether the buffers have gained a lot since this was last true. Garbage needs new slots, so
    /// asking after each of those also finds what older buffers have gained.
    #[inline(always)]
    pub(crate) fn has_grown(&mut self) -> bool {
        self.meta.has_grown()
    }

    /// Starts over after a collection. The next one can be due long before the buffers are as
    /// large again as they were before it.
    #[inline]
    pub(crate) fn expect_growth(&mut self) {
        self.meta.expect_growth();
    }

    /// Recomputes the buffer bytes by scanning live slots; used by the accounting check.
    #[inline(never)]
    #[optimize(size)]
    pub fn recompute_bytes(&self) -> usize {
        self.slots
            .iter()
            .filter_map(|slot| slot.as_ref())
            .map(BufferBytes::buffer_bytes)
            .sum()
    }

    /// Returns `true` when the tracked total equals the sum over live slots.
    pub fn accounting_exact(&self) -> bool {
        self.recompute_bytes() == self.buffer_bytes()
    }

    /// Iterates live slots with their raw indices.
    pub fn iter_live(&self) -> impl Iterator<Item = (u32, &T)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(raw, slot)| slot.as_ref().map(|value| (raw as u32, value)))
    }

    /// Visits every slot marked by the current collection without changing buffer sizes.
    /// Callers must only mutate inline fields that do not add heap references.
    pub(crate) fn for_each_marked_mut(&mut self, mut visit: impl FnMut(&mut T)) {
        for (raw, slot) in self.slots.iter_mut().enumerate() {
            if self.meta.clean.contains(raw as u32)
                && let Some(value) = slot.as_mut()
            {
                visit(value);
            }
        }
    }

    /// Whether a young collection keeps `raw` without having to find a reference to it.
    /// Written slots are rare, so looking through all of them is good enough for a check.
    #[cfg(test)]
    pub(crate) fn is_old(&self, raw: u32) -> bool {
        self.meta.clean.contains(raw) || self.meta.written.contains(&raw)
    }
}
