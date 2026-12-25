// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! One-based slot arena for `ArrayBufferData` whose free entries hold empty slices.
//! Hot TypedArray accesses borrow bytes directly without checking an `Option` discriminant.

use super::arena::{ArenaMut, ArenaMutFixed, BufferBytes, UNNOTICED_BYTES};
use super::bits::BitSet;
use super::data::ArrayBufferData;
use super::trim::MIN_TRIM_BYTES;

/// Non-`Option` storage for `ArrayBufferData` slots with separate occupancy tracking.
/// Free, detached, and host slots hold empty slices so hot lookups skip tag checks.
#[derive(Debug)]
pub(crate) struct BufferArena {
    slots: Vec<ArrayBufferData>,
    occupied: BitSet,
    free: Vec<u32>,
    bytes: usize,
    notice_at: usize,
    needed: usize,
}

impl Clone for BufferArena {
    #[inline(never)]
    #[optimize(size)]
    fn clone(&self) -> Self {
        let mut copy = Self {
            slots: self.slots.clone(),
            occupied: self.occupied.clone(),
            free: self.free.clone(),
            bytes: 0,
            notice_at: 0,
            needed: 0,
        };
        copy.bytes = copy.recompute_bytes() + copy.live_len() * Self::SLOT_BYTES;
        copy
    }
}

impl Default for BufferArena {
    fn default() -> Self {
        Self::new()
    }
}

impl BufferArena {
    const SLOT_BYTES: usize = size_of::<ArrayBufferData>();

    pub fn new() -> Self {
        Self {
            slots: vec![ArrayBufferData::default()],
            occupied: BitSet::with_len(1),
            free: Vec::new(),
            bytes: 0,
            notice_at: 0,
            needed: 0,
        }
    }

    /// Builds a zero-allocation placeholder arena for the static VM swap slot.
    /// Avoids placing a sentinel-slot allocation behind `Heap::cells`.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            slots: Vec::new(),
            occupied: BitSet::default(),
            free: Vec::new(),
            bytes: 0,
            notice_at: 0,
            needed: 0,
        }
    }

    #[inline(always)]
    pub fn alloc_raw(&mut self, value: ArrayBufferData) -> u32 {
        self.bytes += value.buffer_bytes() + Self::SLOT_BYTES;
        if let Some(raw) = self.free.pop()
            && let Some(slot) = self.slots.get_mut(raw as usize)
        {
            *slot = value;
            self.occupied.insert(raw);
            return raw;
        }
        let raw = self.slots.len() as u32;
        self.slots.push(value);
        self.occupied.resize(self.slots.len());
        self.occupied.insert(raw);
        raw
    }

    #[cfg(test)]
    pub fn alloc_id(&mut self, value: ArrayBufferData) -> core::num::NonZeroU32 {
        let raw = self.alloc_raw(value);
        core::num::NonZeroU32::new(raw).expect("arena slots are one-based")
    }

    /// Borrows slot `raw`'s bytes without checking `occupied`, for hot view reads.
    /// Free, detached, and host slots hold empty slices so element checks reject them.
    #[inline(always)]
    pub(crate) fn bytes_raw(&self, raw: u32) -> Option<&[u8]> {
        self.slots.get(raw as usize).map(|slot| &*slot.bytes)
    }

    /// Mutably borrows slot `raw`'s bytes without checking `occupied` or reallocation.
    /// Slice length is fixed, so byte accounting stays exact without a drop guard.
    #[inline(always)]
    pub(crate) fn bytes_raw_mut(&mut self, raw: u32) -> Option<&mut [u8]> {
        self.slots
            .get_mut(raw as usize)
            .map(|slot| &mut *slot.bytes)
    }

    #[inline]
    pub fn get_raw(&self, raw: u32) -> Option<&ArrayBufferData> {
        if !self.occupied.contains(raw) {
            return None;
        }
        self.slots.get(raw as usize)
    }

    #[inline]
    pub fn get_raw_mut(&mut self, raw: u32) -> Option<ArenaMut<'_, ArrayBufferData>> {
        if !self.occupied.contains(raw) {
            return None;
        }
        let Self { slots, bytes, .. } = self;
        let slot = slots.get_mut(raw as usize)?;
        Some(ArenaMut::new(slot, bytes))
    }

    #[inline(always)]
    pub fn get_raw_mut_same_bytes(
        &mut self,
        raw: u32,
    ) -> Option<ArenaMutFixed<'_, ArrayBufferData>> {
        if !self.occupied.contains(raw) {
            return None;
        }
        self.slots.get_mut(raw as usize).map(ArenaMutFixed::new)
    }

    #[inline(always)]
    pub fn free_raw(&mut self, raw: u32) -> Option<ArrayBufferData> {
        if !self.occupied.contains(raw) {
            return None;
        }
        let slot = self.slots.get_mut(raw as usize)?;
        let value = core::mem::take(slot);
        self.occupied.remove(raw);
        let bytes = value.buffer_bytes() + Self::SLOT_BYTES;
        self.bytes = self.bytes.saturating_sub(bytes);
        self.free.push(raw);
        Some(value)
    }

    pub(crate) fn begin_collection(&mut self) {
        self.needed = self.needed.max(self.live_len());
    }

    #[inline]
    pub(crate) fn imminent_growth(&self) -> Option<(usize, usize, usize)> {
        let cap = self.slots.capacity();
        let old_bytes = cap.saturating_mul(Self::SLOT_BYTES);
        if old_bytes < 128 * 1024 {
            return None;
        }
        let free_slots = self.free.len() + (cap - self.slots.len());
        if free_slots.saturating_mul(Self::SLOT_BYTES) > 256 * 1024 {
            return None;
        }
        let new_bytes = cap
            .saturating_mul(2)
            .max(4)
            .saturating_mul(Self::SLOT_BYTES);
        Some((self.slots.as_ptr() as usize, old_bytes, new_bytes))
    }

    pub(super) fn trim(&mut self, at_once: bool) {
        let mut needed = core::mem::take(&mut self.needed);
        if at_once {
            needed = self.live_len();
        }
        let capacity = self.slots.capacity();
        let is_small = capacity * Self::SLOT_BYTES < MIN_TRIM_BYTES;
        if is_small || (needed + 1) * 4 > capacity {
            return;
        }
        let len = self.occupied.last().map_or(0, |last| last as usize) + 1;
        self.slots.truncate(len);
        self.slots.shrink_to_fit();
        self.occupied.truncate(len);
        self.free = (1..len as u32)
            .rev()
            .filter(|&raw| !self.occupied.contains(raw))
            .collect();
    }

    pub(crate) fn capacity_bytes(&self) -> usize {
        self.slots.capacity() * Self::SLOT_BYTES
            + self.free.capacity() * size_of::<u32>()
            + self.occupied.capacity_bytes()
    }

    pub(crate) fn slots_capacity(&self) -> usize {
        self.slots.capacity()
    }

    pub(crate) fn meta_bytes(&self) -> usize {
        self.free.capacity() * size_of::<u32>() + self.occupied.capacity_bytes()
    }

    pub(crate) fn size_buckets(&self) -> [(usize, usize); 7] {
        let mut out = [(0usize, 0usize); 7];
        for (i, slot) in self.slots.iter().enumerate().skip(1) {
            if !self.occupied.contains(i as u32) {
                continue;
            }
            let len = slot.buffer_bytes();
            let bucket = match len {
                0 => 0,
                1..=64 => 1,
                65..=256 => 2,
                257..=1024 => 3,
                1025..=4096 => 4,
                4097..=65536 => 5,
                _ => 6,
            };
            out[bucket].0 += 1;
            out[bucket].1 += len;
        }
        out
    }

    #[inline]
    pub fn live_len(&self) -> usize {
        self.slots.len().saturating_sub(1 + self.free.len())
    }

    #[inline(always)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.bytes
    }

    pub fn buffer_bytes(&self) -> usize {
        let slots = self.live_len() * Self::SLOT_BYTES;
        self.bytes.saturating_sub(slots)
    }

    #[inline(always)]
    pub(crate) fn has_grown(&mut self) -> bool {
        if self.bytes < self.notice_at {
            return false;
        }
        self.expect_growth();
        true
    }

    pub(crate) fn expect_growth(&mut self) {
        self.notice_at = self.bytes + UNNOTICED_BYTES;
    }

    pub fn recompute_bytes(&self) -> usize {
        self.slots.iter().map(BufferBytes::buffer_bytes).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::{ArrayBufferData, BufferArena};

    #[test]
    fn buffer_arena_slot_lifecycle_trim_and_clone() {
        let placeholder = BufferArena::empty_placeholder();
        assert_eq!(placeholder.live_len(), 0);
        assert_eq!(placeholder.held_bytes(), 0);
        assert_eq!(placeholder.buffer_bytes(), 0);
        assert_eq!(placeholder.recompute_bytes(), 0);
        assert_eq!(placeholder.bytes_raw(0), None);
        assert_eq!(placeholder.bytes_raw(1), None);
        assert!(placeholder.get_raw(1).is_none());

        let mut arena = BufferArena::new();
        let s1 = arena.alloc_raw(ArrayBufferData::new(vec![1, 2, 3, 4]));
        let s2 = arena.alloc_raw(ArrayBufferData::host(12));
        let s3 = arena.alloc_raw(ArrayBufferData::new(vec![9; 8]));
        assert_eq!((s1, s2, s3), (1, 2, 3));
        assert_eq!(arena.bytes_raw(s1), Some(&[1, 2, 3, 4][..]));
        assert_eq!(arena.bytes_raw(s2), Some(&[][..]));
        assert_eq!(arena.get_raw(s2).map(ArrayBufferData::len), Some(12));
        assert_eq!(arena.bytes_raw(s3), Some(&[9; 8][..]));

        arena.bytes_raw_mut(s1).unwrap()[0] = 7;
        assert_eq!(arena.bytes_raw(s1), Some(&[7, 2, 3, 4][..]));

        arena.get_raw_mut(s1).unwrap().detach();
        assert!(arena.get_raw(s1).unwrap().is_detached());
        assert_eq!(arena.bytes_raw(s1), Some(&[][..]));
        assert_eq!(arena.buffer_bytes(), 8);
        assert_eq!(arena.recompute_bytes(), 8);

        assert!(arena.free_raw(s1).is_some());
        assert!(arena.get_raw(s1).is_none());
        assert_eq!(arena.bytes_raw(s1), Some(&[][..]));
        assert!(arena.free_raw(s1).is_none());
        assert_eq!(arena.live_len(), 2);
        assert_eq!(arena.buffer_bytes(), 8);
        assert_eq!(arena.recompute_bytes(), 8);

        assert!(arena.get_raw_mut(s3).unwrap().resize_owned(20));
        {
            let bytes = arena.bytes_raw(s3).unwrap();
            assert_eq!(&bytes[..8], &[9; 8][..]);
            assert_eq!(&bytes[8..], &[0; 12][..]);
        }
        assert_eq!(arena.buffer_bytes(), 20);
        assert_eq!(arena.recompute_bytes(), 20);
        assert!(arena.get_raw_mut(s3).unwrap().resize_owned(4));
        assert_eq!(arena.bytes_raw(s3), Some(&[9; 4][..]));
        assert_eq!(arena.buffer_bytes(), 4);
        assert_eq!(arena.recompute_bytes(), 4);
        assert!(!arena.get_raw_mut(s3).unwrap().resize_owned(usize::MAX));
        assert_eq!(arena.bytes_raw(s3), Some(&[9; 4][..]));
        assert_eq!(arena.buffer_bytes(), 4);
        assert_eq!(arena.recompute_bytes(), 4);
        assert!(!arena.get_raw_mut(s2).unwrap().resize_owned(4));

        let mut cloned = arena.clone();
        assert_eq!(cloned.live_len(), 2);
        assert_eq!(cloned.buffer_bytes(), 4);
        assert_eq!(cloned.recompute_bytes(), 4);
        cloned.bytes_raw_mut(s3).unwrap()[0] = 5;
        assert_eq!(arena.bytes_raw(s3), Some(&[9; 4][..]));

        let mut extra = Vec::with_capacity(5_000);
        for _ in 0..5_000 {
            extra.push(arena.alloc_raw(ArrayBufferData::new(vec![1])));
        }
        for raw in extra {
            let _ = arena.free_raw(raw);
        }
        let _ = arena.free_raw(s3);
        arena.trim(true);
        assert_eq!(arena.live_len(), 1);
        assert_eq!(arena.get_raw(s2).map(ArrayBufferData::len), Some(12));
        assert_eq!(arena.buffer_bytes(), 0);
        assert_eq!(arena.recompute_bytes(), 0);
        assert_eq!(arena.alloc_raw(ArrayBufferData::new(vec![42])), 1);
    }
}
