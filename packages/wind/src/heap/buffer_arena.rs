// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! One-based slot arena for `ArrayBufferData` whose free entries hold empty slices.
//! Hot TypedArray accesses borrow bytes directly without checking an `Option` discriminant.

use alloc::vec;
use alloc::vec::Vec;

use super::arena::{ArenaMeta, ArenaMutFixed, BufferBytes};
use super::bits::BitSet;
use super::data::{ArrayBufferData, TypedArrayData};

/// Non-`Option` storage for `ArrayBufferData` slots with separate occupancy tracking.
/// Free, detached, and host slots hold empty slices so hot lookups skip tag checks.
#[derive(Debug)]
pub(crate) struct BufferArena {
    slots: Vec<ArrayBufferData>,
    occupied: BitSet,
    meta: ArenaMeta,
    lazy_logical_bytes: u64,
}

pub(crate) const MAX_LIVE_LAZY_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub struct BufferMut<'a> {
    slot: &'a mut ArrayBufferData,
    bytes: &'a mut usize,
    lazy_bytes: &'a mut u64,
    before_bytes: usize,
    before_lazy: u64,
}

impl<'a> BufferMut<'a> {
    #[inline(always)]
    fn new(slot: &'a mut ArrayBufferData, bytes: &'a mut usize, lazy_bytes: &'a mut u64) -> Self {
        let before_bytes = slot.buffer_bytes();
        let before_lazy = slot.lazy_logical_bytes();
        Self {
            slot,
            bytes,
            lazy_bytes,
            before_bytes,
            before_lazy,
        }
    }
}

impl core::ops::Deref for BufferMut<'_> {
    type Target = ArrayBufferData;

    #[inline(always)]
    fn deref(&self) -> &ArrayBufferData {
        self.slot
    }
}

impl core::ops::DerefMut for BufferMut<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut ArrayBufferData {
        self.slot
    }
}

impl Drop for BufferMut<'_> {
    #[inline]
    fn drop(&mut self) {
        let after_bytes = self.slot.buffer_bytes();
        if after_bytes != self.before_bytes {
            *self.bytes = self.bytes.saturating_sub(self.before_bytes) + after_bytes;
        }
        let after_lazy = self.slot.lazy_logical_bytes();
        if after_lazy != self.before_lazy {
            *self.lazy_bytes = self.lazy_bytes.saturating_sub(self.before_lazy) + after_lazy;
        }
    }
}

impl Clone for BufferArena {
    #[inline(never)]
    #[optimize(size)]
    fn clone(&self) -> Self {
        let mut copy = Self {
            slots: self.slots.clone(),
            occupied: self.occupied.clone(),
            meta: self.meta.clone_for_snapshot(0),
            lazy_logical_bytes: 0,
        };
        let total = copy.recompute_bytes() + copy.live_len() * Self::SLOT_BYTES;
        copy.meta.set_bytes(total);
        copy.lazy_logical_bytes = copy.recompute_lazy_logical_bytes();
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
            meta: ArenaMeta::new(),
            lazy_logical_bytes: 0,
        }
    }

    /// Builds a zero-allocation placeholder arena for the static VM swap slot.
    /// Avoids placing a sentinel-slot allocation behind `Heap::cells`.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            slots: Vec::new(),
            occupied: BitSet::default(),
            meta: ArenaMeta::new(),
            lazy_logical_bytes: 0,
        }
    }

    #[inline(always)]
    pub fn alloc_raw(&mut self, value: ArrayBufferData) -> u32 {
        self.meta.add_bytes(value.buffer_bytes() + Self::SLOT_BYTES);
        self.lazy_logical_bytes += value.lazy_logical_bytes();
        if let Some(raw) = self.meta.take_free()
            && let Some(slot) = self.slots.get_mut(raw as usize)
        {
            debug_assert!(
                !self.occupied.contains(raw),
                "buffer arena free list returned live slot {raw}",
            );
            *slot = value;
            self.occupied.insert(raw);
            return raw;
        }
        let raw = super::budget::checked_arena_slot(self.slots.len());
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

    #[inline(always)]
    pub(crate) fn full_bytes_raw(&self, raw: u32) -> Option<&[u8]> {
        self.slots
            .get(raw as usize)
            .and_then(ArrayBufferData::owned)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn get_miss_raw(&self, fast: u32, index: u32) -> crate::value::Value {
        let Some(buf) = self.slots.get((fast >> 4) as usize) else {
            return crate::value::Value::EMPTY;
        };
        if buf.is_owned() {
            return crate::value::Value::UNDEFINED;
        }
        if !buf.is_lazy() {
            return crate::value::Value::EMPTY;
        }
        let shift = elem_shift((fast & 0xF) as u8);
        if index >= (buf.len() as u32 >> shift) {
            return crate::value::Value::UNDEFINED;
        }
        if ((index as usize) << shift) < buf.committed_len() || buf.bump_lazy_miss() {
            return crate::value::Value::EMPTY;
        }
        crate::value::Value::ZERO
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn set_miss_raw(&self, fast: u32, index: u32, value: crate::value::Value) -> bool {
        let Some(buf) = self.slots.get((fast >> 4) as usize) else {
            return false;
        };
        if buf.is_owned() {
            return true;
        }
        if !buf.is_lazy() {
            return false;
        }
        let kind = (fast & 0xF) as u8;
        let shift = elem_shift(kind);
        if index >= (buf.len() as u32 >> shift) {
            return true;
        }
        if ((index as usize) << shift) < buf.committed_len() || !is_zero_store(kind, value) {
            return false;
        }
        !buf.bump_lazy_miss()
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn get_view_miss(&self, view: &TypedArrayData, index: u32) -> crate::value::Value {
        if view.kind > crate::realm::TYPED_FLOAT64 || index >= view.length {
            return crate::value::Value::EMPTY;
        }
        let Some(buf) = self.slots.get(view.data as usize) else {
            return crate::value::Value::EMPTY;
        };
        if !buf.is_lazy() {
            return crate::value::Value::EMPTY;
        }
        let shift = elem_shift(view.kind);
        let start = view.byte_offset as usize + ((index as usize) << shift);
        if start < buf.committed_len() || start + (1 << shift) > buf.len() {
            return crate::value::Value::EMPTY;
        }
        if buf.bump_lazy_miss() {
            return crate::value::Value::EMPTY;
        }
        crate::value::Value::ZERO
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn set_view_miss(
        &self,
        view: &TypedArrayData,
        index: u32,
        value: crate::value::Value,
    ) -> bool {
        if view.kind > crate::realm::TYPED_FLOAT64 || index >= view.length {
            return false;
        }
        let Some(buf) = self.slots.get(view.data as usize) else {
            return false;
        };
        if !buf.is_lazy() {
            return false;
        }
        let shift = elem_shift(view.kind);
        let start = view.byte_offset as usize + ((index as usize) << shift);
        if start < buf.committed_len() || start + (1 << shift) > buf.len() {
            return false;
        }
        if !is_zero_store(view.kind, value) {
            return false;
        }
        !buf.bump_lazy_miss()
    }

    #[inline(always)]
    pub(crate) fn lazy_miss_ok(&self, raw: u32) -> bool {
        self.slots
            .get(raw as usize)
            .is_some_and(|buf| buf.is_lazy() && !buf.bump_lazy_miss())
    }

    #[inline]
    pub fn can_add_lazy(&self, delta: u64) -> bool {
        self.lazy_logical_bytes().saturating_add(delta) <= MAX_LIVE_LAZY_BYTES
    }

    #[inline]
    pub fn lazy_logical_bytes(&self) -> u64 {
        self.lazy_logical_bytes
    }

    pub fn recompute_lazy_logical_bytes(&self) -> u64 {
        self.slots
            .iter()
            .map(ArrayBufferData::lazy_logical_bytes)
            .sum()
    }

    /// Copies `len` bytes between two owned buffer slots without a temporary allocation.
    /// Uses `copy_within` on a single slot so overlapping ranges match a temporary copy.
    #[inline]
    pub(crate) fn copy_bytes_raw(
        &mut self,
        src_slot: u32,
        src_start: usize,
        dst_slot: u32,
        dst_start: usize,
        len: usize,
    ) -> bool {
        let src_idx = src_slot as usize;
        let dst_idx = dst_slot as usize;
        if src_idx == dst_idx {
            let Some(bytes) = self.slots.get_mut(dst_idx).and_then(|s| s.committed_mut()) else {
                return false;
            };
            let (Some(src_end), Some(dst_end)) =
                (src_start.checked_add(len), dst_start.checked_add(len))
            else {
                return false;
            };
            if src_end > bytes.len() || dst_end > bytes.len() {
                return false;
            }
            bytes.copy_within(src_start..src_end, dst_start);
            return true;
        }
        if src_idx >= self.slots.len() || dst_idx >= self.slots.len() {
            return false;
        }
        let (src, dst) = if src_idx < dst_idx {
            let (lo, hi) = self.slots.split_at_mut(dst_idx);
            (&lo[src_idx], &mut hi[0])
        } else {
            let (lo, hi) = self.slots.split_at_mut(src_idx);
            (&hi[0], &mut lo[dst_idx])
        };
        let (Some(src_bytes), Some(dst_bytes)) = (src.committed(), dst.committed_mut()) else {
            return false;
        };
        let Some(src_slice) = src_start
            .checked_add(len)
            .and_then(|end| src_bytes.get(src_start..end))
        else {
            return false;
        };
        let Some(dst_slice) = dst_start
            .checked_add(len)
            .and_then(|end| dst_bytes.get_mut(dst_start..end))
        else {
            return false;
        };
        dst_slice.copy_from_slice(src_slice);
        true
    }

    #[inline]
    pub fn get_raw(&self, raw: u32) -> Option<&ArrayBufferData> {
        if !self.occupied.contains(raw) {
            return None;
        }
        self.slots.get(raw as usize)
    }

    #[inline]
    pub fn get_raw_mut(&mut self, raw: u32) -> Option<BufferMut<'_>> {
        if !self.occupied.contains(raw) {
            return None;
        }
        let Self {
            slots,
            meta,
            lazy_logical_bytes,
            ..
        } = self;
        let slot = slots.get_mut(raw as usize)?;
        Some(BufferMut::new(slot, meta.bytes_mut(), lazy_logical_bytes))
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
        self.meta.release_slot(raw, bytes);
        self.lazy_logical_bytes = self
            .lazy_logical_bytes
            .saturating_sub(value.lazy_logical_bytes());
        Some(value)
    }

    pub(crate) fn begin_collection(&mut self) {
        self.meta.note_needed(self.live_len());
    }

    #[inline]
    pub(crate) fn imminent_growth(&self) -> Option<(usize, usize, usize)> {
        let cap = self.slots.capacity();
        let old_bytes = cap.saturating_mul(Self::SLOT_BYTES);
        if old_bytes < 128 * 1024 {
            return None;
        }
        let free_slots = self.meta.free_slots(self.slots.len(), cap);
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
        let capacity = self.slots.capacity();
        if !self
            .meta
            .should_trim(self.slots.len(), capacity, Self::SLOT_BYTES, at_once)
        {
            return;
        }
        let len = self.occupied.last().map_or(0, |last| last as usize) + 1;
        self.slots.truncate(len);
        self.slots.shrink_to_fit();
        self.occupied.truncate(len);
        let free: Vec<u32> = (1..len as u32)
            .rev()
            .filter(|&raw| !self.occupied.contains(raw))
            .collect();
        self.meta.finish_trim_with_free(len, free);
    }

    #[cfg(test)]
    pub(crate) fn capacity_bytes(&self) -> usize {
        self.slots.capacity() * Self::SLOT_BYTES
            + self.meta.free_capacity() * size_of::<u32>()
            + self.occupied.capacity_bytes()
    }

    #[inline]
    pub fn live_len(&self) -> usize {
        self.meta.live_len(self.slots.len())
    }

    #[inline(always)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.meta.bytes()
    }

    pub fn buffer_bytes(&self) -> usize {
        let slots = self.live_len() * Self::SLOT_BYTES;
        self.meta.bytes().saturating_sub(slots)
    }

    #[inline(always)]
    pub(crate) fn has_grown(&mut self) -> bool {
        self.meta.has_grown()
    }

    pub(crate) fn expect_growth(&mut self) {
        self.meta.expect_growth();
    }

    pub fn recompute_bytes(&self) -> usize {
        self.slots.iter().map(BufferBytes::buffer_bytes).sum()
    }

    /// Checks free-list uniqueness, handed-out disjointness, and exact `live_len`.
    /// Mirrors `Arena::check_free_list_invariants` using the separate `occupied` bitset.
    #[cfg(test)]
    pub(crate) fn check_free_list_invariants(&self, name: &str) {
        self.meta
            .check_free_list_invariants(name, self.slots.len(), |idx| {
                self.occupied.contains(idx as u32)
            });
    }
}

#[inline(always)]
fn elem_shift(kind: u8) -> u32 {
    match kind {
        crate::realm::TYPED_INT8
        | crate::realm::TYPED_UINT8
        | crate::realm::TYPED_UINT8_CLAMPED => 0,
        crate::realm::TYPED_INT16 | crate::realm::TYPED_UINT16 | crate::realm::TYPED_FLOAT16 => 1,
        crate::realm::TYPED_INT32 | crate::realm::TYPED_UINT32 | crate::realm::TYPED_FLOAT32 => 2,
        _ => 3,
    }
}

#[inline(always)]
fn is_zero_store(kind: u8, value: crate::value::Value) -> bool {
    match kind {
        crate::realm::TYPED_INT8 | crate::realm::TYPED_UINT8 => {
            (value.as_i32_unchecked() as u8) == 0
        }
        crate::realm::TYPED_UINT8_CLAMPED => value.as_i32_unchecked() <= 0,
        crate::realm::TYPED_INT16 | crate::realm::TYPED_UINT16 => {
            (value.as_i32_unchecked() as u16) == 0
        }
        crate::realm::TYPED_INT32 | crate::realm::TYPED_UINT32 => value.as_i32_unchecked() == 0,
        crate::realm::TYPED_FLOAT32 => {
            if value.is_i32() {
                value.as_i32_unchecked() == 0
            } else {
                (value.as_f64_unchecked() as f32).to_bits() == 0
            }
        }
        crate::realm::TYPED_FLOAT64 => {
            if value.is_i32() {
                value.as_i32_unchecked() == 0
            } else {
                value.as_f64_unchecked().to_bits() == 0
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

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
