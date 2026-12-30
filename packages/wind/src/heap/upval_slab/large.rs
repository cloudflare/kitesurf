// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::AtomicU32;

use super::{EMPTY_HEAD, KIND_LARGE, SENTINEL, UpvalListId, UpvalSlab, UpvalSlot};
use crate::value::UpvalId;

pub(super) const LARGE_CHUNK_SHIFT: u32 = 9;
pub(super) const LARGE_CHUNK_LEN: usize = 1 << LARGE_CHUNK_SHIFT;
pub(super) const LARGE_CHUNK_MASK: usize = LARGE_CHUNK_LEN - 1;
pub(crate) const MAX_SLAB_LARGE: usize = LARGE_CHUNK_LEN - 1;
pub(super) const LARGE_CLASSES: usize = 12;
pub(super) const LARGE_OVERFLOW_BIT: u32 = 1 << 28;
pub(super) const LARGE_INDEX_MASK: u32 = LARGE_OVERFLOW_BIT - 1;
const LARGE_STRIDE: [u16; LARGE_CLASSES] = [8, 12, 16, 24, 32, 48, 64, 96, 128, 170, 256, 512];
const LARGE_LIMIT: [u16; LARGE_CLASSES] =
    [512, 504, 512, 504, 512, 480, 512, 480, 512, 510, 512, 512];

#[inline(always)]
const fn large_class(k: usize) -> usize {
    debug_assert!(k >= 6 && k <= MAX_SLAB_LARGE);
    match k {
        6..=7 => 0,
        8..=11 => 1,
        12..=15 => 2,
        16..=23 => 3,
        24..=31 => 4,
        32..=47 => 5,
        48..=63 => 6,
        64..=95 => 7,
        96..=127 => 8,
        128..=169 => 9,
        170..=255 => 10,
        _ => 11,
    }
}

pub(super) fn clone_large_chunk(
    chunk: &[UpvalSlot; LARGE_CHUNK_LEN],
) -> Box<[UpvalSlot; LARGE_CHUNK_LEN]> {
    let copied: Vec<UpvalSlot> = chunk
        .iter()
        .map(|slot| UpvalSlot(AtomicU32::new(slot.raw())))
        .collect();
    copied
        .into_boxed_slice()
        .try_into()
        .expect("chunk length matches LARGE_CHUNK_LEN")
}

fn alloc_large_chunk() -> Box<[UpvalSlot; LARGE_CHUNK_LEN]> {
    let slots: Vec<UpvalSlot> = (0..LARGE_CHUNK_LEN)
        .map(|_| UpvalSlot::new(SENTINEL))
        .collect();
    slots
        .into_boxed_slice()
        .try_into()
        .expect("chunk length matches LARGE_CHUNK_LEN")
}

impl UpvalSlab {
    #[inline(always)]
    pub(crate) fn alloc_large_slot(&mut self, k: usize) -> UpvalListId {
        let cls = large_class(k);
        let head = self.large_free_head[cls];
        if head != EMPTY_HEAD {
            let slot = head - 1;
            let c = (slot as usize) >> LARGE_CHUNK_SHIFT;
            let off = (slot as usize) & LARGE_CHUNK_MASK;
            if let Some(chunk) = self.large_chunks.get(c).and_then(Option::as_deref) {
                let next = chunk[off].raw();
                self.large_free_head[cls] = next;
                chunk[off].set_raw(k as u32);
                self.large_chunk_live[c] += 1;
                self.live_bytes += k * size_of::<UpvalId>();
                return UpvalListId::pack(KIND_LARGE, slot);
            }
        }
        self.alloc_large_slot_slow(cls, k)
    }

    #[inline(never)]
    fn alloc_large_slot_slow(&mut self, cls: usize, k: usize) -> UpvalListId {
        let off = usize::from(self.large_bump_off[cls]);
        if off < usize::from(LARGE_LIMIT[cls]) {
            let c = self.large_bump_chunk[cls] as usize;
            if let Some(chunk) = self.large_chunks.get(c).and_then(Option::as_deref) {
                chunk[off].set_raw(k as u32);
                self.large_bump_off[cls] = (off + usize::from(LARGE_STRIDE[cls])) as u16;
                self.large_chunk_live[c] += 1;
                self.live_bytes += k * size_of::<UpvalId>();
                return UpvalListId::pack(KIND_LARGE, ((c << LARGE_CHUNK_SHIFT) | off) as u32);
            }
        }
        let c = self.open_large_chunk(cls, k);
        UpvalListId::pack(KIND_LARGE, (c << LARGE_CHUNK_SHIFT) as u32)
    }

    #[cold]
    #[inline(never)]
    fn open_large_chunk(&mut self, cls: usize, k: usize) -> usize {
        let fresh = alloc_large_chunk();
        fresh[0].set_raw(k as u32);
        let c = if let Some(slot) = self.large_free_chunks.pop() {
            let c = slot as usize;
            self.large_chunks[c] = Some(fresh);
            c
        } else {
            let c = self.large_chunks.len();
            assert!(
                (c << LARGE_CHUNK_SHIFT) <= (LARGE_INDEX_MASK as usize) - LARGE_CHUNK_MASK,
                "UpvalListId large slab chunk index exhausted handle space"
            );
            self.large_chunks.push(Some(fresh));
            self.large_chunk_live.push(0);
            self.large_chunk_cls.push(0);
            c
        };
        self.large_chunk_live[c] = 1;
        self.large_chunk_cls[c] = cls as u8;
        self.large_bump_chunk[cls] = c as u32;
        self.large_bump_off[cls] = LARGE_STRIDE[cls];
        self.live_bytes += k * size_of::<UpvalId>();
        c
    }

    #[inline(always)]
    pub(crate) fn slice_large_slab(&self, id: UpvalListId) -> Option<&[UpvalSlot]> {
        let slot = (id.0.get() >> 3) as usize;
        let chunk = self
            .large_chunks
            .get(slot >> LARGE_CHUNK_SHIFT)?
            .as_deref()?;
        let off = slot & LARGE_CHUNK_MASK;
        let len = chunk[off].raw() as usize;
        chunk.get(off + 1..off + 1 + len)
    }

    // Returns a thin array reference rather than a slice so `UpvalSlab::slice` stays
    // free of Wasm shadow-stack sret spills when inlined into `run_u32`.
    #[cold]
    #[inline(never)]
    pub(super) fn large_chunk(&self, c: usize) -> Option<&[UpvalSlot; LARGE_CHUNK_LEN]> {
        self.large_chunks.get(c)?.as_deref()
    }

    #[inline(never)]
    pub(super) fn free_large_entry(&mut self, slot: u32) {
        if slot & LARGE_OVERFLOW_BIT != 0 {
            self.free_overflow(slot & LARGE_INDEX_MASK);
            return;
        }
        let c = (slot as usize) >> LARGE_CHUNK_SHIFT;
        let off = (slot as usize) & LARGE_CHUNK_MASK;
        let chunk = self.large_chunks[c]
            .as_deref()
            .expect("free large chunk live");
        let len = chunk[off].raw() as usize;
        let cls = self.large_chunk_cls[c] as usize;
        chunk[off].set_raw(self.large_free_head[cls]);
        self.large_free_head[cls] = slot + 1;
        self.large_chunk_live[c] -= 1;
        self.live_bytes -= len * size_of::<UpvalId>();
    }

    #[cold]
    #[inline(never)]
    fn free_overflow(&mut self, slot: u32) {
        let Some(boxed) = self.large.get_mut(slot as usize).and_then(Option::take) else {
            return;
        };
        self.live_bytes = self.live_bytes.saturating_sub(size_of_val(&*boxed));
        self.large_free.push(slot);
    }

    pub(super) fn trim_large_chunks(&mut self, at_once: bool) {
        let empty = self
            .large_chunks
            .iter()
            .enumerate()
            .filter(|&(c, chunk)| chunk.is_some() && self.large_chunk_live[c] == 0)
            .count();
        if empty == 0 || (!at_once && empty <= 8) {
            return;
        }
        self.unlink_empty_large_free_lists();
        self.drop_empty_large_chunks();
        self.compact_large_chunk_vecs();
    }

    fn unlink_empty_large_free_lists(&mut self) {
        for cls in 0..LARGE_CLASSES {
            let mut cur = self.large_free_head[cls];
            let mut new_head = EMPTY_HEAD;
            while cur != EMPTY_HEAD {
                let idx = (cur - 1) as usize;
                let c = idx >> LARGE_CHUNK_SHIFT;
                let off = idx & LARGE_CHUNK_MASK;
                let chunk = self.large_chunks[c]
                    .as_deref()
                    .expect("free large chunk live");
                let next = chunk[off].raw();
                if self.large_chunk_live[c] != 0 {
                    chunk[off].set_raw(new_head);
                    new_head = (idx as u32) + 1;
                }
                cur = next;
            }
            self.large_free_head[cls] = new_head;
        }
    }

    fn drop_empty_large_chunks(&mut self) {
        for c in 0..self.large_chunks.len() {
            if self.large_chunks[c].is_some() && self.large_chunk_live[c] == 0 {
                let cls = self.large_chunk_cls[c] as usize;
                if self.large_bump_chunk[cls] as usize == c {
                    self.large_bump_off[cls] = LARGE_CHUNK_LEN as u16;
                }
                self.large_chunks[c] = None;
                self.large_chunk_cls[c] = 0;
            }
        }
    }

    fn compact_large_chunk_vecs(&mut self) {
        while self.large_chunks.last().is_some_and(Option::is_none) {
            self.large_chunks.pop();
            self.large_chunk_live.pop();
            self.large_chunk_cls.pop();
        }
        if self.large_chunks.is_empty() {
            self.large_chunks = Vec::new();
            self.large_chunk_live = Vec::new();
            self.large_chunk_cls = Vec::new();
            self.large_free_chunks = Vec::new();
            return;
        }
        if self.large_chunks.capacity() > self.large_chunks.len() * 2 + 16 {
            self.large_chunks.shrink_to_fit();
            self.large_chunk_live.shrink_to_fit();
            self.large_chunk_cls.shrink_to_fit();
        }
        self.large_free_chunks.clear();
        for c in (0..self.large_chunks.len()).rev() {
            if self.large_chunks[c].is_none() {
                self.large_free_chunks.push(c as u32);
            }
        }
        if self.large_free_chunks.capacity() > self.large_free_chunks.len() * 2 + 16 {
            self.large_free_chunks.shrink_to_fit();
        }
    }

    #[cfg(test)]
    pub(super) fn large_slab_capacity_bytes(&self) -> usize {
        let live_chunks = self
            .large_chunks
            .iter()
            .filter(|chunk| chunk.is_some())
            .count();
        self.large_chunks.capacity() * size_of::<Option<Box<[UpvalSlot; LARGE_CHUNK_LEN]>>>()
            + self.large_chunk_live.capacity() * size_of::<u16>()
            + self.large_chunk_cls.capacity()
            + self.large_free_chunks.capacity() * size_of::<u32>()
            + live_chunks * LARGE_CHUNK_LEN * size_of::<UpvalId>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::num::NonZeroU32;

    fn upval(n: u32) -> UpvalId {
        UpvalId::new(NonZeroU32::new(n).expect("nonzero"))
    }

    fn read_slice(slice: &[UpvalSlot]) -> Vec<UpvalId> {
        slice.iter().map(UpvalSlot::get).collect()
    }

    #[test]
    fn large_slab_all_class_boundaries_and_overflow() {
        let vals: Vec<UpvalId> = (1..=600).map(upval).collect();
        let mut slab = UpvalSlab::default();
        let lengths = [
            6, 7, 8, 11, 12, 15, 16, 23, 24, 31, 32, 47, 48, 63, 64, 95, 96, 127, 128, 169, 170,
            255, 256, 511, 512, 600,
        ];
        let mut ids = Vec::with_capacity(lengths.len());
        let mut held = 0;
        for &k in &lengths {
            let id = slab.alloc_slice(&vals[..k]);
            held += k * 4;
            assert_eq!(id.small_len(), None);
            assert_eq!(read_slice(slab.slice(id)), &vals[..k]);
            assert_eq!(slab.held_bytes(), held);
            ids.push(id);
        }
        assert_eq!(slab.large_chunks.len(), LARGE_CLASSES + 1);
        assert_eq!(slab.large.len(), 2);
        for &id in &ids {
            slab.free(id);
        }
        slab.trim(true);
        assert_eq!(slab.held_bytes(), 0);
        assert_eq!(slab.capacity_bytes(), 0);
        assert!(slab.large_chunks.is_empty());
        assert!(slab.large.is_empty());
    }

    #[test]
    fn large_slab_free_list_reuse_across_lengths_and_trim() {
        let vals: Vec<UpvalId> = (1..=600).map(upval).collect();
        let mut slab = UpvalSlab::default();
        let a = slab.alloc_slice(&vals[..6]);
        let ptr_a = slab.slice(a).as_ptr();
        slab.free(a);
        let b = slab.alloc_slice(&vals[..7]);
        assert_eq!(b, a);
        assert_eq!(slab.slice(b).as_ptr(), ptr_a);
        assert_eq!(read_slice(slab.slice(b)), &vals[..7]);
        assert_eq!(slab.held_bytes(), 28);
        slab.free(b);
        let c = slab.alloc_slice(&vals[..6]);
        assert_eq!(c, a);
        assert_eq!(slab.slice(c).as_ptr(), ptr_a);
        assert_eq!(read_slice(slab.slice(c)), &vals[..6]);
        assert_eq!(slab.held_bytes(), 24);

        let mut many = Vec::with_capacity(70);
        for _ in 0..70 {
            many.push(slab.alloc_slice(&vals[..7]));
        }
        assert!(slab.large_chunks.len() >= 2);
        for id in many {
            slab.free(id);
        }
        slab.trim(true);
        assert_eq!(slab.large_chunks.len(), 1);
        assert_eq!(slab.slice(c).as_ptr(), ptr_a);

        let d = slab.alloc_slice(&vals[..6]);
        assert_eq!(read_slice(slab.slice(d)), &vals[..6]);
        assert_eq!(slab.held_bytes(), 48);
        slab.free(c);
        slab.free(d);
        slab.trim(true);
        assert_eq!(slab.held_bytes(), 0);
        assert_eq!(slab.capacity_bytes(), 0);
    }

    #[test]
    fn large_slab_clone_independence_slab_and_overflow() {
        let vals: Vec<UpvalId> = (1..=600).map(upval).collect();
        let mut slab = UpvalSlab::default();
        let s10 = slab.alloc_slice(&vals[..10]);
        let s200 = slab.alloc_slice(&vals[..200]);
        let ov520 = slab.alloc_slice(&vals[..520]);
        let mut clone = slab.clone();
        clone.free(s10);
        clone.free(s200);
        clone.free(ov520);
        clone.trim(true);
        assert_eq!(clone.held_bytes(), 0);
        assert_eq!(clone.capacity_bytes(), 0);
        assert_eq!(read_slice(slab.slice(s10)), &vals[..10]);
        assert_eq!(read_slice(slab.slice(s200)), &vals[..200]);
        assert_eq!(read_slice(slab.slice(ov520)), &vals[..520]);
        assert_eq!(slab.held_bytes(), (10 + 200 + 520) * 4);
    }
}
