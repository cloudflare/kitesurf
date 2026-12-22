// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! One-based slot arena with free-list reuse shared by all data arenas.

use core::ops::{Deref, DerefMut};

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

/// One-based slot arena for GC-managed data with free-list reuse.
#[derive(Debug)]
pub struct Arena<T: BufferBytes> {
    slots: Vec<Option<T>>,
    free: Vec<u32>,
    live: usize,
    bytes: usize,
}

/// The copy of a buffer has no room to spare, so the total of the original is too high for it.
/// Every realm starts as a copy of a snapshot, and its total would never become right again.
impl<T: BufferBytes + Clone> Clone for Arena<T> {
    fn clone(&self) -> Self {
        let mut copy = Self {
            slots: self.slots.clone(),
            free: self.free.clone(),
            live: self.live,
            bytes: 0,
        };
        copy.bytes = copy.recompute_bytes();
        copy
    }
}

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
            free: Vec::new(),
            live: 0,
            bytes: 0,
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
        self.bytes += bytes;
        if let Some(raw) = self.free.pop()
            && let Some(slot) = self.slots.get_mut(raw as usize)
        {
            *slot = Some(value);
            self.live += 1;
            return raw;
        }
        self.slots.push(Some(value));
        self.live += 1;
        (self.slots.len() - 1) as u32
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
        let Self { slots, bytes, .. } = self;
        let slot = slots.get_mut(raw as usize)?.as_mut()?;
        let before = slot.buffer_bytes();
        Some(ArenaMut {
            slot,
            bytes,
            before,
        })
    }

    /// Mutably borrows a live slot whose buffer bytes stay the same.
    #[inline(always)]
    pub fn get_raw_mut_same_bytes(&mut self, raw: u32) -> Option<ArenaMutFixed<'_, T>> {
        let slot = self.slots.get_mut(raw as usize)?.as_mut()?;
        #[cfg(debug_assertions)]
        let before = slot.buffer_bytes();
        Some(ArenaMutFixed {
            slot,
            #[cfg(debug_assertions)]
            before,
        })
    }

    /// Frees the live slot at `raw` and returns its value.
    #[inline(always)]
    pub fn free_raw(&mut self, raw: u32) -> Option<T> {
        let slot = self.slots.get_mut(raw as usize)?;
        let value = slot.take()?;
        self.finish_free(raw, value.buffer_bytes());
        Some(value)
    }

    /// Frees the live slot at `raw` when the caller already knows its buffer bytes.
    #[inline(always)]
    pub fn free_raw_with_bytes(&mut self, raw: u32, bytes: usize) -> Option<T> {
        let slot = self.slots.get_mut(raw as usize)?;
        let value = slot.take()?;
        self.finish_free(raw, bytes);
        Some(value)
    }

    /// Frees every live slot that `keep` rejects, hands its value to `freed` and returns how
    /// many there were. Short-lived values die by the thousands, so this is a single pass.
    pub(crate) fn sweep(&mut self, keep: impl Fn(u32) -> bool, mut freed: impl FnMut(T)) -> usize {
        let mut count = 0;
        for (raw, slot) in self.slots.iter_mut().enumerate() {
            let raw = raw as u32;
            if slot.is_none() || keep(raw) {
                continue;
            }
            let Some(value) = slot.take() else {
                continue;
            };
            self.bytes = self.bytes.saturating_sub(value.buffer_bytes());
            self.free.push(raw);
            count += 1;
            freed(value);
        }
        self.live = self.live.saturating_sub(count);
        count
    }

    #[inline(always)]
    fn finish_free(&mut self, raw: u32, bytes: usize) {
        self.bytes = self.bytes.saturating_sub(bytes);
        self.live = self.live.saturating_sub(1);
        self.free.push(raw);
    }

    /// Returns the number of allocated slot entries including slot zero.
    #[inline]
    pub fn slots_len(&self) -> u32 {
        self.slots.len() as u32
    }

    /// Returns the number of live slots.
    #[inline]
    pub fn live_len(&self) -> usize {
        self.live
    }

    /// Returns `true` when no slots are live.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Returns the tracked buffer bytes of every live slot.
    #[inline(always)]
    pub fn buffer_bytes(&self) -> usize {
        self.bytes
    }

    /// Recomputes the buffer bytes by scanning live slots; used by the accounting check.
    pub fn recompute_bytes(&self) -> usize {
        self.slots
            .iter()
            .filter_map(|slot| slot.as_ref())
            .map(BufferBytes::buffer_bytes)
            .sum()
    }

    /// Returns `true` when the tracked total equals the sum over live slots.
    pub fn accounting_exact(&self) -> bool {
        self.recompute_bytes() == self.bytes
    }

    /// Iterates live slots with their raw indices.
    pub fn iter_live(&self) -> impl Iterator<Item = (u32, &T)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(raw, slot)| slot.as_ref().map(|value| (raw as u32, value)))
    }

    /// Runs `f` on every live slot and keeps the buffer total exact.
    pub fn for_each_live_mut(&mut self, mut f: impl FnMut(u32, &mut T)) {
        for (raw, slot) in self.slots.iter_mut().enumerate() {
            let Some(value) = slot.as_mut() else {
                continue;
            };
            let before = value.buffer_bytes();
            f(raw as u32, value);
            let after = value.buffer_bytes();
            self.bytes = self.bytes.saturating_sub(before) + after;
        }
    }
}
