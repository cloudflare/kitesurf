// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pointer-stable slab storage for closure upvalue lists of 1 to 5 captures and 6 to 511
//! captures, plus exact boxed slices above that, so `GetUpval` reads one uniform slice.

use core::num::NonZeroU32;
use core::sync::atomic::{AtomicU32, Ordering};
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::value::UpvalId;

mod large;
pub(crate) use large::MAX_SLAB_LARGE;

const KIND_MASK: u32 = 7;
const KIND_LARGE: u32 = 6;
const KIND_EMPTY: u32 = 7;
const CHUNK_SHIFT: u32 = 6;
const CHUNK_LEN: usize = 1 << CHUNK_SHIFT;
const CHUNK_MASK: usize = CHUNK_LEN - 1;
const CHUNK_LIMIT: [u16; 5] = [64, 64, 63, 64, 60];
const EMPTY_HEAD: u32 = u32::MAX;
const SENTINEL: UpvalId = UpvalId::new(NonZeroU32::MIN);

/// Packed non-zero handle to an immutable upvalue slice owned by `Heap::upval_lists`.
/// Low three bits encode length `1..=5`, `6` (large), or `7` (empty) for 12-byte `ClosureData`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpvalListId(NonZeroU32);

impl Default for UpvalListId {
    #[inline(always)]
    fn default() -> Self {
        Self::EMPTY
    }
}

impl UpvalListId {
    pub const EMPTY: Self = Self(NonZeroU32::new(KIND_EMPTY).unwrap());

    #[inline(always)]
    fn pack(kind: u32, idx: u32) -> Self {
        debug_assert!((1..=7).contains(&kind));
        debug_assert!(idx <= (u32::MAX >> 3));
        Self(NonZeroU32::new((idx << 3) | kind).expect("kind is nonzero"))
    }

    /// Returns `Some(1..=5)` for slab-backed lists and `None` for empty or large lists.
    /// Lets bound-call fast paths check capture counts with zero heap loads or slice calls.
    #[inline(always)]
    pub(crate) const fn small_len(self) -> Option<usize> {
        let kind = self.0.get() & KIND_MASK;
        if kind <= 5 { Some(kind as usize) } else { None }
    }

    #[inline(always)]
    pub(crate) const fn raw(self) -> u32 {
        self.0.get()
    }

    #[inline(always)]
    pub(crate) const fn from_raw(raw: u32) -> Option<Self> {
        match NonZeroU32::new(raw) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }
}

/// Sync interior-mutable slot backing `UpvalSlab` chunks without `&mut` chunk borrows.
/// Matches `UpvalId` layout so `RealmSnapshot` stays `Sync` and `ACTIVE_UPVALS` stays sound.
#[repr(transparent)]
#[derive(Debug)]
pub(crate) struct UpvalSlot(AtomicU32);

const _: () = assert!(size_of::<UpvalSlot>() == size_of::<UpvalId>());
const _: () = assert!(align_of::<UpvalSlot>() == align_of::<UpvalId>());

impl UpvalSlot {
    #[inline(always)]
    pub(crate) const fn new(id: UpvalId) -> Self {
        Self(AtomicU32::new(id.raw()))
    }

    #[inline(always)]
    pub(crate) fn raw(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }

    #[inline(always)]
    pub(crate) fn try_get(&self) -> Option<UpvalId> {
        NonZeroU32::new(self.raw()).map(UpvalId::new)
    }

    #[inline(always)]
    pub(crate) fn set(&self, id: UpvalId) {
        self.0.store(id.raw(), Ordering::Relaxed);
    }

    #[inline(always)]
    pub(crate) fn set_raw(&self, raw: u32) {
        self.0.store(raw, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn get(&self) -> UpvalId {
        self.try_get().expect("upval slot nonzero")
    }
}

/// Owns every live closure's upvalue slice in small chunks (1..=5), large slab chunks (6..=511),
/// or exact boxes (512+); `UpvalSlot` lets sibling writes/frees keep `ACTIVE_UPVALS`.
#[derive(Debug)]
pub(crate) struct UpvalSlab {
    chunks: Vec<Option<Box<[UpvalSlot; CHUNK_LEN]>>>,
    chunk_live: Vec<u16>,
    chunk_kind: Vec<u8>,
    free_chunks: Vec<u32>,
    free_head: [u32; 5],
    bump_chunk: [u32; 5],
    bump_off: [u16; 5],
    live_bytes: usize,
    large: Vec<Option<Box<[UpvalSlot]>>>,
    large_free: Vec<u32>,
    large_chunks: Vec<Option<Box<[UpvalSlot; large::LARGE_CHUNK_LEN]>>>,
    large_chunk_live: Vec<u16>,
    large_chunk_cls: Vec<u8>,
    large_free_chunks: Vec<u32>,
    large_free_head: [u32; large::LARGE_CLASSES],
    large_bump_chunk: [u32; large::LARGE_CLASSES],
    large_bump_off: [u16; large::LARGE_CLASSES],
}

impl Default for UpvalSlab {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            chunk_live: Vec::new(),
            chunk_kind: Vec::new(),
            free_chunks: Vec::new(),
            free_head: [EMPTY_HEAD; 5],
            bump_chunk: [0; 5],
            bump_off: [CHUNK_LEN as u16; 5],
            live_bytes: 0,
            large: Vec::new(),
            large_free: Vec::new(),
            large_chunks: Vec::new(),
            large_chunk_live: Vec::new(),
            large_chunk_cls: Vec::new(),
            large_free_chunks: Vec::new(),
            large_free_head: [EMPTY_HEAD; large::LARGE_CLASSES],
            large_bump_chunk: [0; large::LARGE_CLASSES],
            large_bump_off: [large::LARGE_CHUNK_LEN as u16; large::LARGE_CLASSES],
        }
    }
}

fn clone_chunk(chunk: &[UpvalSlot; CHUNK_LEN]) -> Box<[UpvalSlot; CHUNK_LEN]> {
    let copied: Vec<UpvalSlot> = chunk
        .iter()
        .map(|slot| UpvalSlot(AtomicU32::new(slot.raw())))
        .collect();
    copied
        .into_boxed_slice()
        .try_into()
        .expect("chunk length matches CHUNK_LEN")
}

fn clone_large(boxed: &[UpvalSlot]) -> Box<[UpvalSlot]> {
    boxed
        .iter()
        .map(|slot| UpvalSlot(AtomicU32::new(slot.raw())))
        .collect()
}

impl Clone for UpvalSlab {
    fn clone(&self) -> Self {
        Self {
            chunks: self
                .chunks
                .iter()
                .map(|slot| slot.as_deref().map(clone_chunk))
                .collect(),
            chunk_live: self.chunk_live.clone(),
            chunk_kind: self.chunk_kind.clone(),
            free_chunks: self.free_chunks.clone(),
            free_head: self.free_head,
            bump_chunk: self.bump_chunk,
            bump_off: self.bump_off,
            live_bytes: self.live_bytes,
            large: self
                .large
                .iter()
                .map(|slot| slot.as_deref().map(clone_large))
                .collect(),
            large_free: self.large_free.clone(),
            large_chunks: self
                .large_chunks
                .iter()
                .map(|slot| slot.as_deref().map(large::clone_large_chunk))
                .collect(),
            large_chunk_live: self.large_chunk_live.clone(),
            large_chunk_cls: self.large_chunk_cls.clone(),
            large_free_chunks: self.large_free_chunks.clone(),
            large_free_head: self.large_free_head,
            large_bump_chunk: self.large_bump_chunk,
            large_bump_off: self.large_bump_off,
        }
    }
}

impl UpvalSlab {
    #[inline(always)]
    pub(crate) fn alloc_one(&mut self, u0: UpvalId) -> UpvalListId {
        let head = self.free_head[0];
        if head != EMPTY_HEAD {
            let idx = (head - 1) as usize;
            let c = idx >> CHUNK_SHIFT;
            let off = idx & CHUNK_MASK;
            if let Some(chunk) = self.chunks.get(c).and_then(Option::as_deref)
                && let Some(live) = self.chunk_live.get_mut(c)
            {
                self.free_head[0] = chunk[off].raw();
                chunk[off].set(u0);
                *live += 1;
                self.live_bytes += size_of::<UpvalId>();
                return UpvalListId::pack(1, idx as u32);
            }
        }
        let off = usize::from(self.bump_off[0]);
        if off < usize::from(CHUNK_LIMIT[0]) {
            let c = self.bump_chunk[0] as usize;
            if let Some(chunk) = self.chunks.get(c).and_then(Option::as_deref)
                && let Some(live) = self.chunk_live.get_mut(c)
            {
                chunk[off].set(u0);
                self.bump_off[0] = (off + 1) as u16;
                *live += 1;
                self.live_bytes += size_of::<UpvalId>();
                return UpvalListId::pack(1, ((c << CHUNK_SHIFT) | off) as u32);
            }
        }
        self.alloc_one_slow(u0)
    }

    #[cold]
    #[inline(never)]
    fn alloc_one_slow(&mut self, u0: UpvalId) -> UpvalListId {
        let off = usize::from(self.bump_off[0]);
        if off < usize::from(CHUNK_LIMIT[0]) {
            let c = self.bump_chunk[0] as usize;
            if let Some(chunk) = self.chunks.get(c).and_then(Option::as_deref)
                && let Some(live) = self.chunk_live.get_mut(c)
            {
                chunk[off].set(u0);
                self.bump_off[0] = (off + 1) as u16;
                *live += 1;
                self.live_bytes += size_of::<UpvalId>();
                return UpvalListId::pack(1, ((c << CHUNK_SHIFT) | off) as u32);
            }
        }
        let c = self.open_chunk(1);
        if let Some(chunk) = self.chunks.get(c).and_then(Option::as_deref) {
            chunk[0].set(u0);
        }
        UpvalListId::pack(1, (c << CHUNK_SHIFT) as u32)
    }

    /// Reserves a `1..=5` upvalue slot on the slab and returns its slice and packed id.
    /// Callers write elements directly, avoiding a stack buffer and `memory.copy`.
    #[inline(always)]
    pub(crate) fn reserve_small_slot(&mut self, k: usize) -> Option<(&[UpvalSlot], UpvalListId)> {
        debug_assert!((1..=5).contains(&k));
        let cls = k - 1;
        let head = self.free_head[cls];
        if head != EMPTY_HEAD {
            let idx = (head - 1) as usize;
            let c = idx >> CHUNK_SHIFT;
            let off = idx & CHUNK_MASK;
            let chunk = self.chunks.get(c).and_then(Option::as_deref)?;
            let next = chunk.get(off)?.raw();
            let dst = chunk.get(off..off + k)?;
            self.free_head[cls] = next;
            if let Some(live) = self.chunk_live.get_mut(c) {
                *live += 1;
            }
            self.live_bytes += k * size_of::<UpvalId>();
            return Some((
                dst,
                UpvalListId::pack(k as u32, ((c << CHUNK_SHIFT) | off) as u32),
            ));
        }
        let off = usize::from(self.bump_off[cls]);
        if off < usize::from(CHUNK_LIMIT[cls]) {
            let c = self.bump_chunk[cls] as usize;
            let chunk = self.chunks.get(c).and_then(Option::as_deref)?;
            let dst = chunk.get(off..off + k)?;
            self.bump_off[cls] = (off + k) as u16;
            if let Some(live) = self.chunk_live.get_mut(c) {
                *live += 1;
            }
            self.live_bytes += k * size_of::<UpvalId>();
            return Some((
                dst,
                UpvalListId::pack(k as u32, ((c << CHUNK_SHIFT) | off) as u32),
            ));
        }
        let c = self.open_chunk(k);
        let dst = self.chunks.get(c).and_then(Option::as_deref)?.get(0..k)?;
        Some((dst, UpvalListId::pack(k as u32, (c << CHUNK_SHIFT) as u32)))
    }

    #[inline(never)]
    pub(crate) fn alloc_slice(&mut self, upvals: &[UpvalId]) -> UpvalListId {
        let k = upvals.len();
        if k == 0 {
            return UpvalListId::EMPTY;
        }
        if k > 5 {
            if k <= MAX_SLAB_LARGE {
                let id = self.alloc_large_slot(k);
                if let Some(dst) = self.slice_large_slab(id) {
                    for (slot, &upval) in dst.iter().zip(upvals) {
                        slot.set(upval);
                    }
                    return id;
                }
                self.free(id);
                return UpvalListId::EMPTY;
            }
            return self.alloc_large(upvals);
        }
        if let Some((dst, id)) = self.reserve_small_slot(k) {
            for (slot, &upval) in dst.iter().zip(upvals) {
                slot.set(upval);
            }
            return id;
        }
        UpvalListId::EMPTY
    }

    fn alloc_chunk() -> Box<[UpvalSlot; CHUNK_LEN]> {
        let slots: Vec<UpvalSlot> = (0..CHUNK_LEN).map(|_| UpvalSlot::new(SENTINEL)).collect();
        slots
            .into_boxed_slice()
            .try_into()
            .expect("chunk length matches CHUNK_LEN")
    }

    #[cold]
    #[inline(never)]
    fn open_chunk(&mut self, k: usize) -> usize {
        let fresh = Self::alloc_chunk();
        let c = if let Some(slot) = self.free_chunks.pop() {
            let c = slot as usize;
            self.chunks[c] = Some(fresh);
            c
        } else {
            let c = self.chunks.len();
            assert!(
                (c << CHUNK_SHIFT) <= super::budget::MAX_UPVAL_LIST_INDEX - CHUNK_MASK,
                "UpvalListId chunk index exhausted 29-bit handle space"
            );
            self.chunks.push(Some(fresh));
            self.chunk_live.push(0);
            self.chunk_kind.push(0);
            c
        };
        self.chunk_live[c] = 1;
        self.chunk_kind[c] = k as u8;
        self.bump_chunk[k - 1] = c as u32;
        self.bump_off[k - 1] = k as u16;
        self.live_bytes += k * size_of::<UpvalId>();
        c
    }

    /// Stores a pre-allocated `> 5` upvalue slice without copying it into a second box.
    /// Keeps `alloc_upval_list_large` to one allocation when turning a `Vec` into a box.
    #[cold]
    #[inline(never)]
    pub(crate) fn alloc_large_boxed(&mut self, boxed: Box<[UpvalSlot]>) -> UpvalListId {
        self.live_bytes += size_of_val(&*boxed);
        if let Some(slot) = self.large_free.pop()
            && let Some(entry) = self.large.get_mut(slot as usize)
        {
            assert!(slot <= large::LARGE_INDEX_MASK);
            *entry = Some(boxed);
            return UpvalListId::pack(KIND_LARGE, large::LARGE_OVERFLOW_BIT | slot);
        }
        let slot = self.large.len();
        assert!(
            slot <= large::LARGE_INDEX_MASK as usize,
            "UpvalListId overflow index exhausted 28-bit handle space"
        );
        self.large.push(Some(boxed));
        UpvalListId::pack(KIND_LARGE, large::LARGE_OVERFLOW_BIT | slot as u32)
    }

    #[cold]
    #[inline(never)]
    fn alloc_large(&mut self, upvals: &[UpvalId]) -> UpvalListId {
        let boxed: Box<[UpvalSlot]> = upvals.iter().copied().map(UpvalSlot::new).collect();
        self.alloc_large_boxed(boxed)
    }

    /// Reads a 1..=5 upvalue slice directly when the caller already verified `len <= 5`.
    /// Avoids emitting a `large_box` fallback call in bound-call hot paths.
    #[inline(always)]
    pub(crate) fn slice_small(&self, id: UpvalListId) -> &[UpvalSlot] {
        let raw = id.0.get();
        let len = (raw & KIND_MASK) as usize;
        let idx = (raw >> 3) as usize;
        let off = idx & CHUNK_MASK;
        self.chunks
            .get(idx >> CHUNK_SHIFT)
            .and_then(Option::as_deref)
            .and_then(|chunk| chunk.get(off..off + len))
            .unwrap_or(&[])
    }

    #[inline(always)]
    pub(crate) fn slice(&self, id: UpvalListId) -> &[UpvalSlot] {
        let raw = id.0.get();
        let len = (raw & KIND_MASK) as usize;
        if len <= 5 {
            let idx = (raw >> 3) as usize;
            let off = idx & CHUNK_MASK;
            return self
                .chunks
                .get(idx >> CHUNK_SHIFT)
                .and_then(Option::as_deref)
                .and_then(|chunk| chunk.get(off..off + len))
                .unwrap_or(&[]);
        }
        if len != KIND_LARGE as usize {
            return &[];
        }
        let slot = raw >> 3;
        if slot & large::LARGE_OVERFLOW_BIT == 0 {
            let idx = slot as usize;
            let off = idx & large::LARGE_CHUNK_MASK;
            if let Some(chunk) = self.large_chunk(idx >> large::LARGE_CHUNK_SHIFT) {
                let len = chunk[off].raw() as usize;
                return chunk.get(off + 1..off + 1 + len).unwrap_or(&[]);
            }
            return &[];
        }
        self.large_box(slot & large::LARGE_INDEX_MASK)
            .map_or(&[], |boxed| boxed)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::borrowed_box)]
    fn large_box(&self, idx: u32) -> Option<&Box<[UpvalSlot]>> {
        self.large.get(idx as usize)?.as_ref()
    }

    #[inline(always)]
    pub(crate) fn free(&mut self, id: UpvalListId) {
        let raw = id.0.get();
        let kind = raw & KIND_MASK;
        if kind == KIND_EMPTY {
            return;
        }
        if kind <= 5 {
            let k = kind as usize;
            let cls = k - 1;
            let idx = (raw >> 3) as usize;
            let c = idx >> CHUNK_SHIFT;
            let off = idx & CHUNK_MASK;
            let link = UpvalId::new(NonZeroU32::new(self.free_head[cls]).expect("nonzero"));
            self.chunks[c].as_deref().expect("free chunk live")[off].set(link);
            self.free_head[cls] = (idx as u32) + 1;
            self.chunk_live[c] -= 1;
            self.live_bytes -= k * size_of::<UpvalId>();
        } else {
            self.free_large_entry(raw >> 3);
        }
    }

    #[inline(always)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.live_bytes
    }

    pub(crate) fn trim(&mut self, at_once: bool) {
        let empty_chunks = self
            .chunks
            .iter()
            .enumerate()
            .filter(|&(c, chunk)| chunk.is_some() && self.chunk_live[c] == 0)
            .count();
        if empty_chunks > 0 && (at_once || empty_chunks > 32) {
            for cls in 0..5 {
                let mut cur = self.free_head[cls];
                let mut new_head = EMPTY_HEAD;
                while cur != EMPTY_HEAD {
                    let idx = (cur - 1) as usize;
                    let c = idx >> CHUNK_SHIFT;
                    let off = idx & CHUNK_MASK;
                    let next = self.chunks[c].as_deref().expect("free chunk live")[off].raw();
                    if self.chunk_live[c] != 0 {
                        let link = UpvalId::new(NonZeroU32::new(new_head).expect("nonzero"));
                        self.chunks[c].as_deref().expect("free chunk live")[off].set(link);
                        new_head = (idx as u32) + 1;
                    }
                    cur = next;
                }
                self.free_head[cls] = new_head;
            }
            for c in 0..self.chunks.len() {
                if self.chunks[c].is_some() && self.chunk_live[c] == 0 {
                    let cls = (self.chunk_kind[c] as usize).saturating_sub(1);
                    if cls < 5 && self.bump_chunk[cls] as usize == c {
                        self.bump_off[cls] = CHUNK_LEN as u16;
                    }
                    self.chunks[c] = None;
                    self.chunk_kind[c] = 0;
                }
            }
            while self.chunks.last().is_some_and(Option::is_none) {
                self.chunks.pop();
                self.chunk_live.pop();
                self.chunk_kind.pop();
            }
            if self.chunks.is_empty() {
                self.chunks = Vec::new();
                self.chunk_live = Vec::new();
                self.chunk_kind = Vec::new();
                self.free_chunks = Vec::new();
            } else {
                if self.chunks.capacity() > self.chunks.len() * 2 + 16 {
                    self.chunks.shrink_to_fit();
                    self.chunk_live.shrink_to_fit();
                    self.chunk_kind.shrink_to_fit();
                }
                self.free_chunks.clear();
                for c in (0..self.chunks.len()).rev() {
                    if self.chunks[c].is_none() {
                        self.free_chunks.push(c as u32);
                    }
                }
                if self.free_chunks.capacity() > self.free_chunks.len() * 2 + 16 {
                    self.free_chunks.shrink_to_fit();
                }
            }
        }
        self.trim_large_chunks(at_once);
        while self.large.last().is_some_and(Option::is_none) {
            self.large.pop();
        }
        if self.large.is_empty() {
            self.large = Vec::new();
            self.large_free = Vec::new();
        } else {
            let len = self.large.len() as u32;
            self.large_free.retain(|&slot| slot < len);
            self.large.shrink_to_fit();
            self.large_free.shrink_to_fit();
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity_bytes(&self) -> usize {
        let live_chunks = self.chunks.iter().filter(|chunk| chunk.is_some()).count();
        self.chunks.capacity() * size_of::<Option<Box<[UpvalSlot; CHUNK_LEN]>>>()
            + self.chunk_live.capacity() * size_of::<u16>()
            + self.chunk_kind.capacity()
            + self.free_chunks.capacity() * size_of::<u32>()
            + live_chunks * CHUNK_LEN * size_of::<UpvalId>()
            + self.large.capacity() * size_of::<Option<Box<[UpvalSlot]>>>()
            + self.large_free.capacity() * size_of::<u32>()
            + self
                .large
                .iter()
                .flatten()
                .map(|boxed| size_of_val(&**boxed))
                .sum::<usize>()
            + self.large_slab_capacity_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn upval(n: u32) -> UpvalId {
        UpvalId::new(NonZeroU32::new(n).expect("nonzero"))
    }

    fn read_slice(slice: &[UpvalSlot]) -> Vec<UpvalId> {
        slice.iter().map(UpvalSlot::get).collect()
    }

    #[test]
    fn slab_sizes_pointer_stability_and_chunk_trimming() {
        let vals: Vec<UpvalId> = (1..=9).map(upval).collect();
        let mut slab = UpvalSlab::default();
        let empty = slab.alloc_slice(&[]);
        let l1 = slab.alloc_slice(&vals[..1]);
        let l2 = slab.alloc_slice(&vals[..2]);
        let l3 = slab.alloc_slice(&vals[..3]);
        let l4 = slab.alloc_slice(&vals[..4]);
        let l5 = slab.alloc_slice(&vals[..5]);
        let l6 = slab.alloc_slice(&vals[..6]);
        let l9 = slab.alloc_slice(&vals[..9]);
        assert_eq!(read_slice(slab.slice(empty)), &[]);
        assert_eq!(empty.small_len(), None);
        for (id, len) in [
            (l1, 1),
            (l2, 2),
            (l3, 3),
            (l4, 4),
            (l5, 5),
            (l6, 6),
            (l9, 9),
        ] {
            assert_eq!(read_slice(slab.slice(id)), &vals[..len]);
        }
        for (id, len) in [(l1, 1), (l2, 2), (l3, 3), (l4, 4), (l5, 5)] {
            assert_eq!(id.small_len(), Some(len));
            assert_eq!(read_slice(slab.slice_small(id)), &vals[..len]);
        }
        assert_eq!(l6.small_len(), None);
        assert_eq!(l9.small_len(), None);
        assert_eq!(slab.held_bytes(), (1 + 2 + 3 + 4 + 5 + 6 + 9) * 4);
        assert_eq!(slab.held_bytes(), 120);

        let one = vals[0];
        let first = slab.alloc_one(one);
        let first_ptr = slab.slice(first).as_ptr();
        let mut ones = Vec::with_capacity(600);
        ones.push(first);
        for _ in 1..600 {
            ones.push(slab.alloc_one(one));
        }
        assert!(slab.chunks.len() >= 2);
        assert_eq!(read_slice(slab.slice(first)), &[one]);
        assert_eq!(slab.slice(first).as_ptr(), first_ptr);

        let chunks_before = slab.chunks.len();
        let cap_before = slab.capacity_bytes();
        for &id in &ones[1..] {
            slab.free(id);
        }
        slab.free(l9);
        slab.trim(true);
        assert!(slab.chunks.len() < chunks_before);
        assert!(cap_before >= slab.capacity_bytes() + 2048);
        assert_eq!(read_slice(slab.slice(first)), &[one]);
        assert_eq!(slab.slice(first).as_ptr(), first_ptr);

        slab.free(empty);
        slab.free(l1);
        slab.free(l2);
        slab.free(l3);
        slab.free(l4);
        slab.free(l5);
        slab.free(l6);
        slab.free(first);
        slab.trim(true);
        assert_eq!(slab.held_bytes(), 0);
        assert!(slab.chunks.is_empty());
    }

    #[test]
    fn reserve_small_slot_alloc_one_and_alloc_large_boxed_round_trip() {
        let mut slab = UpvalSlab::default();
        let first_val = upval(1);
        let first = slab.alloc_one(first_val);
        assert_eq!(read_slice(slab.slice(first)), &[first_val]);
        assert_eq!(slab.held_bytes(), 4);
        let ptr0 = slab.slice(first).as_ptr();
        let second_val = upval(2);
        let second = slab.alloc_one(second_val);
        assert_eq!(read_slice(slab.slice(second)), &[second_val]);
        assert_eq!(slab.held_bytes(), 8);
        slab.free(first);
        assert_eq!(slab.held_bytes(), 4);
        let reused_val = upval(3);
        let reused = slab.alloc_one(reused_val);
        assert_eq!(reused, first);
        assert_eq!(read_slice(slab.slice(reused)), &[reused_val]);
        assert_eq!(slab.slice(reused).as_ptr(), ptr0);
        assert_eq!(slab.held_bytes(), 8);
        slab.free(second);
        slab.free(reused);
        slab.trim(true);
        assert_eq!(slab.held_bytes(), 0);
        assert!(slab.chunks.is_empty());

        for k in 1..=5 {
            let mut slab = UpvalSlab::default();
            let count = usize::from(CHUNK_LIMIT[k - 1]) / k + 2;
            let mut ids = Vec::with_capacity(count);
            let mut expected = Vec::with_capacity(count);
            for i in 0..count {
                let (dst, id) = slab.reserve_small_slot(k).expect("slot");
                assert_eq!(dst.len(), k);
                let mut values = Vec::with_capacity(k);
                for (j, cell) in dst.iter().enumerate() {
                    let value = upval((((i * k + j) % 16) + 1) as u32);
                    cell.set(value);
                    values.push(value);
                }
                assert_eq!(read_slice(slab.slice(id)), values.as_slice());
                assert_eq!(read_slice(slab.slice_small(id)), values.as_slice());
                assert_eq!(id.small_len(), Some(k));
                ids.push(id);
                expected.push(values);
                assert_eq!(slab.held_bytes(), (i + 1) * k * 4);
            }
            assert!(slab.chunks.len() >= 2);
            let half = count / 2;
            for &id in &ids[..half] {
                slab.free(id);
            }
            assert_eq!(slab.held_bytes(), (count - half) * k * 4);
            let mut reused_ids = Vec::with_capacity(half);
            for i in 0..half {
                let (dst, id) = slab.reserve_small_slot(k).expect("reused slot");
                assert_eq!(dst.len(), k);
                let mut values = Vec::with_capacity(k);
                for (j, cell) in dst.iter().enumerate() {
                    let value = upval((((i * k + j + 7) % 16) + 1) as u32);
                    cell.set(value);
                    values.push(value);
                }
                assert!(ids[..half].contains(&id));
                assert_eq!(read_slice(slab.slice(id)), values.as_slice());
                assert_eq!(read_slice(slab.slice_small(id)), values.as_slice());
                reused_ids.push((id, values));
                assert_eq!(slab.held_bytes(), ((count - half) + i + 1) * k * 4);
            }
            for (i, &id) in ids[half..].iter().enumerate() {
                let values = expected[half + i].as_slice();
                assert_eq!(read_slice(slab.slice(id)), values);
                assert_eq!(read_slice(slab.slice_small(id)), values);
            }
            for (id, values) in &reused_ids {
                assert_eq!(read_slice(slab.slice(*id)), values.as_slice());
                assert_eq!(read_slice(slab.slice_small(*id)), values.as_slice());
            }
            for &id in &ids[half..] {
                slab.free(id);
            }
            for &(id, _) in &reused_ids {
                slab.free(id);
            }
            assert_eq!(slab.held_bytes(), 0);
            slab.trim(true);
            assert_eq!(slab.held_bytes(), 0);
            assert!(slab.chunks.is_empty());
        }

        let mut slab = UpvalSlab::default();
        let vals: Vec<UpvalId> = (1..=8).map(upval).collect();
        let l6 = slab.alloc_large_boxed(vals[..6].iter().copied().map(UpvalSlot::new).collect());
        let l8 = slab.alloc_large_boxed(vals[..8].iter().copied().map(UpvalSlot::new).collect());
        assert_eq!(read_slice(slab.slice(l6)), &vals[..6]);
        assert_eq!(read_slice(slab.slice(l8)), &vals[..8]);
        assert_eq!(l6.small_len(), None);
        assert_eq!(l8.small_len(), None);
        assert_eq!(slab.held_bytes(), (6 + 8) * 4);
        slab.free(l6);
        assert_eq!(slab.held_bytes(), 8 * 4);
        let l7 = slab.alloc_large_boxed(vals[..7].iter().copied().map(UpvalSlot::new).collect());
        assert_eq!(l7, l6);
        assert_eq!(read_slice(slab.slice(l7)), &vals[..7]);
        assert_eq!(l7.small_len(), None);
        assert_eq!(slab.held_bytes(), (8 + 7) * 4);
        slab.free(l8);
        slab.free(l7);
        assert_eq!(slab.held_bytes(), 0);
        slab.trim(true);
        assert_eq!(slab.held_bytes(), 0);
        assert!(slab.chunks.is_empty());
        assert!(slab.large.is_empty());
    }

    #[test]
    fn cloned_slab_stays_independent_after_mutations_and_trim() {
        let vals: Vec<UpvalId> = (1..=7).map(upval).collect();
        let mut slab = UpvalSlab::default();
        let one = slab.alloc_slice(&vals[..1]);
        let three = slab.alloc_slice(&vals[..3]);
        let seven = slab.alloc_slice(&vals[..7]);
        let held = slab.held_bytes();
        let mut clone = slab.clone();
        assert_eq!(read_slice(clone.slice(one)), &vals[..1]);
        assert_eq!(read_slice(clone.slice(three)), &vals[..3]);
        assert_eq!(read_slice(clone.slice(seven)), &vals[..7]);
        clone.free(one);
        clone.free(three);
        clone.free(seven);
        clone.trim(true);
        assert_eq!(clone.held_bytes(), 0);
        assert_eq!(read_slice(slab.slice(one)), &vals[..1]);
        assert_eq!(read_slice(slab.slice(three)), &vals[..3]);
        assert_eq!(read_slice(slab.slice(seven)), &vals[..7]);
        assert_eq!(slab.held_bytes(), held);
    }

    #[test]
    fn open_chunk_reuses_lowest_free_chunk_and_clears_on_trim() {
        let one = upval(1);
        let mut slab = UpvalSlab::default();
        let mut groups: [Vec<UpvalListId>; 4] = Default::default();
        for group in &mut groups {
            for _ in 0..CHUNK_LEN {
                group.push(slab.alloc_one(one));
            }
        }
        assert_eq!(slab.chunks.len(), 4);
        let [g0, g1, g2, g3] = &mut groups;

        for id in g0.drain(..).chain(g2.drain(..)) {
            slab.free(id);
        }
        slab.trim(true);
        assert_eq!(slab.chunks.len(), 4);
        assert!(slab.chunks[0].is_none());
        assert!(slab.chunks[2].is_none());
        assert_eq!(slab.free_chunks, vec![2, 0]);

        for _ in 0..CHUNK_LEN {
            g0.push(slab.alloc_one(one));
        }
        assert!(slab.chunks[0].is_some());
        assert!(slab.chunks[2].is_none());
        assert_eq!(slab.free_chunks, vec![2]);

        g2.push(slab.alloc_one(one));
        assert!(slab.chunks[2].is_some());
        assert!(slab.free_chunks.is_empty());

        for id in g2.drain(..).chain(g3.drain(..)) {
            slab.free(id);
        }
        slab.trim(true);
        assert_eq!(slab.chunks.len(), 2);
        assert!(slab.free_chunks.is_empty());

        for id in g0.drain(..).chain(g1.drain(..)) {
            slab.free(id);
        }
        slab.trim(true);
        assert!(slab.chunks.is_empty());
        assert!(slab.free_chunks.is_empty());
        assert_eq!(slab.held_bytes(), 0);
        assert_eq!(slab.capacity_bytes(), 0);
    }
}
