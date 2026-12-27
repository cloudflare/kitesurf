// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared hashing, register map, span helpers, and scalar-read visitor state.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::shader::ir::{Op, VecBinOp, VecUnOp};

/// Deterministic hasher for compiler-internal IR keys. Shaders are bounded by the bytecode op
/// budget, so opt.rs never hashes untrusted input, and dropping `RandomState` removes SipHash and
/// per-map seed initialization from Wasm.
#[derive(Default)]
pub(super) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    pub(super) fn add(&mut self, word: u64) {
        self.hash = self.hash.rotate_left(5) ^ word;
        self.hash = self.hash.wrapping_mul(0x517cc1b727220a95);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        // Avalanche high bits into low bucket indices (e.g. packed `CseKey`s with zero low lanes).
        let mut h = self.hash;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let mut buf = [0u8; 8];
            buf.copy_from_slice(chunk);
            self.add(u64::from_ne_bytes(buf));
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut buf = [0u8; 8];
            buf[..rem.len()].copy_from_slice(rem);
            self.add(u64::from_ne_bytes(buf));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }

    #[inline]
    fn write_i8(&mut self, i: i8) {
        self.add(i as u64);
    }

    #[inline]
    fn write_i16(&mut self, i: i16) {
        self.add(i as u64);
    }

    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.add(i as u64);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add(i as u64);
    }

    #[inline]
    fn write_isize(&mut self, i: isize) {
        self.add(i as u64);
    }
}

pub(super) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub(super) type FxHashSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

/// Sparse register-keyed map backed by a dense vector; verified register ids stay below the
/// register count, so a lookup is one indexed read with no hashing or per-entry allocation.
#[derive(Default)]
pub(super) struct RegMap<V> {
    pub(super) slots: Vec<Option<V>>,
}

impl<V: Copy> RegMap<V> {
    pub(super) fn new(len: usize) -> Self {
        Self {
            slots: vec![None; len],
        }
    }

    #[inline]
    pub(super) fn get(&self, r: u16) -> Option<V> {
        self.slots.get(r as usize).copied().flatten()
    }

    #[inline]
    pub(super) fn insert(&mut self, r: u16, value: V) {
        let i = r as usize;
        if i >= self.slots.len() {
            self.slots.resize(i + 1, None);
        }
        self.slots[i] = Some(value);
    }

    #[inline]
    pub(super) fn remove(&mut self, r: u16) {
        if let Some(slot) = self.slots.get_mut(r as usize) {
            *slot = None;
        }
    }

    /// Overwrites an existing slot without growing the map, for verified register ids.
    #[inline]
    pub(super) fn set_in_range(&mut self, r: u16, value: V) {
        if let Some(slot) = self.slots.get_mut(r as usize) {
            *slot = Some(value);
        }
    }

    pub(super) fn contains(&self, r: u16) -> bool {
        self.slots.get(r as usize).is_some_and(Option::is_some)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }

    pub(super) fn clear(&mut self) {
        self.slots.fill(None);
    }

    /// Empties the map and sizes it for `len` registers, keeping the allocation.
    pub(super) fn reset(&mut self, len: usize) {
        if self.slots.len() == len {
            self.clear();
        } else {
            self.slots.clear();
            self.slots.resize(len, None);
        }
    }

    pub(super) fn copy_from(&mut self, other: &Self) {
        self.slots.clear();
        self.slots.extend_from_slice(&other.slots);
    }

    pub(super) fn retain(&mut self, mut f: impl FnMut(u16, V) -> bool) {
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if let Some(v) = *slot {
                if !f(i as u16, v) {
                    *slot = None;
                }
            }
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (u16, V)> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| (*slot).map(|v| (i as u16, v)))
    }
}

/// Monotonic identity for optimized shaders. The VM keys its fast-op cache on it, so a freed
/// `ops` allocation reused at the same address can never alias another program.
pub(super) static NEXT_SHADER_ID: AtomicU64 = AtomicU64::new(0);

/// Most ops a same-block fusion scan may walk, so a straight-line shader stays linear.
pub(super) const MAX_LOCAL_SCAN: usize = 128;

/// Scalar binary op split into its vectorized opcode, destination and two operands.
pub(super) fn bin_parts(op: Op) -> Option<(VecBinOp, u16, u16, u16)> {
    match op {
        Op::Add { dst, a, b } => Some((VecBinOp::Add, dst, a, b)),
        Op::Sub { dst, a, b } => Some((VecBinOp::Sub, dst, a, b)),
        Op::Mul { dst, a, b } => Some((VecBinOp::Mul, dst, a, b)),
        Op::Div { dst, a, b } => Some((VecBinOp::Div, dst, a, b)),
        Op::Min { dst, a, b } => Some((VecBinOp::Min, dst, a, b)),
        Op::Max { dst, a, b } => Some((VecBinOp::Max, dst, a, b)),
        Op::Step { dst, edge, x } => Some((VecBinOp::Step, dst, edge, x)),
        _ => None,
    }
}

/// Scalar unary op split into its vectorized opcode, destination and source.
pub(super) fn un_parts(op: Op) -> Option<(VecUnOp, u16, u16)> {
    match op {
        Op::Neg { dst, src } => Some((VecUnOp::Neg, dst, src)),
        Op::Abs { dst, src } => Some((VecUnOp::Abs, dst, src)),
        Op::Sqrt { dst, src } => Some((VecUnOp::Sqrt, dst, src)),
        Op::Floor { dst, src } => Some((VecUnOp::Floor, dst, src)),
        Op::Fract { dst, src } => Some((VecUnOp::Fract, dst, src)),
        Op::Exp { dst, src } => Some((VecUnOp::Exp, dst, src)),
        Op::Exp2 { dst, src } => Some((VecUnOp::Exp2, dst, src)),
        Op::Sin { dst, src } => Some((VecUnOp::Sin, dst, src)),
        Op::Cos { dst, src } => Some((VecUnOp::Cos, dst, src)),
        _ => None,
    }
}

/// Most sweeps `fold_constant_branches` runs. Each sweep folds every branch it finds, so a
/// straight-line shader converges in one; a chain of folds that only exposes the next one costs
/// one sweep per link, and this bounds that chain without ever rescanning per branch.
pub(super) const MAX_BRANCH_FOLD_SWEEPS: usize = 64;

/// Most registers one `if` conversion may taint. The closure is linear in the ops it touches, and
/// a wider taint only loses an optimization, so a chain of masked writes stops converting.
pub(super) const MAX_IF_TAINT: usize = 256;

/// Allocates the next nonzero shader id.
pub(super) fn next_shader_id() -> u64 {
    NEXT_SHADER_ID.fetch_add(1, Ordering::Relaxed) + 1
}

/// True when `r` lies in the non-wrapping query range `base..base + len`.
#[inline(always)]
pub(super) fn in_query(r: u16, base: u16, len: u32) -> bool {
    let r = u32::from(r);
    r >= u32::from(base) && r < u32::from(base) + len
}

/// True when `r` lies in the wrapping lane span `base..base + count`.
#[inline(always)]
pub(super) fn lane_has(r: u16, base: u16, count: u32) -> bool {
    count >= 65536 || u32::from(r.wrapping_sub(base)) < count
}

/// True when the wrapping lane span `base..base + count` intersects `qbase..qbase + qlen`.
#[inline]
pub(super) fn span_hits_query(base: u16, count: u32, qbase: u16, qlen: u32) -> bool {
    if qlen == 0 || count == 0 {
        return false;
    }
    if count >= 65536 {
        return true;
    }
    let qlo = u32::from(qbase);
    let qhi = qlo + qlen;
    let lo = u32::from(base);
    let hi = lo + count;
    if lo.max(qlo) < hi.min(qhi) {
        return true;
    }
    if hi > 65536 {
        return qlo < (hi - 65536).min(qhi);
    }
    false
}

/// Largest `register + 1` a wrapping span `base..base + count` touches.
#[inline]
pub(super) fn span_max_end(base: u16, count: u32) -> usize {
    if count == 0 {
        return 0;
    }
    if count >= 65536 {
        return 65536;
    }
    let end = usize::from(base) + count as usize;
    if end > 65536 {
        65536
    } else {
        end
    }
}

/// Marks `r` in `flags` when in range.
#[inline]
pub(super) fn mark_reg(flags: &mut [bool], r: u16, value: bool) {
    if let Some(slot) = flags.get_mut(r as usize) {
        *slot = value;
    }
}

/// Marks every lane of the wrapping span `base..base + count`, filling contiguous runs at once.
#[inline]
pub(super) fn mark_span(flags: &mut [bool], base: u16, count: u32, value: bool) {
    if count == 0 {
        return;
    }
    let len = flags.len();
    if count >= 65536 {
        flags[..len.min(65536)].fill(value);
        return;
    }
    let b = usize::from(base);
    let end = b + count as usize;
    let hi = len.min(end).min(65536);
    if b < hi {
        flags[b..hi].fill(value);
    }
    if end > 65536 {
        flags[..(end - 65536).min(len)].fill(value);
    }
}

/// Adds one to `r` in `counts` when in range.
#[inline]
pub(super) fn bump_reg(counts: &mut [u32], r: u16) {
    if let Some(slot) = counts.get_mut(r as usize) {
        *slot += 1;
    }
}

/// Adds one per lane of the wrapping span `base..base + count` in `counts`.
#[inline]
pub(super) fn bump_span(counts: &mut [u32], base: u16, count: u32) {
    if count == 0 {
        return;
    }
    let len = counts.len();
    let full = count / 65536;
    if full != 0 {
        for slot in &mut counts[..len.min(65536)] {
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
            *slot += full;
        }
    }
    let rem = count % 65536;
    if rem == 0 {
        return;
    }
    let b = usize::from(base);
    let end = b + rem as usize;
    let hi = len.min(end).min(65536);
    if b < hi {
        for slot in &mut counts[b..hi] {
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
            *slot += 1;
        }
    }
    if end > 65536 {
        for slot in &mut counts[..(end - 65536).min(len)] {
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
            *slot += 1;
        }
    }
}

/// Appends every lane of the wrapping span `base..base + count` to `out`.
#[inline]
pub(super) fn push_span(out: &mut Vec<u16>, base: u16, count: u32) {
    for k in 0..count {
        out.push(base.wrapping_add(k as u16));
    }
}

/// Marks `r` live and queues it the first time it becomes live.
#[inline]
pub(super) fn mark_live_reg(live: &mut [bool], queue: &mut Vec<u16>, r: u16) {
    if let Some(slot) = live.get_mut(r as usize) {
        if !*slot {
            *slot = true;
            queue.push(r);
        }
    }
}

/// Records one adjacency site for `r`.
#[inline(always)]
pub(super) fn fill_site(cursor: &mut [u32], idx: &mut [u32], r: u16, site: u32) {
    if let Some(slot) = cursor.get_mut(r as usize) {
        if let Some(dst) = idx.get_mut(*slot as usize) {
            *dst = site;
            *slot += 1;
        }
    }
}

/// Marks `r` tainted, queuing it and counting the new taint.
#[inline]
pub(super) fn taint_reg(tainted: &mut [bool], queue: &mut Vec<u16>, count: &mut usize, r: u16) {
    if let Some(slot) = tainted.get_mut(r as usize) {
        if !*slot {
            *slot = true;
            *count += 1;
            queue.push(r);
        }
    }
}

/// Where `for_each_scalar_read_mut` sends each scalar operand it visits.
pub(super) enum ScalarReadMap<'a> {
    Regs(&'a RegMap<u16>),
    Custom(&'a mut dyn FnMut(&mut u16)),
}

/// Applies a `ScalarReadMap` and records whether a register was rewritten.
pub(super) struct ScalarReadState<'a> {
    pub(super) map: ScalarReadMap<'a>,
    pub(super) changed: bool,
}

impl<'a> ScalarReadState<'a> {
    pub(super) fn new(map: ScalarReadMap<'a>) -> Self {
        Self {
            map,
            changed: false,
        }
    }

    #[inline(always)]
    pub(super) fn map(&mut self, r: &mut u16) {
        let mapped = match &mut self.map {
            ScalarReadMap::Regs(regs) => regs.get(*r),
            ScalarReadMap::Custom(f) => {
                (**f)(r);
                return;
            }
        };
        if let Some(src) = mapped {
            *r = src;
            self.changed = true;
        }
    }
}
