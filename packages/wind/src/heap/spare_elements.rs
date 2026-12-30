// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Spare element buffers kept by the sweep for short arrays and entry pairs.

use alloc::vec::Vec;
#[cfg(not(feature = "gc_zeal"))]
use alloc::vec;

use crate::value::Value;

pub(super) const SPARE_PAIR_CAP: usize = 2;
pub(super) const SPARE_QUAD_CAP: usize = 4;
pub(super) const SPARE_I32_CAP: usize = 8;
pub(super) const SPARE_MATCH_CAP: usize = 16;
const MAX_SPARE_PAIRS: usize = 12288;
const MAX_SPARE_QUADS: usize = 4096;
const MAX_SPARE_I32S: usize = 16384;
const MAX_SPARE_MATCHES: usize = 512;
/// Reusable small element buffers left behind by swept arrays, mirroring `SpareLists`.
/// Avoids allocator churn for `Object.entries` pairs and short `slice`/`concat` arrays.
#[derive(Debug, Default)]
pub(super) struct SpareElements {
    pub(super) pairs: Vec<Vec<Value>>,
    pub(super) quads: Vec<Vec<Value>>,
    i32s: Vec<Vec<i32>>,
    matches: Vec<Vec<Value>>,
    pub(super) pairs_taken: u32,
    pub(super) quads_taken: u32,
    i32s_taken: u32,
    matches_taken: u32,
    pairs_limit: u32,
    quads_limit: u32,
    i32s_limit: u32,
    matches_limit: u32,
}
impl Clone for SpareElements {
    fn clone(&self) -> Self {
        Self::default()
    }
}
#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn copy_small_i32(dst: &mut [i32], src: &[i32]) {
    match (dst, src) {
        ([d0, d1, d2, d3], &[s0, s1, s2, s3]) => (*d0, *d1, *d2, *d3) = (s0, s1, s2, s3),
        ([d0, d1, d2], &[s0, s1, s2]) => (*d0, *d1, *d2) = (s0, s1, s2),
        ([d0, d1], &[s0, s1]) => (*d0, *d1) = (s0, s1),
        ([d0], &[s0]) => *d0 = s0,
        (dst, src) => dst.copy_from_slice(src),
    }
}
impl SpareElements {
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(super) fn take_pair_with(&mut self, first: Value, second: Value) -> Vec<Value> {
        self.pairs_taken = self.pairs_taken.saturating_add(1);
        if let Some(mut list) = self.pairs.pop() {
            if let [a, b] = list.as_mut_slice() {
                *a = first;
                *b = second;
                return list;
            }
            return Self::refill_pair_cold(list, first, second);
        }
        Self::alloc_pair_cold(first, second)
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn refill_pair_cold(mut list: Vec<Value>, first: Value, second: Value) -> Vec<Value> {
        list.clear();
        list.push(first);
        list.push(second);
        list
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_pair_cold(first: Value, second: Value) -> Vec<Value> {
        vec![first, second]
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(super) fn take_values_from(&mut self, src: &[Value]) -> Vec<Value> {
        if src.len() == SPARE_PAIR_CAP {
            return self.take_pair_with(src[0], src[1]);
        }
        if src.len() <= SPARE_QUAD_CAP {
            self.quads_taken = self.quads_taken.saturating_add(1);
            if let Some(mut list) = self.quads.pop() {
                if let Some(dst) = list.get_mut(..src.len()) {
                    dst.copy_from_slice(src);
                    list.truncate(src.len());
                    return list;
                }
                return Self::refill_values_cold(list, src);
            }
            return Self::alloc_quad_cold(src);
        }
        Self::alloc_values_cold(src)
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn refill_values_cold(mut list: Vec<Value>, src: &[Value]) -> Vec<Value> {
        list.clear();
        list.extend_from_slice(src);
        list
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_quad_cold(src: &[Value]) -> Vec<Value> {
        let mut v = Vec::with_capacity(SPARE_QUAD_CAP);
        v.extend_from_slice(src);
        v
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_values_cold(src: &[Value]) -> Vec<Value> {
        src.to_vec()
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(super) fn take_match_buf(&mut self, needed: usize) -> Vec<Value> {
        if needed <= SPARE_MATCH_CAP {
            self.matches_taken = self.matches_taken.saturating_add(1);
            if let Some(mut list) = self.matches.pop() {
                list.clear();
                return list;
            }
            return Self::alloc_match_buf_cold();
        }
        Vec::with_capacity(needed)
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_match_buf_cold() -> Vec<Value> {
        Vec::with_capacity(SPARE_MATCH_CAP)
    }
    #[cfg(feature = "gc_zeal")]
    #[inline(always)]
    pub(super) fn take_match_buf(&mut self, needed: usize) -> Vec<Value> {
        Vec::with_capacity(needed)
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(super) fn take_i32_slice(&mut self, src: &[i32]) -> Vec<i32> {
        if src.len() <= SPARE_I32_CAP {
            self.i32s_taken = self.i32s_taken.saturating_add(1);
            if let Some(mut list) = self.i32s.pop() {
                if let Some(dst) = list.get_mut(..src.len()) {
                    copy_small_i32(dst, src);
                    list.truncate(src.len());
                    return list;
                }
                return Self::refill_i32_slice_cold(list, src);
            }
            return Self::alloc_i32_slice_cold(src);
        }
        Self::alloc_i32_large_cold(src)
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn refill_i32_slice_cold(mut list: Vec<i32>, src: &[i32]) -> Vec<i32> {
        list.clear();
        list.extend_from_slice(src);
        list
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_i32_slice_cold(src: &[i32]) -> Vec<i32> {
        let mut v = Vec::with_capacity(SPARE_I32_CAP);
        v.extend_from_slice(src);
        v
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_i32_large_cold(src: &[i32]) -> Vec<i32> {
        src.to_vec()
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(super) fn take_i32_concat(&mut self, left: &[i32], right: &[i32]) -> Vec<i32> {
        let total = left.len() + right.len();
        if total <= SPARE_I32_CAP {
            self.i32s_taken = self.i32s_taken.saturating_add(1);
            if let Some(mut list) = self.i32s.pop() {
                if let Some(dst) = list.get_mut(..total) {
                    let (a, b) = dst.split_at_mut(left.len());
                    copy_small_i32(a, left);
                    copy_small_i32(b, right);
                    list.truncate(total);
                    return list;
                }
                return Self::refill_i32_concat_cold(list, left, right);
            }
            return Self::alloc_i32_concat_cold(left, right, SPARE_I32_CAP);
        }
        Self::alloc_i32_concat_cold(left, right, total)
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn refill_i32_concat_cold(mut list: Vec<i32>, left: &[i32], right: &[i32]) -> Vec<i32> {
        list.clear();
        list.extend_from_slice(left);
        list.extend_from_slice(right);
        list
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_i32_concat_cold(left: &[i32], right: &[i32], cap: usize) -> Vec<i32> {
        let mut v = Vec::with_capacity(cap);
        v.extend_from_slice(left);
        v.extend_from_slice(right);
        v
    }
    #[inline(always)]
    pub(super) fn wants_pair(&self, len: usize) -> bool {
        len == SPARE_PAIR_CAP && self.pairs.len() < self.pairs_limit as usize
    }
    #[inline(always)]
    pub(super) fn wants_quad(&self, len: usize) -> bool {
        len >= 3 && self.quads.len() < self.quads_limit as usize
    }
    #[inline(always)]
    pub(super) fn wants_i32(&self, len: usize) -> bool {
        len >= 4 && self.i32s.len() < self.i32s_limit as usize
    }
    #[inline(always)]
    pub(super) fn wants_match(&self, len: usize) -> bool {
        len >= 5 && self.matches.len() < self.matches_limit as usize
    }
    fn update_pool<T>(pool: &mut Vec<Vec<T>>, taken: &mut u32, limit: &mut u32, max: usize) {
        let want = (*taken as usize).min(max);
        *taken = 0;
        *limit = want as u32;
        if want == 0 {
            if pool.capacity() > 0 {
                *pool = Vec::new();
            }
            return;
        }
        if pool.len() > want {
            pool.truncate(want);
        }
        if pool.capacity() > want.saturating_mul(2).max(64) {
            pool.shrink_to_fit();
        }
    }
    #[inline(never)]
    pub(super) fn begin_sweep(&mut self) {
        Self::update_pool(
            &mut self.pairs,
            &mut self.pairs_taken,
            &mut self.pairs_limit,
            MAX_SPARE_PAIRS,
        );
        Self::update_pool(
            &mut self.quads,
            &mut self.quads_taken,
            &mut self.quads_limit,
            MAX_SPARE_QUADS,
        );
        Self::update_pool(
            &mut self.i32s,
            &mut self.i32s_taken,
            &mut self.i32s_limit,
            MAX_SPARE_I32S,
        );
        Self::update_pool(
            &mut self.matches,
            &mut self.matches_taken,
            &mut self.matches_limit,
            MAX_SPARE_MATCHES,
        );
    }
    #[inline(always)]
    pub(super) fn keep_pair(&mut self, list: Vec<Value>) {
        if self.pairs.len() < self.pairs.capacity() {
            self.pairs.push(list);
            return;
        }
        self.keep_pair_grow(list);
    }
    #[cold]
    #[inline(never)]
    fn keep_pair_grow(&mut self, list: Vec<Value>) {
        let limit = self.pairs_limit as usize;
        if self.pairs.len() >= limit {
            return;
        }
        let next = (self.pairs.capacity().max(8) * 2).min(limit);
        self.pairs.reserve_exact(next - self.pairs.len());
        self.pairs.push(list);
    }
    #[inline(always)]
    pub(super) fn keep_quad(&mut self, list: Vec<Value>) {
        if self.quads.len() < self.quads.capacity() {
            self.quads.push(list);
            return;
        }
        self.keep_quad_grow(list);
    }
    #[cold]
    #[inline(never)]
    fn keep_quad_grow(&mut self, list: Vec<Value>) {
        let limit = self.quads_limit as usize;
        if self.quads.len() >= limit {
            return;
        }
        let next = (self.quads.capacity().max(8) * 2).min(limit);
        self.quads.reserve_exact(next - self.quads.len());
        self.quads.push(list);
    }
    #[inline(always)]
    pub(super) fn keep_match(&mut self, list: Vec<Value>) {
        if self.matches.len() < self.matches.capacity() {
            self.matches.push(list);
            return;
        }
        self.keep_match_grow(list);
    }
    #[cold]
    #[inline(never)]
    fn keep_match_grow(&mut self, list: Vec<Value>) {
        let limit = self.matches_limit as usize;
        if self.matches.len() >= limit {
            return;
        }
        let next = (self.matches.capacity().max(8) * 2).min(limit);
        self.matches.reserve_exact(next - self.matches.len());
        self.matches.push(list);
    }
    /// Recycles a cap-16 match buffer out of line so `free_owner_inner` stays small in Wasm sweeps.
    /// Only called when a swept `PackedValues` capacity equals `SPARE_MATCH_CAP`.
    #[cold]
    #[inline(never)]
    pub(super) fn maybe_keep_match(&mut self, data: &mut Vec<Value>) {
        if self.wants_match(data.len()) {
            self.keep_match(core::mem::take(data));
        }
    }
    #[inline(always)]
    pub(super) fn keep_i32(&mut self, list: Vec<i32>) {
        if self.i32s.len() < self.i32s.capacity() {
            self.i32s.push(list);
            return;
        }
        self.keep_i32_grow(list);
    }
    #[cold]
    #[inline(never)]
    fn keep_i32_grow(&mut self, list: Vec<i32>) {
        let limit = self.i32s_limit as usize;
        if self.i32s.len() >= limit {
            return;
        }
        let next = (self.i32s.capacity().max(8) * 2).min(limit);
        self.i32s.reserve_exact(next - self.i32s.len());
        self.i32s.push(list);
    }
    pub(super) fn trim(&mut self) {
        let pair_keep = (self.pairs_limit as usize).min(1024);
        self.pairs.truncate(pair_keep);
        self.pairs.shrink_to_fit();
        let quad_keep = (self.quads_limit as usize).min(512);
        self.quads.truncate(quad_keep);
        self.quads.shrink_to_fit();
        let i32_keep = (self.i32s_limit as usize).min(512);
        self.i32s.truncate(i32_keep);
        self.i32s.shrink_to_fit();
        let match_keep = (self.matches_limit as usize).min(128);
        self.matches.truncate(match_keep);
        self.matches.shrink_to_fit();
    }
    #[inline(always)]
    pub(super) fn capacity_bytes(&self) -> usize {
        self.pairs.capacity() * size_of::<Vec<Value>>()
            + self.pairs.len() * SPARE_PAIR_CAP * size_of::<Value>()
            + self.quads.capacity() * size_of::<Vec<Value>>()
            + self.quads.len() * SPARE_QUAD_CAP * size_of::<Value>()
            + self.i32s.capacity() * size_of::<Vec<i32>>()
            + self.i32s.len() * SPARE_I32_CAP * size_of::<i32>()
            + self.matches.capacity() * size_of::<Vec<Value>>()
            + self.matches.len() * SPARE_MATCH_CAP * size_of::<Value>()
    }
}
