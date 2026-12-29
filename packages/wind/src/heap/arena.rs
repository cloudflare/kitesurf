// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0



/// Owned buffers held by a value stored in an arena slot.
/// The collector adds this to the heap live bytes so garbage with large buffers triggers GC.
pub trait BufferBytes {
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
    // Handed-out free slots, copied here by `prepare_sweep` so a sweep does not allocate.
    scratch: Vec<u32>,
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
}

    #[optimize(size)]
            meta: self.meta.clone_for_snapshot(0),
        copy.meta.bytes = copy.recompute_bytes() + copy.live_len() * Self::SLOT_BYTES;
impl<T: BufferBytes> Default for Arena<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: BufferBytes> Arena<T> {
    /// Creates an arena with reserved slot zero.
    pub fn new() -> Self {
        Self {
            slots: vec![None],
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
        let free_slots = self.meta.free_slots(self.slots.len(), cap);
        let raw = super::budget::checked_arena_slot(len);
        self.slots.push(Some(value));
        raw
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

    /// Mutably borrows the live slot at `raw` and tracks its buffer bytes when the handle drops.
    #[inline]
    pub fn get_raw_mut(&mut self, raw: u32) -> Option<ArenaMut<'_, T>> {
        let Self { slots, meta } = self;
        let slot = slots.get_mut(raw as usize)?.as_mut()?;
        let before = slot.buffer_bytes();
        Some(ArenaMut {
            slot,
            bytes: &mut meta.bytes,
            before,
        })
    }

        let Self { slots, meta } = self;
            meta.bytes = meta.bytes.saturating_sub(before) + after;
    /// Mutably borrows a live slot whose buffer bytes stay the same.
    #[inline(always)]
    pub fn get_raw_mut_same_bytes(&mut self, raw: u32) -> Option<ArenaMutFixed<'_, T>> {
    }

    #[inline(always)]
    }

    #[inline(always)]
        if T::HOLDS_VALUES && self.meta.clean.contains(raw) {
            self.meta.record_write(raw);
    }

        if T::HOLDS_VALUES && self.meta.clean.contains(raw) {
        self.meta.record_write_at(raw, at, entries);
    #[inline(never)]
        for (raw, range) in self.meta.parts.take() {
            if self.meta.clean.contains(raw)
        &self.meta.parts
    #[inline(always)]
        self.meta.release_slot(raw, bytes);
        self.meta.release_slot(raw, bytes);
        self.meta.release_slot(raw, bytes + Self::SLOT_BYTES);
    #[inline(never)]
        let Some(written) = self.meta.prepare_collection(self.slots.len(), full) else {
        };
        self.meta.clean.contains(raw)
        self.meta.bytes = self.meta.bytes.saturating_sub(before) + value.buffer_bytes();
            (&self.meta.free[self.meta.unused..], self.meta.swept_len)
    #[inline(never)]
        let Self { slots, meta } = self;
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
                free.push(raw);
            };
            ArenaMeta::sweep_candidates(clean, swept_len, scratch.as_slice(), len, full, release);
        meta.finish_sweep(len);
        before - meta.live_len(len)
    #[inline(never)]
        if !self
            .meta
            .should_trim(self.slots.len(), capacity, Self::SLOT_BYTES, at_once)
        {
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
    }

    #[inline(always)]
        self.meta.bytes
    }

        self.meta.bytes.saturating_sub(slots)
        self.meta.has_grown()
    #[inline]
        self.meta.expect_growth();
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
    }

    /// Iterates live slots with their raw indices.
    pub fn iter_live(&self) -> impl Iterator<Item = (u32, &T)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(raw, slot)| slot.as_ref().map(|value| (raw as u32, value)))
    }

            if self.meta.clean.contains(raw as u32)
        self.meta.clean.contains(raw) || self.meta.written.contains(&raw)
    }
}
