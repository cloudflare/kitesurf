// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bounded per-length spare limb buffers recycled from dead BigInts at GC sweep.
//! Keeps steady-state BigInt arithmetic off the allocator without pinning memory.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::num::NonZeroU32;

use super::Heap;
use crate::bigint::{BigInt, Sign, trim_slice};
use crate::value::BigIntId;

pub(crate) const MIN_SPARE_LIMBS: usize = 2;
pub(crate) const MAX_SPARE_LIMBS: usize = 12;
const BUCKETS: usize = MAX_SPARE_LIMBS - MIN_SPARE_LIMBS + 1;
const ENTRY_OVERHEAD: usize = core::mem::size_of::<Box<[u64]>>();
const MIN_TOTAL_BYTES: usize = 384 * 1024;
const MAX_TOTAL_BYTES: usize = 1280 * 1024;
const TRIM_BUCKET_BYTES: usize = 32 * 1024;

#[inline(always)]
const fn entry_bytes(idx: usize) -> usize {
    (idx + MIN_SPARE_LIMBS) * core::mem::size_of::<u64>() + ENTRY_OVERHEAD
}

#[derive(Debug, Default)]
struct Bucket {
    pool: Vec<Box<[u64]>>,
    taken: u32,
    limit: u32,
}

#[derive(Debug)]
pub(crate) struct SpareLimbs {
    buckets: [Bucket; BUCKETS],
    active: u16,
    cached_bytes: usize,
    budget: usize,
}

impl SpareLimbs {
    #[cold]
    #[inline(never)]
    pub(crate) fn new_boxed() -> Box<Self> {
        Box::new(Self {
            buckets: core::array::from_fn(|_| Bucket::default()),
            active: 0,
            cached_bytes: 0,
            budget: MIN_TOTAL_BYTES,
        })
    }

    #[inline(always)]
    pub(crate) fn take_copy(&mut self, src: &[u64]) -> Box<[u64]> {
        let len = src.len();
        if (MIN_SPARE_LIMBS..=MAX_SPARE_LIMBS).contains(&len) {
            let idx = len - MIN_SPARE_LIMBS;
            self.active |= 1u16 << idx;
            let bucket = &mut self.buckets[idx];
            bucket.taken = bucket.taken.saturating_add(1);
            if let Some(mut boxed) = bucket.pool.pop() {
                self.cached_bytes -= entry_bytes(idx);
                copy_limbs(&mut boxed, src);
                return boxed;
            }
        }
        alloc_limbs_cold(src)
    }

    /// Scales active bucket limits proportionally to a live-heap-bounded budget at sweep.
    /// Keeps small heaps under peak limits while covering a full young cycle on larger heaps.
    #[inline(never)]
    pub(crate) fn begin_sweep(&mut self, non_bigint_live: usize) {
        let budget = (non_bigint_live / 3).clamp(MIN_TOTAL_BYTES, MAX_TOTAL_BYTES);
        self.budget = budget;
        let mut raw_want = [0usize; BUCKETS];
        let mut total_want_bytes = 0usize;
        let mut mask = self.active;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let eb = entry_bytes(idx);
            let bucket = &mut self.buckets[idx];
            let want = (bucket.taken as usize).min(budget / eb);
            bucket.taken = 0;
            raw_want[idx] = want;
            total_want_bytes = total_want_bytes.saturating_add(want * eb);
        }
        let mut mask = self.active;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let eb = entry_bytes(idx);
            let want = if total_want_bytes > budget {
                (raw_want[idx] as u64 * budget as u64 / total_want_bytes as u64) as usize
            } else {
                raw_want[idx]
            };
            let bucket = &mut self.buckets[idx];
            bucket.limit = want as u32;
            if want == 0 {
                self.cached_bytes -= bucket.pool.len() * eb;
                if bucket.pool.capacity() > 0 {
                    bucket.pool = Vec::new();
                }
                self.active &= !(1u16 << idx);
            } else {
                if bucket.pool.len() > want {
                    self.cached_bytes -= (bucket.pool.len() - want) * eb;
                    bucket.pool.truncate(want);
                }
                if bucket.pool.capacity() > want.saturating_mul(2).max(64) {
                    bucket.pool.shrink_to_fit();
                }
            }
        }
    }

    #[inline(always)]
    pub(crate) fn recycle(&mut self, big: BigInt) {
        let Some(boxed) = big.into_heap_limbs() else {
            return;
        };
        let len = boxed.len();
        if !(MIN_SPARE_LIMBS..=MAX_SPARE_LIMBS).contains(&len) {
            return;
        }
        let idx = len - MIN_SPARE_LIMBS;
        let eb = entry_bytes(idx);
        let bucket = &mut self.buckets[idx];
        if bucket.pool.len() >= bucket.limit as usize || self.cached_bytes + eb > self.budget {
            return;
        }
        self.cached_bytes += eb;
        if bucket.pool.len() < bucket.pool.capacity() {
            bucket.pool.push(boxed);
        } else {
            push_grow(bucket, boxed);
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trim(&mut self) {
        let mut mask = self.active;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let eb = entry_bytes(idx);
            let bucket = &mut self.buckets[idx];
            let keep = (bucket.limit as usize).min(TRIM_BUCKET_BYTES / eb);
            if bucket.pool.len() > keep {
                self.cached_bytes -= (bucket.pool.len() - keep) * eb;
                bucket.pool.truncate(keep);
            }
            bucket.pool.shrink_to_fit();
            if bucket.pool.is_empty() && bucket.taken == 0 && bucket.limit == 0 {
                self.active &= !(1u16 << idx);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity_bytes(&self) -> usize {
        let pool_bytes: usize = self
            .buckets
            .iter()
            .enumerate()
            .map(|(idx, bucket)| {
                bucket.pool.len() * (idx + MIN_SPARE_LIMBS) * core::mem::size_of::<u64>()
                    + bucket.pool.capacity() * ENTRY_OVERHEAD
            })
            .sum();
        core::mem::size_of::<Self>() + pool_bytes
    }
}

#[inline(always)]
fn copy_limbs(dst: &mut [u64], src: &[u64]) {
    match (dst, src) {
        ([d0, d1, d2, d3], [s0, s1, s2, s3]) => {
            *d0 = *s0;
            *d1 = *s1;
            *d2 = *s2;
            *d3 = *s3;
        }
        ([d0, d1, d2, d3, d4, d5], [s0, s1, s2, s3, s4, s5]) => {
            *d0 = *s0;
            *d1 = *s1;
            *d2 = *s2;
            *d3 = *s3;
            *d4 = *s4;
            *d5 = *s5;
        }
        ([d0, d1], [s0, s1]) => {
            *d0 = *s0;
            *d1 = *s1;
        }
        ([d0, d1, d2], [s0, s1, s2]) => {
            *d0 = *s0;
            *d1 = *s1;
            *d2 = *s2;
        }
        (dst, src) => dst.copy_from_slice(src),
    }
}

#[cold]
#[inline(never)]
fn alloc_limbs_cold(src: &[u64]) -> Box<[u64]> {
    Box::from(src)
}

#[cold]
#[inline(never)]
fn push_grow(bucket: &mut Bucket, boxed: Box<[u64]>) {
    let next = (bucket.pool.capacity().max(16) * 2).min(bucket.limit as usize);
    bucket.pool.reserve_exact(next - bucket.pool.len());
    bucket.pool.push(boxed);
}

impl Heap {
    #[inline]
    pub(crate) fn alloc_bigint_limbs(&mut self, sign: Sign, limbs: &[u64]) -> BigIntId {
        let trimmed = trim_slice(limbs);
        if sign == Sign::Zero || trimmed.is_empty() {
            return self.alloc_bigint_with_bytes(BigInt::ZERO, 0);
        }
        if trimmed.len() == 1 {
            return self.alloc_bigint_with_bytes(BigInt::from_u64_word(sign, trimmed[0]), 0);
        }
        let spares = self.bigint_spares.get_or_insert_with(SpareLimbs::new_boxed);
        let boxed = spares.take_copy(trimmed);
        let big = BigInt::from_heap_limbs(sign, boxed);
        self.alloc_bigint_with_bytes(big, core::mem::size_of_val(trimmed))
    }

    #[inline(always)]
    pub(crate) fn alloc_bigint_u64(&mut self, sign: Sign, word: u64) -> BigIntId {
        self.alloc_bigint_with_bytes(BigInt::from_u64_word(sign, word), 0)
    }

    pub(crate) fn alloc_bigint_negated(&mut self, id: BigIntId) -> Option<BigIntId> {
        let src = self.bigints.get_raw(id.raw())?;
        if src.sign() == Sign::Zero {
            return Some(id);
        }
        let neg_sign = if src.sign() == Sign::Plus {
            Sign::Minus
        } else {
            Sign::Plus
        };
        if let Some(word) = src.magnitude().to_u64() {
            return Some(self.alloc_bigint_u64(neg_sign, word));
        }
        let limbs = src.magnitude().heap_limbs()?;
        let bytes = core::mem::size_of_val(limbs);
        let boxed = match self.bigint_spares.as_deref_mut() {
            Some(spares) => spares.take_copy(limbs),
            None => {
                let spares = self.bigint_spares.insert(SpareLimbs::new_boxed());
                spares.take_copy(limbs)
            }
        };
        let big = BigInt::from_heap_limbs(neg_sign, boxed);
        Some(self.alloc_bigint_with_bytes(big, bytes))
    }

    #[inline(always)]
    pub(crate) fn alloc_bigint_with_bytes(&mut self, value: BigInt, bytes: usize) -> BigIntId {
        #[cfg(not(feature = "gc_zeal"))]
        let raw = match self.bigints.try_alloc_free_with_bytes(value, bytes) {
            Ok(raw) => raw,
            Err(value) => self.alloc_bigint_grow(value, bytes),
        };
        #[cfg(feature = "gc_zeal")]
        let raw = self.bigints.alloc_raw_with_bytes(value, bytes);
        if self.bigints.has_grown() {
            self.ask_for_look();
        }
        BigIntId::new(NonZeroU32::new(raw).expect("arena slots are one-based"))
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_bigint_grow(&mut self, value: BigInt, bytes: usize) -> u32 {
        self.bigints.alloc_raw_with_bytes(value, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigint::BigInt;
    use crate::host::NoopHostHooks;
    use crate::value::Value;

    fn cached_bytes_recomputed(spares: &SpareLimbs) -> usize {
        spares
            .buckets
            .iter()
            .enumerate()
            .map(|(idx, bucket)| bucket.pool.len() * entry_bytes(idx))
            .sum()
    }

    fn collect_heap(heap: &mut Heap) {
        let mut hooks = NoopHostHooks;
        crate::gc::collect(heap, &[], &mut hooks);
        heap.complete_sweep();
    }

    #[test]
    fn pool_recycles_reuses_and_drops_idle_buckets() {
        let mut heap = Heap::new();
        let limbs4 = [1u64, 2, 3, 4];
        let rooted = heap.alloc_bigint_limbs(Sign::Plus, &limbs4);
        heap.roots.push(Value::from_bigint(rooted));
        for _ in 0..32 {
            heap.alloc_bigint_limbs(Sign::Plus, &limbs4);
        }
        assert!(heap.miscounted().is_empty());
        collect_heap(&mut heap);
        assert_eq!(
            heap.bigint(rooted).map(|big| big.magnitude().heap_limbs()),
            Some(Some(&limbs4[..]))
        );
        assert!(heap.miscounted().is_empty());
        let idx4 = 4 - MIN_SPARE_LIMBS;
        let spares = heap.bigint_spares.as_deref().expect("spares");
        assert_eq!(spares.buckets[idx4].pool.len(), 32);
        assert_eq!(spares.cached_bytes, 32 * entry_bytes(idx4));
        for _ in 0..32 {
            let id = heap.alloc_bigint_limbs(Sign::Plus, &limbs4);
            assert_eq!(
                heap.bigint(id).map(|big| big.magnitude().heap_limbs()),
                Some(Some(&limbs4[..]))
            );
        }
        assert_eq!(heap.bigint_spares.as_deref().unwrap().cached_bytes, 0);
        collect_heap(&mut heap);
        assert_eq!(
            heap.bigint_spares.as_deref().unwrap().cached_bytes,
            32 * entry_bytes(idx4)
        );
        let limbs32 = [7u64; 32];
        for _ in 0..32 {
            heap.alloc_bigint_limbs(Sign::Plus, &limbs32);
        }
        let spares = heap.bigint_spares.as_deref().unwrap();
        assert_eq!(spares.buckets[idx4].pool.len(), 32);
        collect_heap(&mut heap);
        let spares = heap.bigint_spares.as_deref().unwrap();
        assert_eq!(spares.cached_bytes, 0);
        assert_eq!(spares.active, 0);
        assert_eq!(spares.cached_bytes, cached_bytes_recomputed(spares));
        assert!(heap.miscounted().is_empty());
    }

    #[test]
    fn pool_respects_proportional_cap_trim_and_clone() {
        let mut heap = Heap::new();
        let limbs8 = [3u64; 8];
        let limbs4 = [5u64; 4];
        for _ in 0..8000 {
            heap.alloc_bigint_limbs(Sign::Plus, &limbs8);
        }
        for _ in 0..4000 {
            heap.alloc_bigint_limbs(Sign::Plus, &limbs4);
        }
        collect_heap(&mut heap);
        let spares = heap.bigint_spares.as_deref().expect("spares");
        assert_eq!(spares.budget, MIN_TOTAL_BYTES);
        assert!(spares.cached_bytes <= spares.budget);
        assert_eq!(spares.cached_bytes, cached_bytes_recomputed(spares));
        let idx8 = 8 - MIN_SPARE_LIMBS;
        let idx4 = 4 - MIN_SPARE_LIMBS;
        let bucket8 = &spares.buckets[idx8];
        let bucket4 = &spares.buckets[idx4];
        assert!(!bucket8.pool.is_empty());
        assert!(bucket8.pool.len() <= bucket8.limit as usize);
        assert!(!bucket4.pool.is_empty());
        assert!(bucket4.pool.len() <= bucket4.limit as usize);
        heap.trim(true);
        let spares = heap.bigint_spares.as_deref().unwrap();
        for (idx, bucket) in spares.buckets.iter().enumerate() {
            if !bucket.pool.is_empty() {
                assert!(bucket.pool.len() * entry_bytes(idx) <= TRIM_BUCKET_BYTES);
            }
        }
        assert_eq!(spares.cached_bytes, cached_bytes_recomputed(spares));
        collect_heap(&mut heap);
        let spares = heap.bigint_spares.as_deref().unwrap();
        assert_eq!(spares.cached_bytes, 0);
        assert_eq!(spares.active, 0);
        let rooted = heap.alloc_bigint_limbs(Sign::Plus, &[1, 2, 3, 4]);
        heap.roots.push(Value::from_bigint(rooted));
        let cloned = heap.clone();
        assert!(cloned.bigint_spares.is_none());
        assert_eq!(cloned.bigint(rooted), heap.bigint(rooted));
        assert!(cloned.miscounted().is_empty());
        assert!(heap.miscounted().is_empty());
    }

    #[test]
    fn pool_budget_scales_with_non_bigint_live_bytes() {
        let mut spares = SpareLimbs::new_boxed();
        spares.begin_sweep(0);
        assert_eq!(spares.budget, MIN_TOTAL_BYTES);
        spares.begin_sweep(2_400_000);
        assert_eq!(spares.budget, 800_000);
        spares.begin_sweep(6 * 1024 * 1024);
        assert_eq!(spares.budget, MAX_TOTAL_BYTES);
    }

    #[test]
    fn alloc_bigint_limbs_canonicalizes_and_negates_cleanly() {
        let mut heap = Heap::new();
        let zero_ids = [
            heap.alloc_bigint_limbs(Sign::Plus, &[]),
            heap.alloc_bigint_limbs(Sign::Minus, &[0, 0, 0]),
            heap.alloc_bigint_limbs(Sign::Zero, &[1, 2, 3]),
        ];
        for id in zero_ids {
            let big = heap.bigint(id).expect("bigint");
            assert!(big.is_zero());
            assert_eq!(big.sign(), Sign::Zero);
            assert_eq!(big.magnitude().limb_bytes(), 0);
        }
        let inline = heap.alloc_bigint_limbs(Sign::Plus, &[5, 0, 0]);
        let inline_big = heap.bigint(inline).expect("inline");
        assert_eq!(inline_big.magnitude().limb_bytes(), 0);
        assert_eq!(inline_big.to_u64(), Some(5));
        let heap2 = heap.alloc_bigint_limbs(Sign::Plus, &[1, 2, 0, 0]);
        let heap2_big = heap.bigint(heap2).expect("heap");
        assert_eq!(heap2_big.magnitude().limb_bytes(), 16);
        assert_eq!(heap2_big.magnitude().heap_limbs(), Some(&[1u64, 2][..]));
        assert_eq!(heap.alloc_bigint_negated(zero_ids[0]), Some(zero_ids[0]));
        let pos = heap.alloc_bigint_u64(Sign::Plus, 42);
        let neg = heap.alloc_bigint_negated(pos).expect("neg");
        assert_eq!(heap.bigint(neg), Some(&BigInt::from(-42)));
        let neg_in = heap.alloc_bigint_u64(Sign::Minus, 42);
        let pos_out = heap.alloc_bigint_negated(neg_in).expect("pos");
        assert_eq!(heap.bigint(pos_out), Some(&BigInt::from(42)));
        let limbs4 = [1u64, 2, 3, 4];
        let big4 = heap.alloc_bigint_limbs(Sign::Plus, &limbs4);
        let neg4 = heap.alloc_bigint_negated(big4).expect("neg4");
        let neg4_big = heap.bigint(neg4).expect("neg4 big");
        assert_eq!(neg4_big.sign(), Sign::Minus);
        assert_eq!(neg4_big.magnitude().heap_limbs(), Some(&limbs4[..]));
        let limbs32 = [7u64; 32];
        let big32 = heap.alloc_bigint_limbs(Sign::Minus, &limbs32);
        let pos32 = heap.alloc_bigint_negated(big32).expect("pos32");
        let pos32_big = heap.bigint(pos32).expect("pos32 big");
        assert_eq!(pos32_big.sign(), Sign::Plus);
        assert_eq!(pos32_big.magnitude().heap_limbs(), Some(&limbs32[..]));
        assert!(heap.miscounted().is_empty());
    }
}
